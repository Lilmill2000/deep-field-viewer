//! What the ten old kinds share: numbers out of the file, the picture's
//! memory, and its rows, made by several threads where there are many.
//!
//! Their pictures are handed on as 8-bit grey or as RGB on the page: what is
//! transparent is laid on it here, by `tone::to_rgb8`'s sum, as the rows are made.

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};

use super::super::jp2::wave::zeroes;
use super::super::{check_room, incomplete, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::error::Error;
use crate::messages;
use crate::small::{said, Refused};
use crate::work::{spread, workers_for_in, COPY_BYTES};
use crate::PAGE;

/// Bytes of the picture a thread makes at a time.
const PART: usize = 1 << 20;

/// The colours of 1-bit pictures: 0 is black.
pub const BLACK_WHITE: [[u8; 3]; 2] = [[0; 3], [255; 3]];

pub fn be16(d: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?) as usize)
}

pub fn le16(d: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?) as usize)
}

pub fn be32(d: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?) as usize)
}

pub fn le32(d: &[u8], at: usize) -> Option<usize> {
    be32(d, at).map(|v| (v as u32).swap_bytes() as usize)
}

/// A picture of 1 (grey) or 3 (RGB) channels before its rows are made. What a
/// row leaves out is black.
pub struct Page {
    pub width: usize,
    pub height: usize,
    pub line: usize,
    pub px: Vec<u8>,
}

impl Page {
    /// The memory for it, once it is known that there is room. `have`: the bytes
    /// that the file has for the picture, and `need`: those it takes at the least,
    /// so that a few bytes that promise a huge one get none.
    pub fn new(width: usize, height: usize, channels: usize, budget: Budget, kind: &str, have: usize, need: u128) -> Result<Page, Refused> {
        room(width, height, channels, budget, kind, have, need)?;
        let line = width * channels;
        let px = zeroes(line * height).ok_or_else(|| Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ)))?;
        Ok(Page { width, height, line, px })
    }

    /// Have `row` make each row, given its number from the top.
    pub fn rows(mut self, budget: Budget, row: &(dyn Fn(usize, &mut [u8]) -> bool + Sync)) -> Read {
        let line = self.line;
        let whole = make(&mut self.px, line, budget.workers, &AtomicI32::new(0), &|first, out| {
            let mut whole = true;
            for (y, out) in (first..).zip(out.chunks_exact_mut(line)) {
                whole &= row(y, out);
            }
            whole
        });
        self.got(whole)
    }

    /// `rows` for a picture whose rows can only be made one after the other.
    pub fn rows_in_order(mut self, row: &mut dyn FnMut(usize, &mut [u8]) -> bool) -> Read {
        let mut whole = true;
        for (y, out) in self.px.chunks_exact_mut(self.line).enumerate() {
            whole &= row(y, out);
        }
        self.got(whole)
    }

    /// `whole`: nothing of it was missing in the file.
    pub fn got(self, whole: bool) -> Read {
        let Page { width, height, line, px } = self;
        let mut got = Got::new(Array { width, height, channels: line / width, values: Values::U8(px) });
        got.warning = (!whole).then(|| messages::DAMAGED_PART.to_string());
        Ok(got)
    }
}

/// `Page::new`'s questions alone.
pub fn room(width: usize, height: usize, channels: usize, budget: Budget, kind: &str, have: usize, need: u128) -> Result<(), Refused> {
    if width == 0 || height == 0 {
        return Err(said("the picture has no pixels"));
    }
    if need > have as u128 {
        return Err(incomplete(kind, have as u64, need));
    }
    check_room(width, height, channels, budget, kind)
}

/// How many rows of `line` bytes a thread makes at a time.
pub fn at_a_time(line: usize) -> usize {
    (PART / line).max(1)
}

/// Have `part` make the rows of `px`, `at_a_time` of them, given the number of the
/// first; false when something of them is missing.
pub fn make(px: &mut [u8], line: usize, workers: usize, cancel: &AtomicI32, part: &(dyn Fn(usize, &mut [u8]) -> bool + Sync)) -> bool {
    let (whole, some) = (AtomicBool::new(true), at_a_time(line));
    let workers = workers_for_in(px.len(), COPY_BYTES, workers);
    let parts: Vec<_> = px.chunks_mut(some * line).map(Mutex::new).collect();
    spread(parts.len(), workers, |i| {
        if cancel.load(Relaxed) == 0 && !part(i * some, &mut parts[i].lock().unwrap_or_else(PoisonError::into_inner)) {
            whole.store(false, Relaxed);
        }
    });
    whole.into_inner()
}

