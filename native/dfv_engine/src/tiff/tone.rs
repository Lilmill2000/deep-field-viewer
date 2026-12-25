//! Tone mapping of floating-point and wide whole-number TIFFs (T15; design
//! Appendix A.5): `formats.tiff_stretch`, `_black_white`, `_tone`, `_curve`
//! and `_mtf` (formats.py:1754-1903), with numpy's arithmetic: percentiles
//! by numpy's "linear" rule (and its `_lerp`), medians as numpy's mean of the
//! middle two, and the curve in float32 where Python's is.
//!
//! The numbers are only read. Which of them is the n-th smallest is found by
//! going through them (`Passes::by_size`), so a picture can be measured where
//! it lies, on several threads, and a stop is heard within a few milliseconds.

use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use super::samples::{Dtype, Num};
use crate::colour::profile_is_srgb;
use crate::error::Error;
use crate::work::run_tasks;

/// The numbers a scale is measured on, in parts for different threads, which
/// ask for each several times.
pub(super) trait Measured: Sync {
    /// How many there are, or a few more.
    fn count(&self) -> usize;
    fn parts(&self) -> usize;
    /// `take` the numbers of a part, some at a time. (Those that aren't
    /// finite don't count.)
    fn each(&self, part: usize, take: &mut dyn FnMut(&[f64]));

    /// Whether there are any at all.
    fn any(&self) -> bool {
        (0..self.parts()).any(|part| {
            let mut any = false;
            self.each(part, &mut |some| any |= !some.is_empty());
            any
        })
    }
}

/// Measured in a part, about: under a millisecond's work.
pub(super) const PART: usize = 1 << 17;

impl Measured for &[f64] {
    fn count(&self) -> usize {
        self.len()
    }

    fn parts(&self) -> usize {
        self.len().div_ceil(PART)
    }

    fn each(&self, part: usize, take: &mut dyn FnMut(&[f64])) {
        take(self.chunks(PART).nth(part).unwrap_or_default());
    }
}

/// Memory that `count` numbers take to measure, about.
pub(super) fn memory(count: usize) -> u64 {
    (8 * SOME + 8 * MANY.min(count / 30)) as u64
}

/// Bits of a number's order that a pass counts by.
const DIGIT: u32 = 12;
/// So few numbers are left to choose from: they are put in order.
const FEW: usize = 1 << 14;
/// Numbers taken from all over to see about where each must lie.
const SOME: usize = 1 << 14;
/// Room for so many to choose from, at most. (Of 8 million it takes some 200,000.)
const MANY: usize = 1 << 19;

/// A bit pattern that is larger for the larger number (-0 is 0).
#[inline]
fn order(v: f64) -> u64 {
    let (size, sign) = (v.to_bits() << 1 >> 1, (v.to_bits() as i64 >> 63) as u64);
    ((size ^ sign).wrapping_sub(sign)).wrapping_add(1 << 63)
}

/// The number whose `order` that is.
fn number(order: u64) -> f64 {
    let size = f64::from_bits(order.abs_diff(1 << 63));
    if order < 1 << 63 { -size } else { size }
}

/// Of each beginning that numbers are looked for under: how many go on with
/// which bits, and the smallest and the largest of them all.
struct Counts<const K: usize> {
    with: [[u32; 1 << DIGIT]; K],
    ends: [(u64, u64); K],
}

/// Of the numbers between two: how many are smaller, are the one, are the
/// other, and all the rest.
#[derive(Default)]
struct Between {
    below: usize,
    least: usize,
    most: usize,
    rest: Vec<u64>,
}

/// Goes through numbers, as often as it takes.
struct Passes<'a> {
    numbers: &'a dyn Measured,
    workers: usize,
    cancel: &'a AtomicI32,
    /// One of every so many numbers, about `SOME`.
    some: Vec<f64>,
    /// That is all of them.
    all: bool,
}

