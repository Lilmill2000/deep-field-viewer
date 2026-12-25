//! An AVIF picture for the rich road (`Whole::rich`, P6-E6): with its
//! transparency, and 16 bits a sample where the file has 10 or 12. Decoded and
//! turned as the frame's, only the last step is another: the colours come at
//! the file's own depth, and the opacity stays beside them.

use std::ops::Range;
use std::sync::atomic::AtomicI32;

use super::yuv::{deep_levels, deep_reversible, Sample};
use super::{Avif, Canvas, Colours, Job, Out, Picture, Tiles, Unheard};
use crate::budget::Budget;
use crate::error::Error;
use crate::rich::change::{divided, woven};
use crate::rich::read::blank;
use crate::rich::{self, More};
use crate::sniff::Kind;

/// What `read` gives of `p`.
pub(super) fn more(p: &Picture) -> Option<More> {
    let deep = p.bits() > 8 || p.alpha.as_ref().is_some_and(|a| a.stream.format.bits > 8);
    let alpha = p.alpha.is_some();
    (alpha || deep).then_some(More { alpha, bits: if deep { 16 } else { 8 }, brightened: false, measured: Some(false) })
}

pub(super) fn read(file: &Avif, more: More, budget: Budget, cancel: &AtomicI32) -> Result<rich::Picture, Error> {
    let (p, wide) = (&file.picture, more.bits > 8);
    let size = (p.place.size.0 as u32, p.place.size.1 as u32);
    let mut picture = blank(Kind::Avif, 1, size, more.alpha, more.bits, file.scratch, budget)?;
    let to = picture.samples.bytes_mut();
    match (more.alpha, wide) {
        (true, true) => made::<8>(file, to, wide, budget.workers, cancel),
        (false, _) => made::<6>(file, to, wide, budget.workers, cancel),
        (true, false) => made::<4>(file, to, wide, budget.workers, cancel),
    }?;
    Ok(picture)
}

fn made<const PX: usize>(file: &Avif, to: &mut [u8], wide: bool, workers: usize, cancel: &AtomicI32) -> Result<(), Error> {
    let p = &file.picture;
    let top = if wide { u16::MAX } else { 255 };
    let levels = |l: &super::Layer| deep_levels(l.stream.format.bits, l.stream.full_range, top);
    let out = Rich::<PX> {
        canvas: Canvas::of(to, p.place),
        wide,
        top,
        widen: deep_levels(p.bits(), true, top),
        alone: match &p.colours {
            Colours::Grey(_, full) | Colours::Plain(_, full) => deep_levels(p.colour.stream.format.bits, *full, top),
            _ => Vec::new(),
        },
        cover: p.alpha.as_ref().map(levels),
    };
    Job::new(p, &file.data, &out, cancel, workers, &Unheard).run()
}

/// The pixels of a rich picture, of `PX` bytes.
struct Rich<'a, const PX: usize> {
    canvas: Canvas<'a, PX>,
    /// 16 bits a sample, not 8; and the greatest.
    wide: bool,
    top: u16,
    /// What a colour at the file's depth is in these.
    widen: Vec<u16>,
    /// And what a sample is that stands alone: grey, or red, green or blue as they are; opacity.
    alone: Vec<u16>,
    cover: Option<Vec<u16>>,
}

impl<const PX: usize> Out for Rich<'_, PX> {
    fn convert(&self, job: &Job, x: Range<usize>, y: Range<usize>) {
        let (colours, alpha) = job.tiles();
        let mut rows = Rows::new(x.len(), alpha.is_some());
        let line = |y: usize, out: &mut [u8]| {
            self.colours(&colours, job.p, x.clone(), y, &mut rows);
            let Rows { rgb, cover, .. } = &mut rows;
            if let (Some(a), Some(levels)) = (&alpha, &self.cover) {
                numbers(a, 0, x.clone(), y, cover);
                looked_up(cover, levels);
                if job.p.premultiplied {
                    rgb.iter_mut().for_each(|row| divided(row, cover, self.top));
                }
            }
            woven([&rgb[0], &rgb[1], &rgb[2]], alpha.is_some().then_some(&cover[..]), self.wide, out);
        };
        // SAFETY: each row is given out once, and its tasks part it (`Out::convert`).
        unsafe { self.canvas.put(x.clone(), y, line) }
    }
}

