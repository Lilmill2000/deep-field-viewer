//! What floats and wide whole numbers are shown by on the plain road: the
//! stretch of a sample of them (`tone`), of those that can be seen (P6-F21).
//!
//! A pixel of opacity 0 mostly holds zeros, and a cut-out has more of those than
//! of its picture: with them counted the picture came out all white. Others hold
//! a number that stands for "nothing measured here", 1e6 or the largest there is:
//! with that counted it came out black. So of a page with opacity only the pixels
//! are asked whose opacity is not 0 in 8 bits, in the colours they had before it
//! was multiplied in. But floats of which all pixels together say that 0 to 1 is
//! to be shown as it is are shown so (`as_is`): a dark one is meant to be dark.
//! The rich road has the same rule (`rich::Picked`).

use std::sync::atomic::AtomicI32;

use super::samples::{self, Dtype, Num};
use super::tone::{self, Measured, Stretch};
use crate::error::Error;
use crate::work::workers_for_in;

/// Which of a pixel's samples say how it is shown.
#[derive(Clone, Copy, Debug)]
pub(super) struct Scale {
    pub dt: Dtype,
    pub colours: usize,
    pub alpha: Option<usize>,
    pub premultiplied: bool,
}

/// Whether `s`, asked of all pixels, stands without asking which can be seen.
pub(super) fn as_is(s: Stretch, dt: Dtype) -> bool {
    dt.num == Num::F && (s.lo, s.hi, s.c0, s.m) == (0.0, 1.0, 0.0, 0.5)
}

impl Scale {
    /// The values taken of a pixel: its colours, and its opacity after them.
    fn kept(&self) -> usize {
        self.colours + self.alpha.is_some() as usize
    }

    /// Room for those of `n` pixels more.
    pub fn room(&self, n: usize, out: &mut Vec<f64>) -> Result<(), Error> {
        crate::room::more(out, n * self.kept())
    }

    /// Those of the pixel `px`.
    #[inline]
    pub fn take(&self, px: &[u8], out: &mut Vec<f64>) {
        let size = self.dt.size;
        let value = |k: usize| samples::value(self.dt, &px[k * size..][..size]);
        for k in 0..self.colours {
            out.push(value(k));
        }
        if let Some(alpha) = self.alpha {
            out.push(value(alpha));
        }
    }

    /// How `values`, taken of many pixels, are shown.
    pub fn stretch(&self, values: &[f64], workers: usize) -> Result<Stretch, Error> {
        let ask = |sample: &Sample| tone::stretch_of(sample, self.dt, workers_for_in(sample.parts(), 2, workers), &AtomicI32::new(0));
        let all = ask(&Sample { of: self, values, seen: false })?;
        let seen = Sample { of: self, values, seen: true };
        // (Nothing to be seen at all: then it is all the same.)
        if self.alpha.is_none() || as_is(all, self.dt) || !seen.any() {
            return Ok(all);
        }
        ask(&seen)
    }

    /// What the colours of a pixel are divided by to be as they were; None: it can't be seen.
    #[inline]
    fn seen(&self, px: &[f64]) -> Option<f64> {
        let full = if self.dt.num == Num::F { 1.0 } else { self.dt.int_range().1 };
        let a = px[self.colours] / full;
        (a >= 0.5 / 255.0).then_some(if self.premultiplied { a } else { 1.0 })
    }
}

struct Sample<'a> {
    of: &'a Scale,
    values: &'a [f64],
    /// Only the pixels that can be seen count.
    seen: bool,
}

impl Sample<'_> {
    /// Values of a part.
    fn part(&self) -> usize {
        tone::PART / self.of.kept() * self.of.kept()
    }
}

impl Measured for Sample<'_> {
    fn count(&self) -> usize {
        self.values.len() / self.of.kept() * self.of.colours
    }

    fn parts(&self) -> usize {
        self.values.len().div_ceil(self.part())
    }

    fn each(&self, part: usize, take: &mut dyn FnMut(&[f64])) {
        let part = self.values.chunks(self.part()).nth(part).unwrap_or_default();
        if self.of.alpha.is_none() {
            return take(part);
        }
        let colours = self.of.colours;
        let (mut some, mut n) = ([0.0; 768], 0);
        for px in part.chunks_exact(self.of.kept()) {
            let by = match self.seen.then(|| self.of.seen(px)) {
                Some(None) => continue,
                Some(Some(by)) => by,
                None => 1.0,
            };
            if n + colours > some.len() {
                take(&some[..n]);
                n = 0;
            }
            (0..colours).for_each(|k| some[n + k] = px[k] / by);
            n += colours;
        }
        take(&some[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F32: Dtype = Dtype { num: Num::F, size: 4 };

    #[test]
    fn what_cannot_be_seen_does_not_count() {
        // Nine pixels of nothing to one from 0 to 1, at half their brightness.
        for premultiplied in [false, true] {
            let of = Scale { dt: F32, colours: 1, alpha: Some(1), premultiplied };
            let of_hidden = |hidden: f64, white: f64| -> Vec<f64> {
                let by = if premultiplied { 2000.0 } else { 1000.0 };
                (0..40_000).flat_map(|i| if i % 10 == 0 { [(i % 1000) as f64 / by * white, 0.5] } else { [hidden, 0.0] }).collect()
            };
            let values = of_hidden(0.0, 1.0);
            let s = of.stretch(&values, 4).unwrap();
            assert_eq!((s.lo, s.hi, s.c0, s.m), (0.0, 1.0, 0.0, 0.5));
            // Hidden numbers brighter than any other: the scale is the picture's all the same.
            for hidden in [65535.0, 1e6, f32::MAX as f64, -1e30] {
                assert_eq!(of.stretch(&of_hidden(hidden, 1.0), 4).unwrap(), s, "{hidden}");
                let heights = of.stretch(&of_hidden(hidden, 3000.0), 4).unwrap();
                assert_eq!(heights, of.stretch(&of_hidden(0.0, 3000.0), 4).unwrap(), "{hidden}");
                assert!(heights.hi > 2900.0 && heights.hi < 3001.0, "{heights:?}");
            }
            // Without an opacity it is a dark picture.
            let plain = Scale { alpha: None, ..of };
            let colours: Vec<f64> = values.chunks(2).map(|v| v[0]).collect();
            let s = plain.stretch(&colours, 4).unwrap();
            assert!(s.m < 0.5);
            assert_eq!(s, tone::tiff_stretch(colours, F32));
        }
        // Whole numbers of 32 bits, 16 of them used where there is something to be seen.
        let of = Scale { dt: Dtype { num: Num::U, size: 4 }, colours: 1, alpha: Some(1), premultiplied: false };
        let full = u32::MAX as f64;
        let values: Vec<f64> = (0..40_000).flat_map(|i| if i % 10 == 0 { [(i % 3000 * 21) as f64, full] } else { [full, 0.0] }).collect();
        assert_eq!(of.stretch(&values, 4).unwrap().hi, 65535.0);
        // Nothing to be seen: as if all could be.
        let of = Scale { dt: F32, colours: 1, alpha: Some(1), premultiplied: false };
        let values: Vec<f64> = (0..4000).flat_map(|i| [i as f64, 0.0]).collect();
        assert_eq!(of.stretch(&values, 1).unwrap(), tone::tiff_stretch((0..4000).map(|i| i as f64).collect(), F32));
    }
}