impl<'a> Passes<'a> {
    fn new(numbers: &'a dyn Measured, workers: usize, cancel: &'a AtomicI32) -> Result<Self, Error> {
        let mut passes = Passes { numbers, workers, cancel, some: Vec::new(), all: false };
        let of = numbers.count().div_ceil(SOME).max(1);
        let some = Mutex::new((Vec::new(), true));
        passes.pass(|part| {
            let (mut mine, mut fits) = (Vec::new(), true);
            // One out of each `of`, never the same: every third is a red one.
            let (mut r, mut seen, mut nth) = (part as u32 + 1, 0, 0);
            let mut next = |nth: usize| {
                r = r.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                nth * of + (r >> 8) as usize % of
            };
            let mut at = next(0);
            numbers.each(part, &mut |more| {
                while let Some(&v) = more.get(at - seen) {
                    if v.is_finite() && fits {
                        fits = mine.try_reserve(1).is_ok();
                        if fits {
                            mine.push(v);
                        }
                    }
                    nth += 1;
                    at = next(nth);
                }
                seen += more.len();
            });
            let mut some = some.lock().unwrap_or_else(PoisonError::into_inner);
            some.1 &= fits && some.0.try_reserve(mine.len()).is_ok();
            if some.1 {
                some.0.append(&mut mine);
            }
        })?;
        let (some, fits) = some.into_inner().unwrap_or_else(PoisonError::into_inner);
        if fits {
            (passes.some, passes.all) = (some, of == 1);
        }
        Ok(passes)
    }

    fn each(&self, part: usize, mut take: impl FnMut(f64)) {
        self.numbers.each(part, &mut |some| some.iter().copied().filter(|v| v.is_finite()).for_each(&mut take));
    }

    fn pass(&self, part: impl Fn(usize) + Sync) -> Result<(), Error> {
        run_tasks(self.numbers.parts(), self.workers, self.cancel, |i| {
            part(i);
            Ok(())
        })
    }

    /// With all `n` numbers in a row by `of`: what `of` is at the places
    /// `places(n)`, which rise, and `n`. None when there is no number.
    fn by_size<const K: usize>(&self, of: impl Fn(f64) -> f64 + Sync, places: impl Fn(usize) -> [usize; K]) -> Result<Option<([f64; K], usize)>, Error> {
        let mut some = Vec::new();
        if some.try_reserve_exact(self.some.len()).is_ok() {
            some.extend(self.some.iter().map(|&v| order(of(v))));
            some.sort_unstable();
            if self.all {
                let n = some.len();
                return Ok((n > 0).then(|| (places(n).map(|at| number(some[at])), n)));
            }
            if let Some(found) = self.where_some_say(&some, &of, &places)? {
                return Ok(Some(found));
            }
        }
        drop(some);
        self.by_counting(&of, &places)
    }