/// A picture whose rows are made at the load (`Got::later`): `row` makes each, of
/// a byte a pixel when it is grey, else of RGB, with what `begin` gives for those
/// from a number on.
pub fn later<T>(
    (width, height, grey): (usize, usize, bool),
    begin: impl Fn(usize) -> T + Send + Sync + 'static,
    row: impl Fn(&mut T, usize, &mut [u8]) -> bool + Send + Sync + 'static,
) -> Got {
    let mut got = Got::new(Array { width, height, channels: if grey { 1 } else { 3 }, values: Values::U8(Vec::new()) });
    got.later = Some(Box::new(move |first, out| {
        let (mut state, mut whole) = (begin(first), true);
        let mut greys = vec![0; if grey { width } else { 0 }];
        for (y, out) in (first..).zip(out.chunks_exact_mut(width * 3)) {
            whole &= row(&mut state, y, if grey { &mut greys } else { &mut *out });
            // (`greys` is empty when the row has its colours.)
            out.as_chunks_mut::<3>().0.iter_mut().zip(&greys).for_each(|(px, &v)| *px = [v; 3]);
        }
        whole
    }));
    got
}

/// `ink` with opacity `alpha` on the page.
#[inline(always)]
pub fn on_page(ink: u8, alpha: u8) -> u8 {
    let (ink, alpha) = (ink as u32, alpha as u32);
    ((ink * alpha + PAGE[0] as u32 * (255 - alpha) + 127) / 255) as u8
}

/// A row of numbers of `depth` bits (1, 2, 4 or 8; the first in a byte's high
/// bits), each a colour of `palette`; false when `src` is too short. A number
/// that the palette lacks is black.
pub fn indexed<const C: usize>(src: &[u8], depth: usize, palette: &[[u8; C]], out: &mut [u8]) -> bool {
    let mut all = [[0; C]; 256];
    all.iter_mut().zip(palette).for_each(|(a, p)| *a = *p);
    let mask = (0xFFu16 >> (8 - depth)) as u8;
    let mut left = out.chunks_exact_mut(C);
    for &b in src {
        for i in 0..8 / depth {
            let Some(px) = left.next() else { return true };
            px.copy_from_slice(&all[(b >> (8 - depth * (i + 1)) & mask) as usize]);
        }
    }
    left.next().is_none()
}

/// 256 reds, then the greens and the blues, as the colours they are.
pub fn planar_palette(p: &[u8]) -> Vec<[u8; 3]> {
    let n = p.len() / 3;
    (0..n.min(256)).map(|i| [p[i], p[n + i], p[2 * n + i]]).collect()
}

/// A row from its planes (1: grey, 2: grey and its opacity, 3: RGB, 4: RGB and
/// its opacity); false when one of them is too short.
pub fn from_planes(planes: &[&[u8]], out: &mut [u8]) -> bool {
    match *planes {
        [v] => out.iter_mut().zip(v).for_each(|(o, &v)| *o = v),
        [v, a] => out.iter_mut().zip(v).zip(a).for_each(|((o, &v), &a)| *o = on_page(v, a)),
        [r, g, b, ..] => {
            for (((px, &r), &g), &b) in out.as_chunks_mut::<3>().0.iter_mut().zip(r).zip(g).zip(b) {
                *px = [r, g, b];
            }
            if let Some(&a) = planes.get(3) {
                cover(out, a);
            }
        }
        [] => {}
    }
    let width = out.len() / if planes.len() < 3 { 1 } else { 3 };
    planes.iter().all(|p| p.len() >= width)
}

/// Lays RGB pixels of these opacities on the page.
pub fn cover(rgb: &mut [u8], alphas: &[u8]) {
    for (px, &a) in rgb.chunks_exact_mut(3).zip(alphas) {
        px.iter_mut().for_each(|v| *v = on_page(*v, a));
    }
}

/// What the numbers 0 to 255 of a colour difference add, `k` for each step from
/// `zero`, as C rounds it.
pub fn steps(k: f64, zero: f64) -> [i32; 256] {
    std::array::from_fn(|v| (k * (v as f64 - zero) + 0.5) as i32)
}
