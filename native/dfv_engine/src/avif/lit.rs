//! An AVIF picture in a curve of its own (PQ, HLG, light ...; P6-F23), as it is
//! shown: its numbers as the rich road has them (`rich::Numbers`), all of their
//! bits, then `colour::nclx::Light`, and only then 8 bits and the page.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

use super::rich::{Numbers, Rows};
use super::yuv::on_page;
use super::{Canvas, Job, Out, Picture};
use crate::room::{filled, or_left_out};
use crate::colour::nclx::Light;
use crate::small::place::Place;

/// The picture's pixels: RGB on the page (`PX` 3), or RGBA (4).
pub(super) struct Lit<'a, const PX: usize> {
    canvas: Canvas<'a, PX>,
    light: &'a Light,
    numbers: Numbers,
    /// Nothing was seen through so far.
    pub opaque: AtomicBool,
}

impl<'a, const PX: usize> Lit<'a, PX> {
    /// None for a picture whose curve is sRGB's, or that has a profile. `place`: the
    /// picture's, or that of some rows.
    pub(super) fn new(p: &'a Picture, place: Place, out: &'a mut [u8]) -> Option<Lit<'a, PX>> {
        let light = p.light.as_ref()?;
        Some(Lit { canvas: Canvas::of(out, place), light, numbers: Numbers::new(p, u16::MAX), opaque: AtomicBool::new(true) })
    }
}

impl<const PX: usize> Out for Lit<'_, PX> {
    fn convert(&self, job: &Job, x: Range<usize>, y: Range<usize>) {
        let tiles = job.tiles();
        let cover = tiles.1.is_some();
        // (Without room for them the picture isn't used.)
        let room = Rows::new(x.len(), cover).and_then(|rows| Ok((rows, filled(if PX == 3 { 0 } else { 3 * x.len() })?)));
        let Some((mut rows, mut shown)) = or_left_out(room) else { return };
        let mut opaque = true;
        let line = |y: usize, out: &mut [u8]| {
            self.numbers.row(&tiles, job.p, x.clone(), y, &mut rows);
            let Rows { rgb: [r, g, b], cover: a, .. } = &rows;
            let byte = |a: u16| ((u32::from(a) + 128) / 257) as u8;
            if PX == 3 {
                self.light.shown([r, g, b], out);
                for (px, &a) in out.chunks_exact_mut(3).zip(a) {
                    if byte(a) < 255 {
                        opaque = false;
                        on_page(px, byte(a), false);
                    }
                }
                return;
            }
            self.light.shown([r, g, b], &mut shown);
            for (i, (px, rgb)) in out.chunks_exact_mut(PX).zip(shown.chunks_exact(3)).enumerate() {
                px[..3].copy_from_slice(rgb);
                px[3] = a.get(i).map_or(255, |&a| byte(a));
            }
        };
        // SAFETY: each row is given out once, and its tasks part it (`Out::convert`).
        unsafe { self.canvas.put(x.clone(), y, line) }
        self.opaque.fetch_and(opaque, Ordering::Relaxed);
    }
}