    /// `by_size` in one pass: `some` of the numbers, in order, say between
    /// which two each place must be, and all that are between them are kept.
    /// None when they said wrong, or it is too many.
    fn where_some_say<const K: usize>(&self, some: &[u64], of: &(impl Fn(f64) -> f64 + Sync), places: &impl Fn(usize) -> [usize; K]) -> Result<Option<([f64; K], usize)>, Error> {
        let m = some.len();
        if m < SOME / 16 {
            return Ok(None);
        }
        // (Three times as far off as they are on average, picked at random.)
        let within = places(m).map(|at| {
            let far = 8 + 3 * ((at * (m - at)) as f64 / m as f64).sqrt() as usize;
            (if at < far { f64::NEG_INFINITY } else { number(some[at - far]) }, some.get(at + far).map_or(f64::INFINITY, |&order| number(order)))
        });
        // Those that meet are one.
        let (mut between, mut different, mut which) = ([(0.0, 0.0); K], 0, [0; K]);
        for (k, (least, most)) in within.into_iter().enumerate() {
            if different > 0 && least <= between[different - 1].1 {
                between[different - 1].1 = between[different - 1].1.max(most);
            } else {
                between[different] = (least, most);
                different += 1;
            }
            which[k] = different - 1;
        }
        let between = &between[..different];
        let (mut all, kept) = ((0, [(); K].map(|()| Between::default())), AtomicUsize::new(0));
        // Room for as many as it will be, so that it needn't grow. (If there is none, it is seen below.)
        for (&(least, most), b) in between.iter().zip(&mut all.1) {
            let those = some.iter().map(|&order| number(order)).filter(|v| *v > least && *v < most).count();
            let _ = b.rest.try_reserve_exact((self.numbers.count() / m * (those + those / 4)).min(MANY));
        }
        let all = Mutex::new(all);
        self.pass(|part| {
            let (mut n, mut mine) = (0, [(); K].map(|()| Between::default()));
            let (mut now, mut inside, mut room) = ([0.0; 256], [0.0; 256], 0);
            self.numbers.each(part, &mut |more| {
                for more in more.chunks(now.len()) {
                    // (No branches where it goes one way as often as the other.)
                    let mut len = 0;
                    for &v in more {
                        now[len] = of(v);
                        len += v.is_finite() as usize;
                    }
                    let now = &now[..len];
                    n += len;
                    for (&(least, most), b) in between.iter().zip(&mut mine) {
                        b.below += now.iter().map(|v| (*v < least) as usize).sum::<usize>();
                        let mut len = 0;
                        for &v in now {
                            inside[len] = v;
                            len += (v >= least && v <= most) as usize;
                        }
                        let inside = &inside[..len];
                        let ends = |end: f64| inside.iter().filter(|v| **v == end).count();
                        let (at_least, at_most) = (ends(least), if most > least { ends(most) } else { 0 });
                        b.least += at_least;
                        b.most += at_most;
                        let rest = len - at_least - at_most;
                        if rest > room && kept.fetch_add(4096, Ordering::Relaxed) < MANY {
                            room += 4096;
                        }
                        if rest <= room && b.rest.try_reserve(rest).is_ok() {
                            b.rest.extend(inside.iter().filter(|v| **v != least && **v != most).map(|&v| order(v)));
                            room -= rest;
                        } else {
                            kept.store(MANY, Ordering::Relaxed);
                        }
                    }
                }
            });
            let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
            all.0 += n;
            for (a, b) in all.1.iter_mut().zip(&mut mine) {
                a.below += b.below;
                a.least += b.least;
                a.most += b.most;
                if a.rest.try_reserve(b.rest.len()).is_ok() {
                    a.rest.append(&mut b.rest);
                } else {
                    kept.store(MANY, Ordering::Relaxed);
                }
            }
        })?;
        let (n, mut all) = all.into_inner().unwrap_or_else(PoisonError::into_inner);
        if n == 0 || kept.into_inner() >= MANY {
            return Ok(None);
        }
        let mut found = [0.0; K];
        for ((place, k), found) in places(n).into_iter().zip(which).zip(&mut found) {
            let b = &mut all[k];
            let Some(at) = place.checked_sub(b.below) else { return Ok(None) };
            *found = if at < b.least {
                between[k].0
            } else if at - b.least < b.rest.len() {
                number(*b.rest.select_nth_unstable(at - b.least).1)
            } else if at - b.least - b.rest.len() < b.most {
                between[k].1
            } else {
                return Ok(None);
            };
        }
        Ok(Some((found, n)))
    }

