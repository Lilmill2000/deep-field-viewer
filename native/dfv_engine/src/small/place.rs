//! Where the pixels of a coded picture go in the upright one: a HEIF file's
//! crop and turns (`clap`, `irot`, `imir`), worked out once ([`Place`]) and
//! kept to as rows of pixels are written straight into the picture
//! ([`Canvas`]), so that there is no second picture to turn. For HEIC
//! (`heic.rs`) and AVIF (`crate::avif`).

use std::marker::PhantomData;
use std::ops::Range;

/// Where the coded picture's pixels go in the upright one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    /// The part of the coded picture that is shown: left, top, and the
    /// first column and row after it.
    pub crop: [usize; 4],
    /// The upright picture's size.
    pub size: (usize, usize),
    /// Its column for the coded pixel (x, y): `col[0] + x * col[1] + y * col[2]`.
    pub col: [isize; 3],
    /// Its row, likewise.
    pub row: [isize; 3],
}

impl Place {
    pub fn whole(w: usize, h: usize) -> Place {
        Place { crop: [0, 0, w, h], size: (w, h), col: [0, 1, 0], row: [0, 0, 1] }
    }

    /// Cropped to `w` x `h` from (`left`, `top`), before any turn.
    pub fn cropped(self, left: usize, top: usize, w: usize, h: usize) -> Place {
        Place { crop: [left, top, left + w, top + h], size: (w, h), col: [-(left as isize), 1, 0], row: [-(top as isize), 0, 1] }
    }

    /// Turned a quarter anticlockwise.
    pub fn quarter(self) -> Place {
        let last = self.size.0 as isize - 1;
        Place { crop: self.crop, size: (self.size.1, self.size.0), col: self.row, row: [last - self.col[0], -self.col[1], -self.col[2]] }
    }

    /// Mirrored (`imir`): axis 0 swaps top and bottom, 1 left and right, as
    /// Windows' codec has it (checked 2026-12-21 on copies of photo.heic).
    pub fn mirrored(mut self, axis: u8) -> Place {
        let (line, n) = if axis == 0 { (&mut self.row, self.size.1) } else { (&mut self.col, self.size.0) };
        *line = [n as isize - 1 - line[0], -line[1], -line[2]];
        self
    }

    pub fn at(&self, x: usize, y: usize) -> (isize, isize) {
        let of = |l: &[isize; 3]| l[0] + x as isize * l[1] + y as isize * l[2];
        (of(&self.col), of(&self.row))
    }

    /// Neither turned nor mirrored.
    pub fn upright(&self) -> bool {
        self.col[1] == 1 && self.row[2] == 1
    }
}

/// Where a crop of `part` of `whole` pixels starts, its middle `off` from
/// the whole's; None when that is not a whole pixel inside it.
pub(crate) fn crop_start(whole: usize, part: usize, off: (i32, u32)) -> Option<usize> {
    let d = i128::from(off.1);
    let twice = (whole as i128 - part as i128) * d + 2 * i128::from(off.0);
    if d == 0 || twice < 0 || twice % (2 * d) != 0 {
        return None;
    }
    let start = (twice / (2 * d)) as usize;
    (start + part <= whole).then_some(start)
}

/// Rows that are turned a quarter at a time: 16 rows of 512 pixels stay in
/// the CPU's first cache. (Rows that stay rows go one by one.)
const BLOCK: usize = 16;

/// The upright picture's rows (packed RGB, or pixels of `PX` bytes), written by
/// several threads at once, each its own part of the coded picture.
pub(crate) struct Canvas<'a, const PX: usize = 3> {
    to: *mut u8,
    len: usize,
    place: Place,
    _out: PhantomData<&'a mut [u8]>,
}

// SAFETY: whoever calls `Canvas::put` answers for giving no pixel to two
// threads; nothing here is read back.
unsafe impl<const PX: usize> Send for Canvas<'_, PX> {}
unsafe impl<const PX: usize> Sync for Canvas<'_, PX> {}