/// What a row is made in.
struct Rows {
    rgb: [Vec<u16>; 3],
    cover: Vec<u16>,
    luma: Vec<u16>,
    uv: Vec<i16>,
}

impl Rows {
    fn new(n: usize, cover: bool) -> Rows {
        Rows { rgb: [(); 3].map(|_| vec![0; n]), cover: vec![0; if cover { n } else { 0 }], luma: vec![0; n], uv: Vec::new() }
    }
}

impl<const PX: usize> Rich<'_, PX> {
    /// The colours of pixels `x` of row `y`.
    fn colours(&self, tiles: &Tiles, p: &Picture, x: Range<usize>, y: usize, rows: &mut Rows) {
        let bits = tiles.layer.stream.format.bits;
        let Rows { rgb, luma, uv, .. } = rows;
        match &p.colours {
            Colours::Grey(..) => {
                numbers(tiles, 0, x, y, luma);
                looked_up(luma, &self.alone);
                rgb.iter_mut().for_each(|row| row.copy_from_slice(luma));
            }
            Colours::Plain(..) => {
                // (Green, blue, red.)
                for (plane, k) in [(0, 1), (1, 2), (2, 0)] {
                    numbers(tiles, plane, x.clone(), y, &mut rgb[k]);
                    looked_up(&mut rgb[k], &self.alone);
                }
            }
            Colours::Reversible => {
                let [a, b, c] = rgb;
                numbers(tiles, 0, x.clone(), y, a);
                numbers(tiles, 1, x.clone(), y, b);
                numbers(tiles, 2, x, y, c);
                for ((a, b), c) in a.iter_mut().zip(b).zip(c) {
                    [*a, *b, *c] = deep_reversible(*a, *b, *c, bits).map(|v| self.widen[usize::from(v)]);
                }
            }
            Colours::Matrix(look) => {
                numbers(tiles, 0, x.clone(), y, luma);
                if bits > 8 {
                    tiles.chroma::<u16>(&p.siting, x, y, uv);
                } else {
                    tiles.chroma::<u8>(&p.siting, x, y, uv);
                }
                let [a, b, c] = &mut *rgb;
                look.deep_row(luma, uv, ((1u32 << bits) - 1) as u16, [a, b, c]);
                if self.widen.len() - 1 != usize::from(self.top) {
                    rgb.iter_mut().for_each(|row| looked_up(row, &self.widen));
                }
            }
        }
    }
}

/// `levels[v]` for each number of `row`; one that is too large (see `Sample`)
/// as the largest: dav1d's ARM code leaves such in a damaged picture.
fn looked_up(row: &mut [u16], levels: &[u16]) {
    let most = levels.len() - 1;
    row.iter_mut().for_each(|v| *v = levels[usize::from(*v).min(most)]);
}

/// Samples `x` of row `y` of a plane.
fn numbers(tiles: &Tiles, plane: usize, x: Range<usize>, y: usize, to: &mut [u16]) {
    fn of<T: Sample>(tiles: &Tiles, plane: usize, x: Range<usize>, y: usize, to: &mut [u16]) {
        for (at, part) in tiles.parts::<T>(plane, x, y) {
            to[at..].iter_mut().zip(part).for_each(|(o, v)| *o = v.number());
        }
    }
    if tiles.layer.stream.format.bits > 8 {
        of::<u16>(tiles, plane, x, y, to)
    } else {
        of::<u8>(tiles, plane, x, y, to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Samples past the file's depth, which dav1d gave of a damaged picture
    /// on ARM only (2026-12-25), and which ended the program there.
    #[test]
    fn a_sample_past_the_depth_is_the_largest() {
        for bits in [8, 10, 12] {
            for full in [false, true] {
                let levels = deep_levels(bits, full, u16::MAX);
                let mut row: Vec<u16> = (0..=u16::MAX).collect();
                looked_up(&mut row, &levels);
                assert_eq!(row[..1 << bits], levels, "{bits} bits");
                assert!(row[1 << bits..].iter().all(|&v| v == u16::MAX), "{bits} bits");
            }
        }
    }
}