    /// `by_size` whatever the numbers are, with no more memory for more of them.
    ///
    /// The first pass finds the first bits of their `order`, and each one
    /// after it the next bits, among the numbers that begin with those.
    fn by_counting<const K: usize>(&self, of: &(dyn Fn(f64) -> f64 + Sync), places: &dyn Fn(usize) -> [usize; K]) -> Result<Option<([f64; K], usize)>, Error> {
        // What is known of each: how it begins, its place among those that begin so.
        let mut found = [(0u64, 0usize); K];
        let (mut n, mut left) = (0, usize::MAX);
        for unknown in (0..64).rev().step_by(DIGIT as usize).map(|top| top + 1) {
            let (mut heads, mut different) = ([0u64; K], 0);
            for (head, _) in found {
                if !heads[..different].contains(&head) {
                    heads[different] = head;
                    different += 1;
                }
            }
            let heads = &heads[..different];
            if left <= FEW {
                let mut few = Vec::new();
                if few.try_reserve_exact(left).is_ok() {
                    let few = Mutex::new(few);
                    self.pass(|part| {
                        self.each(part, |v| {
                            let order = order(of(v));
                            if heads.contains(&(order >> unknown)) {
                                few.lock().unwrap_or_else(PoisonError::into_inner).push(order);
                            }
                        })
                    })?;
                    let mut few = few.into_inner().unwrap_or_else(PoisonError::into_inner);
                    few.sort_unstable();
                    let at = |(head, place)| number(few[few.partition_point(|order| order >> unknown < head) + place]);
                    return Ok(Some((found.map(at), n)));
                }
            }
            let digit = DIGIT.min(unknown);
            let rest = unknown - digit;
            let none = || Counts { with: [[0; 1 << DIGIT]; K], ends: [(u64::MAX, 0); K] };
            let all = Mutex::new(none());
            self.pass(|part| {
                let mut mine = none();
                self.each(part, |v| {
                    let order = order(of(v));
                    let begins = order >> rest;
                    for (k, &head) in heads.iter().enumerate() {
                        if begins >> digit == head {
                            mine.with[k][begins as usize & ((1 << digit) - 1)] += 1;
                            mine.ends[k] = (mine.ends[k].0.min(order), mine.ends[k].1.max(order));
                        }
                    }
                });
                let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
                for k in 0..different {
                    all.with[k].iter_mut().zip(&mine.with[k]).for_each(|(a, b)| *a += b);
                    all.ends[k] = (all.ends[k].0.min(mine.ends[k].0), all.ends[k].1.max(mine.ends[k].1));
                }
            })?;
            let all = all.into_inner().unwrap_or_else(PoisonError::into_inner);
            if n == 0 {
                n = all.with[0].iter().map(|&n| n as usize).sum();
                if n == 0 {
                    return Ok(None);
                }
                found = places(n).map(|place| (0, place));
            }
            if all.ends[..different].iter().all(|(least, most)| least == most) {
                // (The same number over and over: a black background.)
                let at = |(head, _)| number(all.ends[heads.iter().position(|&h| h == head).unwrap_or(0)].0);
                return Ok(Some((found.map(at), n)));
            }
            left = 0;
            let mut before = None;
            for (head, place) in &mut found {
                let k = heads.iter().position(|h| h == head).unwrap_or(0);
                let mut next = 0;
                while *place >= all.with[k][next] as usize {
                    *place -= all.with[k][next] as usize;
                    next += 1;
                }
                *head = *head << digit | next as u64;
                if before.replace(*head) != Some(*head) {
                    left += all.with[k][next] as usize; // (Rather too many: `found` needn't be in order.)
                }
            }
        }
        Ok(Some((found.map(|(order, _)| number(order)), n)))
    }

    /// numpy's `np.median` of `of`: the middle one, or the mean of the middle two.
    fn median(&self, of: impl Fn(f64) -> f64 + Sync) -> Result<f64, Error> {
        Ok(self.by_size(of, middle)?.map_or(f64::NAN, |(at, _)| mean(at)))
    }

    /// `_black_white`: black, white, and the two numbers in the middle.
    fn black_white(&self) -> Result<Option<(f64, f64, [f64; 2])>, Error> {
        let places = |n| {
            let ([a, b], [y, z], [m, k]) = (percent(n, 0.1).0, percent(n, 99.995).0, middle(n));
            [0, a, b, m, k, y, z]
        };
        let Some(([mut low, a, b, m, k, y, z], n)) = self.by_size(|v| v, places)? else { return Ok(None) };
        let dark = lerp(a, b, percent(n, 0.1).1);
        let middle = lerp(m, k, percent(n, 50.0).1);
        let bright = lerp(y, z, percent(n, 99.995).1);
        if dark - low > 0.01 * (bright - dark) {
            let spread = 1.4826 * self.median(|v| (v - middle).abs())?;
            if middle - low > 100.0 * spread {
                low = dark;
            }
        }
        Ok(Some((low, bright, [m, k])))
    }

