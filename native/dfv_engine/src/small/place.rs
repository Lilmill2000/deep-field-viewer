//! Where the pixels of a coded picture go in the upright one: a HEIF file's
//! crop and turns (`clap`, `irot`, `imir`), worked out once ([`Place`]) and
//! kept to as rows of pixels are written straight into the picture
//! ([`Canvas`]), so that there is no second picture to turn. For HEIC
//! (`heic.rs`) and AVIF (`crate::avif`).

use std::marker::PhantomData;
use std::ops::Range;
use std::sync::OnceLock;

use crate::error::Error;
use crate::room::places;
use crate::work::{spread_apart, workers_for_in};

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

    /// The rows `y` of the upright picture, as if they were all of it.
    pub fn rows(mut self, y: Range<usize>) -> Place {
        let by = self.row[1] + self.row[2];
        // The coded rows (or columns) that the first and the last of them are.
        let from = |y: usize| ((y as isize - self.row[0]) * by) as usize;
        let (a, b) = (from(y.start), from(y.end - 1));
        let k = usize::from(self.row[1] == 0);
        (self.crop[k], self.crop[k + 2]) = (a.min(b), a.max(b) + 1);
        self.row[0] -= y.start as isize;
        self.size.1 = y.len();
        self
    }

    /// What is turned into RGB for the pixels shown ([`parted`]): from an even column on,
    /// where halved chroma has a sample. The tiles of every layer must reach that far.
    pub fn from_even(&self) -> [usize; 4] {
        let [left, top, right, bottom] = self.crop;
        [left & !1, top, right, bottom]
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

/// The columns and the rows of tiles, `grid` of them of the size `tile`, that the
/// pixels `[left, top, right, bottom]` of the picture need, with a sample of chroma
/// more on every side (`halved`: as shifts, across and down).
pub(crate) fn tiles_under(grid: (usize, usize), tile: (usize, usize), crop: [usize; 4], halved: (usize, usize)) -> [Range<usize>; 2] {
    let along = |n: usize, tile: usize, from: usize, to: usize, more: usize| (from.saturating_sub(more) / tile).min(n - 1)..(to + more).div_ceil(tile).min(n);
    let [l, t, r, b] = crop;
    [along(grid.0, tile.0, l, r, 2 * halved.0), along(grid.1, tile.1, t, b, 2 * halved.1)]
}

/// `f` for the coded pixels of `place` in parts, by at most `workers` threads that are
/// not the pool's: `rows` rows at a time of whole ones, or 128 columns where they
/// become rows. (All of [`Place::from_even`].)
pub(crate) fn parted(place: &Place, rows: usize, workers: usize, f: &(dyn Fn(Range<usize>, Range<usize>) + Sync)) {
    /// Pixels that are worth another thread to turn into RGB.
    const PIXELS_A_WORKER: usize = 1 << 17;
    let [left, top, right, bottom] = place.from_even();
    let (x, y, rows_stay) = (left..right, top..bottom, place.col[1] != 0);
    let (along, step) = if rows_stay { (&y, rows) } else { (&x, 128) };
    let workers = workers_for_in(x.len() * y.len(), PIXELS_A_WORKER, workers);
    spread_apart(along.len().div_ceil(step), workers, &|k| {
        let part = along.start + k * step..along.end.min(along.start + (k + 1) * step);
        if rows_stay { f(x.clone(), part) } else { f(part, y.clone()) }
    });
}

/// The decoded tiles of a picture that is made a few rows at a time (`big`).
pub(crate) struct Kept<F> {
    grid: (usize, usize),
    tile: (usize, usize),
    /// Row by row; those not needed yet, or not any more, are empty.
    pub tiles: Vec<OnceLock<F>>,
}

impl<F> Kept<F> {
    pub fn new(grid: (usize, usize), tile: (usize, usize)) -> Result<Kept<F>, Error> {
        Ok(Kept { grid, tile, tiles: places(grid.0 * grid.1)? })
    }

    /// Get ready for the pixels `crop`: the tiles `missing` for them, and of the
    /// others those let go that lie more than `slack` rows or columns of tiles away.
    /// (Rows are asked for in about their order: a thread may be a little ahead.)
    pub fn turn_over(&mut self, crop: [usize; 4], halved: (usize, usize), slack: usize, mut missing: impl FnMut(usize)) {
        let [across, down] = tiles_under(self.grid, self.tile, crop, halved);
        let near = |r: &Range<usize>, k: usize| k + slack >= r.start && k < r.end + slack;
        for (i, tile) in self.tiles.iter_mut().enumerate() {
            let (x, y) = (i % self.grid.0, i / self.grid.0);
            if !near(&across, x) || !near(&down, y) {
                tile.take();
            } else if across.contains(&x) && down.contains(&y) && tile.get().is_none() {
                missing(i);
            }
        }
    }

    /// The most tiles there are at once, if `rows` rows of the picture are asked for
    /// at a time, or columns where it lies on its `side`.
    pub fn most(&self, side: bool, rows: usize, slack: usize) -> usize {
        let ((n, tile), other) = if side { ((self.grid.0, self.tile.0), self.grid.1) } else { ((self.grid.1, self.tile.1), self.grid.0) };
        ((rows + 2).div_ceil(tile) + 1 + 2 * slack).min(n) * other
    }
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
    fn some_rows_come_from_their_part_of_it() {
        for crop in [None, Some((2, 1, 5, 4))] {
            for turn in TURNS {
                let mut whole = Place::whole(8, 6);
                if let Some((l, t, w, h)) = crop {
                    whole = whole.cropped(l, t, w, h);
                }
                let whole = placed(whole, turn);
                for y0 in 0..whole.size.1 {
                    for y1 in y0 + 1..=whole.size.1 {
                        let part = whole.rows(y0..y1);
                        assert_eq!(part.size, (whole.size.0, y1 - y0));
                        let [l, t, r, b] = part.crop;
                        assert_eq!((r - l) * (b - t), part.size.0 * part.size.1, "{crop:?} {turn:?} {y0}..{y1}");
                        for (x, y) in (t..b).flat_map(|y| (l..r).map(move |x| (x, y))) {
                            let ((c, row), all) = (part.at(x, y), whole.at(x, y));
                            assert!((0..(y1 - y0) as isize).contains(&row) && (c, row + y0 as isize) == all, "{crop:?} {turn:?} {y0}..{y1}");
                        }
                    }
                }
            }
        }
        assert_eq!(tiles_under((4, 3), (64, 64), [64, 0, 128, 64], (1, 1)), [0..3, 0..2]);
        assert_eq!(tiles_under((4, 3), (64, 64), [64, 0, 128, 64], (0, 0)), [1..2, 0..1]);
        assert_eq!(tiles_under((4, 3), (64, 64), [200, 130, 251, 190], (1, 0)), [3..4, 2..3]);
    }

    #[test]
    fn tiles_are_kept_while_they_are_near() {
        let mut kept = Kept::<usize>::new((2, 4), (64, 64)).unwrap();
        let mut ask = |y0: usize, y1: usize, slack: usize| {
            let mut missing = Vec::new();
            kept.turn_over([0, y0, 100, y1], (1, 1), slack, |i| missing.push(i));
            missing.iter().for_each(|&i| kept.tiles[i].set(i).unwrap());
            (missing, kept.tiles.iter().filter(|t| t.get().is_some()).count())
        };
        assert_eq!(ask(0, 32, 0), (vec![0, 1], 2));
        assert_eq!(ask(32, 64, 0), (vec![2, 3], 4));
        assert_eq!(ask(64, 96, 0), (vec![], 4), "the chroma above them");
        assert_eq!(ask(96, 120, 0), (vec![], 2));
        assert_eq!(ask(192, 256, 1), (vec![4, 5, 6, 7], 6));
        assert_eq!(ask(66, 100, 1), (vec![], 4), "a thread that was behind");
        let most = |side, rows, slack| kept.most(side, rows, slack);
        assert_eq!([most(false, 64, 0), most(false, 60, 0), most(false, 64, 1), most(true, 1, 0)], [6, 4, 8, 8]);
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