impl<'a> Canvas<'a> {
    pub fn new(out: &'a mut [u8], place: Place) -> Canvas<'a> {
        Canvas::of(out, place)
    }
}

impl<'a, const PX: usize> Canvas<'a, PX> {
    pub fn of(out: &'a mut [u8], place: Place) -> Canvas<'a, PX> {
        Canvas { to: out.as_mut_ptr(), len: out.len(), place, _out: PhantomData }
    }

    /// The coded picture's columns `x` and rows `y`, as far as they are
    /// shown: `line(row, out)` gives the pixels of `x` in one coded row.
    ///
    /// # Safety
    /// No other thread is given a pixel of `x` and `y` while this runs.
    pub unsafe fn put(&self, x: Range<usize>, y: Range<usize>, mut line: impl FnMut(usize, &mut [u8])) {
        let place = &self.place;
        let [left, top, right, bottom] = place.crop;
        let cols = left.max(x.start)..right.min(x.end);
        let shown = top.max(y.start)..bottom.min(y.end);
        if cols.is_empty() || shown.is_empty() {
            return;
        }
        let row = PX * place.size.0;
        // Where the picture's pixel (x, y) goes, checked to be in it.
        let to = |x: usize, y: usize| {
            let (c, r) = place.at(x, y);
            assert!(c >= 0 && r >= 0 && (c as usize) < place.size.0 && (r as usize) < place.size.1);
            let at = r as usize * row + c as usize * PX;
            assert!(at + PX <= self.len);
            at
        };
        let width = PX * x.len();
        if place.upright() && cols == x {
            for y in shown {
                let (first, _) = (to(x.start, y), to(x.end - 1, y));
                // SAFETY: the pixels from the first column's to the last's of
                // one row, both checked to lie in the picture; this call's alone.
                line(y, unsafe { std::slice::from_raw_parts_mut(self.to.add(first), width) });
            }
            return;
        }
        let along = |l: [isize; 2]| (l[1] * row as isize) + l[0] * PX as isize;
        let step_x = along([place.col[1], place.row[1]]);
        let step_y = along([place.col[2], place.row[2]]);
        let rows_stay = step_x.unsigned_abs() == PX;
        // (Fewer of very long ones: a block that small is always to be had.)
        let rows = if rows_stay { 1 } else { BLOCK.min(crate::sys::spare::LARGEST / width).max(1) };
        let mut block = vec![0u8; rows * width];
        for y0 in shown.clone().step_by(rows) {
            let n = rows.min(shown.end - y0);
            for (k, out) in block.chunks_exact_mut(width).take(n).enumerate() {
                line(y0 + k, out);
            }
            let first = to(cols.start, y0);
            // (The place of a pixel is linear in x and y: with its corners a
            // rectangle lies in the picture.)
            to(cols.end - 1, y0);
            to(cols.start, y0 + n - 1);
            to(cols.end - 1, y0 + n - 1);
            let x0 = cols.start - x.start;
            let put = |x: usize, k: usize| {
                let from = &block[k * width + (x0 + x) * PX..][..PX];
                let at = first as isize + x as isize * step_x + k as isize * step_y;
                // SAFETY: inside the picture (the corners were checked), and
                // this call's alone.
                unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), self.to.offset(at), PX) };
            };
            // Along the picture's rows in the inner loop.
            if rows_stay {
                for k in 0..n {
                    for x in 0..cols.len() {
                        put(x, k);
                    }
                }
            } else {
                for x in 0..cols.len() {
                    for k in 0..n {
                        put(x, k);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The turns and mirrors a file can have, as (quarter turns, axis).
    pub const TURNS: [(u8, Option<u8>); 12] = [
        (0, None),
        (1, None),
        (2, None),
        (3, None),
        (0, Some(0)),
        (0, Some(1)),
        (1, Some(0)),
        (1, Some(1)),
        (2, Some(0)),
        (2, Some(1)),
        (3, Some(0)),
        (3, Some(1)),
    ];

    pub fn placed(mut p: Place, turn: (u8, Option<u8>)) -> Place {
        for _ in 0..turn.0 {
            p = p.quarter();
        }
        turn.1.map_or(p, |axis| p.mirrored(axis))
    }

    #[test]
    fn pixels_go_where_the_turns_put_them() {
        // Each step done on a picture of numbers, as the words of the
        // standard have it, against the place worked out in one go.
        type Grid = Vec<Vec<usize>>;
        let quarter = |g: Grid| -> Grid { (0..g[0].len()).rev().map(|x| g.iter().map(|r| r[x]).collect()).collect() };
        let picture: Grid = (0..6).map(|y| (0..8).map(|x| 10 * y + x).collect()).collect();
        for crop in [None, Some((2, 1, 5, 4))] {
            for turn in TURNS {
                let mut want = picture.clone();
                let mut place = Place::whole(8, 6);
                if let Some((l, t, w, h)) = crop {
                    want = want[t..t + h].iter().map(|r| r[l..l + w].to_vec()).collect();
                    place = place.cropped(l, t, w, h);
                }
                for _ in 0..turn.0 {
                    want = quarter(want);
                }
                match turn.1 {
                    Some(0) => want.reverse(),
                    Some(_) => want.iter_mut().for_each(|r| r.reverse()),
                    None => {}
                }
                let place = placed(place, turn);
                assert_eq!(place.size, (want[0].len(), want.len()), "{crop:?} {turn:?}");
                let [l, t, r, b] = place.crop;
                for y in t..b {
                    for x in l..r {
                        let (c, row) = place.at(x, y);
                        assert_eq!(want[row as usize][c as usize], picture[y][x], "{crop:?} {turn:?} ({x}, {y})");
                    }
                }
            }
        }
    }

    #[test]
    fn crops_start_on_whole_pixels() {
        assert_eq!(crop_start(5202, 5000, (0, 1)), Some(101));
        assert_eq!(crop_start(100, 41, (0, 1)), None, "half a pixel");
        assert_eq!(crop_start(100, 41, (1, 2)), Some(30));
        assert_eq!(crop_start(100, 41, (-59, 2)), Some(0));
        assert_eq!(crop_start(100, 41, (-61, 2)), None);
        assert_eq!(crop_start(100, 41, (59, 2)), Some(59));
        assert_eq!(crop_start(100, 41, (61, 2)), None);
        assert_eq!(crop_start(100, 40, (1, 0)), None);
        assert_eq!(crop_start(100, 40, (i32::MIN, u32::MAX)), None);
    }
}