    /// `_tone`: (c0, m) of the midtones curve, with the two numbers in the middle.
    fn tone(&self, middle: [f64; 2], lo: f64, hi: f64) -> Result<(f64, f64), Error> {
        let span = hi - lo;
        // (It never turns two numbers round, so the middle stays where it is.)
        let on = |v: f64| ((v - lo) / span).clamp(0.0, 1.0);
        let med = mean(middle.map(on));
        if med >= 0.1 {
            return Ok((0.0, 0.5));
        }
        let madn = 1.4826 * self.median(|v| (on(v) - med).abs())?;
        let c0 = (med - 2.8 * madn).max(0.0).min(0.999);
        Ok((c0, mtf(0.25, (med - c0).max(1e-6))))
    }
}

/// Where numpy's `np.percentile(v, q)` (method "linear") looks among `n`
/// numbers: at two places, and so far from the one to the other.
fn percent(n: usize, q: f64) -> ([usize; 2], f64) {
    let at = (n - 1) as f64 * (q / 100.0);
    let first = (at.floor() as usize).min(n - 1);
    ([first, (first + 1).min(n - 1)], if first == n - 1 { 0.0 } else { at - at.floor() })
}

/// Where its median looks (and `percent(n, 50.0)`, but for a second place that doesn't count).
fn middle(n: usize) -> [usize; 2] {
    [(n - 1) / 2, n / 2]
}

fn mean([a, b]: [f64; 2]) -> f64 {
    if a == b { a } else { (a + b) / 2.0 }
}

/// numpy's `_lerp`: a + (b - a) * t, or b - (b - a) * (1 - t) where t >= 0.5.
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    if t >= 0.5 { b - (b - a) * (1.0 - t) } else { a + (b - a) * t }
}

/// `_mtf(m, x)`: 0 -> 0, m -> 0.5, 1 -> 1.
fn mtf(m: f64, x: f64) -> f64 {
    (m - 1.0) * x / ((2.0 * m - 1.0) * x - m)
}

fn mtf32(m: f32, x: f32) -> f32 {
    (m - 1.0) * x / ((2.0 * m - 1.0) * x - m)
}

/// `sample` on this thread, and nobody stops it.
fn alone<T>(sample: &[f64], of: impl FnOnce(Passes) -> Result<T, Error>) -> T {
    by(1, sample, of)
}

/// `sample` by `workers`, and nobody stops them.
fn by<T>(workers: usize, sample: &[f64], of: impl FnOnce(Passes) -> Result<T, Error>) -> T {
    Passes::new(&sample, workers, &AtomicI32::new(0)).and_then(of).expect("numbers in memory")
}

/// `_black_white(sample)`: (black, white) of the finite values, 0 and 1 of none.
pub fn black_white(sample: &[f64], workers: usize) -> (f64, f64) {
    by(workers, sample, |p| p.black_white()).map_or((0.0, 1.0), |(lo, hi, _)| (lo, hi))
}

/// `_tone(sample, lo, hi)`: (c0, m) of the midtones curve.
pub fn tone(sample: &[f64], lo: f64, hi: f64, workers: usize) -> (f64, f64) {
    by(workers, sample, |p| match p.by_size(|v| v, middle)? {
        Some((middle, _)) => p.tone(middle, lo, hi),
        None => Ok((0.0, 0.5)),
    })
}

/// `_curve(lo, hi, c0, m, wide)`'s function, for one value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stretch {
    pub lo: f64,
    pub hi: f64,
    pub c0: f64,
    pub m: f64,
    /// The working type is float32 (`itemsize <= 2` or float32), else float64.
    pub f32: bool,
}

impl Stretch {
    /// The display byte for raw value `v` (given as float64, exactly as the
    /// type's value converts; float32 holds every value of the narrow types).
    #[inline]
    pub fn byte(&self, v: f64) -> u8 {
        // x = ((values.astype(wide) - lo) / (hi - lo)).astype(float32)
        let x: f32 = if self.f32 {
            (v as f32 - self.lo as f32) / ((self.hi - self.lo) as f32)
        } else {
            ((v - self.lo) / (self.hi - self.lo)) as f32
        };
        // np.nan_to_num, then (x - c0) / (1 - c0), clipped to 0..1
        let x = if x.is_nan() {
            0.0
        } else if x == f32::INFINITY {
            f32::MAX
        } else if x == f32::NEG_INFINITY {
            f32::MIN
        } else {
            x
        };
        let mut x = ((x - self.c0 as f32) / ((1.0 - self.c0) as f32)).clamp(0.0, 1.0);
        if self.m != 0.5 {
            x = mtf32(self.m as f32, x);
        }
        (x * 255.0 + 0.5) as u8
    }
}

/// The numbers that mean white in whole-number pictures (formats.py:1865).
pub(super) const WHITES: [f64; 4] = [255.0, 65535.0, 4294967295.0, 18446744073709551615.0];

/// `formats.tiff_stretch(sample, dtype)`. `sample`: the values numpy would
/// sample, any order (non-finite ones are left out here).
pub fn tiff_stretch(sample: Vec<f64>, dt: Dtype) -> Stretch {
    alone(&sample, |p| stretch(p, dt))
}

/// The same of numbers that lie elsewhere, by `workers`; or the error that it was stopped.
pub(super) fn stretch_of(numbers: &dyn Measured, dt: Dtype, workers: usize, cancel: &AtomicI32) -> Result<Stretch, Error> {
    stretch(Passes::new(numbers, workers, cancel)?, dt)
}

/// Floats whose profile is sRGB's say themselves what they are: 0 is black and
/// 1.0 white, so they are shown as that and not scaled to the brightest of them
/// (P6-E5: a picture of light that was saved as a TIFF looks as before). Not
/// where that can't be so: next to nothing of it seen, or white 16 times over.
/// With opacity (`alpha`) the first says nothing: what is cut out is black there.
pub(super) fn as_told(s: Stretch, dt: Dtype, alpha: bool, icc: Option<&[u8]>) -> Stretch {
    let plain = Stretch { lo: 0.0, hi: 1.0, c0: 0.0, m: 0.5, ..s };
    let may = dt.num == Num::F && s != plain && s.hi <= 16.0 && (alpha || s.m >= 0.006);
    if may && icc.is_some_and(|icc| profile_is_srgb(icc).unwrap_or(false)) { plain } else { s }
}

fn stretch(passes: Passes, dt: Dtype) -> Result<Stretch, Error> {
    let (mut lo, mut hi, mut c0, mut m) = (0.0, 1.0, 0.0, 0.5);
    if let Some((dark, bright, middle)) = passes.black_white()? {
        let (imin, imax) = dt.int_range();
        if dt.num == Num::I && dark < imin / 16.0 {
            (lo, hi) = (imin, imax);
        } else if dt.num == Num::F && bright <= 1.0 {
            (lo, hi) = (dark.min(0.0), 1.0);
        } else {
            lo = if dark < 0.0 { dark } else { 0.0 };
            let mut whites: Vec<f64> = WHITES.to_vec();
            if dt.num == Num::I {
                whites.push(imax);
            }
            whites.sort_by(f64::total_cmp);
            hi = whites.iter().copied().find(|&w| w / 2.0 < bright && bright <= w).unwrap_or(bright);
        }
        if hi <= lo {
            hi = lo + 1.0;
        }
        (c0, m) = passes.tone(middle, lo, hi)?;
    }
    Ok(Stretch { lo, hi, c0, m, f32: dt.size <= 2 || (dt.num == Num::F && dt.size == 4) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn percentiles_like_numpy() {
        // np.percentile([1, 2, 3, 4], (0.1, 50, 99.995)) = [1.003, 2.5, 3.99985]
        let percentile = |v: &[f64], q: f64| alone(v, |p| p.by_size(|v| v, |n| percent(n, q).0)).map(|([a, b], n)| lerp(a, b, percent(n, q).1)).unwrap();
        let v = [4.0, 1.0, 3.0, 2.0];
        assert_eq!(percentile(&v, 0.1), 1.003);
        assert_eq!(percentile(&v, 50.0), 2.5);
        assert_eq!(percentile(&v, 99.995), 3.99985);
        assert_eq!(percentile(&[7.0], 50.0), 7.0);
        let median = |v: &[f64]| alone(v, |p| p.median(|v| v));
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[3.0, 1.0, 2.0, 10.0]), 2.5);
    }

    #[test]
    fn orders() {
        let line = [f64::MIN, -2.0, -1.5, -1e-310, 0.0, 5e-324, 0.1, 1.0, 1.0 + f64::EPSILON, f64::MAX];
        assert!(line.windows(2).all(|v| order(v[0]) < order(v[1])));
        assert!(line.iter().all(|&v| number(order(v)) == v));
        assert_eq!(order(-0.0), order(0.0));
    }

    /// formats.py's three functions by sorting, as numpy defines them.
    fn by_sorting(sample: &[f64], lo_hi: impl Fn(f64, f64) -> (f64, f64)) -> [f64; 4] {
        let sorted = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v
        };
        let median = |v: Vec<f64>| {
            let v = sorted(v);
            let n = v.len();
            if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 }
        };
        let v = sorted(sample.iter().copied().filter(|v| v.is_finite()).collect());
        let percentile = |q: f64| {
            let at = (v.len() - 1) as f64 * (q / 100.0);
            let (i, t) = (at.floor() as usize, at - at.floor());
            let (a, b) = (v[i], v[(i + 1).min(v.len() - 1)]);
            if t >= 0.5 { b - (b - a) * (1.0 - t) } else { a + (b - a) * t }
        };
        let (mut low, dark, middle, bright) = (v[0], percentile(0.1), percentile(50.0), percentile(99.995));
        if dark - low > 0.01 * (bright - dark) && middle - low > 100.0 * 1.4826 * median(v.iter().map(|s| (s - middle).abs()).collect()) {
            low = dark;
        }
        let (lo, hi) = lo_hi(low, bright);
        let x: Vec<f64> = v.iter().map(|v| ((v - lo) / (hi - lo)).clamp(0.0, 1.0)).collect();
        let med = median(x.clone());
        if med >= 0.1 {
            return [low, bright, 0.0, 0.5];
        }
        let c0 = (med - 2.8 * 1.4826 * median(x.iter().map(|x| (x - med).abs()).collect())).max(0.0).min(0.999);
        [low, bright, c0, mtf(0.25, (med - c0).max(1e-6))]
    }

    #[test]
    fn counted_as_sorted() {
        let mut r = 0x9E37_79B9_7F4A_7C15u64;
        let mut any = move || {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            r
        };
        // Measured of every kind, and how many of them are the same.
        let kinds: [fn(u64) -> f64; 9] = [
            |r| (r >> 40) as f32 as f64 / 16777216.0,
            |r| (r >> 11) as f64 / 9007199254740992.0,
            |r| if r % 5 < 3 { 0.0 } else { (r >> 40) as f32 as f64 / 16777216.0 },
            |r| (r % 256) as f64 / 255.0,
            |r| (r >> 32) as u32 as f64,
            |r| (r as i64 >> 33) as f64,
            |r| r as f64,
            |r| if r % 1000 == 0 { -5.0 } else { 0.01 + (r >> 50) as f64 * 1e-9 },
            |r| if r % 7 == 0 { f64::NAN } else { ((r >> 44) as f32 / 1e6).exp2() as f64 - 0.5 },
        ];
        let range = |lo: f64, hi: f64| (lo, if hi <= lo { lo + 1.0 } else { hi });
        for (k, of) in kinds.iter().enumerate() {
            for n in [1, 2, 3, 4, 40, 1001, 30_000, 400_000] {
                let sample: Vec<f64> = (0..n).map(|_| of(any())).filter(|v| n > 4 || v.is_finite()).collect();
                if sample.is_empty() {
                    continue;
                }
                let want = by_sorting(&sample, range);
                let (a, b) = range(want[0], want[1]);
                for workers in [1, 5] {
                    let ((lo, hi), (c0, m)) = (black_white(&sample, workers), tone(&sample, a, b, workers));
                    assert_eq!([lo, hi, c0, m], want, "kind {k}, {n} numbers on {workers}");
                }
                // The same without some to go by, or with some that say wrong.
                let none = [Vec::new(), vec![0.25; SOME], (0..SOME).map(|i| i as f64).collect()];
                for some in none {
                    let stop = AtomicI32::new(0);
                    let passes = Passes { numbers: &&sample[..], workers: 3, cancel: &stop, some, all: false };
                    let (lo, hi, middle) = passes.black_white().unwrap().unwrap();
                    let (c0, m) = passes.tone(middle, a, b).unwrap();
                    assert_eq!([lo, hi, c0, m], want, "kind {k}, {n} numbers, counted");
                }
                let dt = Dtype { num: Num::F, size: 8 };
                assert_eq!(stretch_of(&Slow(&sample, AtomicUsize::new(0), None), dt, 4, &AtomicI32::new(0)).unwrap(), tiff_stretch(sample, dt), "kind {k}, {n} numbers on 4");
            }
        }
    }

    /// Measured that count how often they are asked for, and stop it then.
    struct Slow<'a>(&'a [f64], AtomicUsize, Option<(usize, &'a AtomicI32)>);

    impl Measured for Slow<'_> {
        fn count(&self) -> usize {
            self.0.len()
        }
        fn parts(&self) -> usize {
            self.0.parts()
        }
        fn each(&self, part: usize, take: &mut dyn FnMut(&[f64])) {
            let asked = self.1.fetch_add(1, Ordering::SeqCst);
            if let Some((_, stop)) = self.2.filter(|(at, _)| *at == asked) {
                stop.store(1, Ordering::SeqCst);
            }
            self.0.each(part, take);
        }
    }

    #[test]
    fn a_stop_ends_it_at_the_next_part() {
        // Dark, with one number far below: every pass there is.
        let mut sample: Vec<f64> = (0..20 * PART).map(|i| 0.02 + (i % 9973) as f64 * 1e-6).collect();
        sample[..1000].fill(-1.0);
        let dt = Dtype { num: Num::F, size: 4 };
        let all = Slow(&sample, AtomicUsize::new(0), None);
        let s = stretch_of(&all, dt, 1, &AtomicI32::new(0)).unwrap();
        assert!(s.m != 0.5);
        let passes = all.1.into_inner();
        assert_eq!(passes, 4 * 20, "one to see, and one for each question");
        for at in (0..passes).step_by(3) {
            let stop = AtomicI32::new(0);
            let some = Slow(&sample, AtomicUsize::new(0), Some((at, &stop)));
            assert_eq!(stretch_of(&some, dt, 1, &stop).unwrap_err().kind, ErrorKind::Cancelled);
            assert_eq!(some.1.into_inner(), at + 1);
        }
    }

    #[test]
    fn display_ready_pictures_are_left_alone() {
        // 0..1 floats with a bright median: lo 0, hi 1, no curve.
        let s = tiff_stretch((0..1000).map(|i| i as f64 / 999.0).collect(), Dtype { num: Num::F, size: 4 });
        assert_eq!((s.lo, s.hi, s.c0, s.m), (0.0, 1.0, 0.0, 0.5));
        assert_eq!(s.byte(1.0), 255);
        assert_eq!(s.byte(0.5), 128);
        assert_eq!(s.byte(f64::NAN), 0);
        assert_eq!(s.byte(f64::INFINITY), 255);
        // uint32 numbers reaching near 2**32 - 1: white is 2**32 - 1.
        let s = tiff_stretch((0..1000).map(|i| i as f64 * 4294967.0).collect(), Dtype { num: Num::U, size: 4 });
        assert_eq!((s.lo, s.hi, s.f32), (0.0, 4294967295.0, false));
        // Signed numbers far below zero: the type's whole range.
        let s = tiff_stretch((0..1000).map(|i| i as f64 * 65.0 - 32768.0).collect(), Dtype { num: Num::I, size: 2 });
        assert_eq!((s.lo, s.hi), (-32768.0, 32767.0));
        // Nothing finite: 0..1.
        let s = tiff_stretch(vec![f64::NAN], Dtype { num: Num::F, size: 8 });
        assert_eq!((s.lo, s.hi, s.c0, s.m), (0.0, 1.0, 0.0, 0.5));
    }
}
