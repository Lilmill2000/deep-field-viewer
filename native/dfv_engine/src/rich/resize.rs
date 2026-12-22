//! The rich road's resampling: `resize` (Lanczos3) and `turn` (bicubic), the
//! two calls the plain road makes of dfv_core, for RGB and RGBA of 8 bit, 16
//! bit and float; `resized` and `turned` run the plain road's own plan
//! (`export::geometry`) with them.
//!
//! All work is in 32-bit float from 0.0 to 1.0 (a float picture's light may be
//! brighter), with the colours multiplied by the opacity: a see-through pixel
//! gives its neighbours nothing of its colour, so edges get no dark or bright
//! rims. In linear light the colours are brought there first and multiplied
//! then. Nothing is rounded or clipped before the very end; whole-number
//! samples are clipped there, a float picture's colours never, opacity always.
//!
//! What isn't a number, or is no light at all (over 1e15), can't spread: see
//! `Sample for f32`.
//!
//! **Memory** beside the source and the result: per thread one source row of a
//! tile, one row of its result, and the rows of sums that are open at a time (7
//! for any shrink; 6 x the growth for an enlargement, at most the tile's 256).
//! For a shrink of up to 60x that is 0.2 MB, whatever the picture's size; past
//! that a tile is as wide as 16 results need, 128 bytes a source column, and
//! twice that past 300x. `turn` holds the patch a tile is made from, 1 MB at
//! most and 0.35 MB in practice. A box that is made smaller and then turned (or
//! a side that shrinks while the other grows) is no picture in between, as it
//! is on the plain road: each tile's patch is made smaller by itself. For all
//! threads together the two tables of weights, at most 50 bytes a column and
//! row of the source or the result, whichever has more. Measured for 24
//! megapixels of RGBA in 16 bits: 0.6 MB to half the size on 2 threads and 2.4
//! MB on 16; turned by a few degrees too 1.1 and 6 MB, by 45, where a tile's
//! patch is largest, 1.6 and 10 MB. The most is `resize` asked to make one side
//! alone much bigger: 5.4 and 38 MB for a height times 20 (`resized` has `turn`
//! do that, in 0.1 and 0.5). All of it is asked for: memory that is refused is
//! the Memory error.
//!
//! Every CPU gives the same bits: the loops are plain code that the compiler
//! turns into SSE2 or NEON, and once more into AVX2 (never a fused multiply
//! and add, which rounds differently).

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

use super::picture::{no_memory, Zero};
use super::{Picture, Samples};
use crate::error::Error;
use crate::export::geometry::{self, AffineCall, CropBox, ResizeCall};
use crate::work;

// -- Samples ---------------------------------------------------------------------

/// A sample as light from 0.0 (black) to 1.0 (white), and back.
trait Sample: Zero + Send + Sync {
    /// Whole numbers can't say more than white or less than black.
    const CLIPS: bool = true;
    fn light(self) -> f32;
    fn of(light: f32) -> Self;
}

/// `v` held to 0.0..=1.0 (0.0 for NaN).
#[inline(always)]
fn clipped(v: f32) -> f32 {
    let v = if v > 0.0 { v } else { 0.0 };
    if v < 1.0 { v } else { 1.0 }
}

/// `v` clipped, times `white`, rounded.
#[inline(always)]
fn level(v: f32, white: f32) -> i32 {
    // SAFETY: 0.5 to 65535.5, whatever `v` is.
    unsafe { (clipped(v) * white + 0.5).to_int_unchecked() }
}

impl Sample for u8 {
    #[inline(always)]
    fn light(self) -> f32 {
        self as f32 * (1.0 / 255.0)
    }
    #[inline(always)]
    fn of(light: f32) -> u8 {
        level(light, 255.0) as u8
    }
}

impl Sample for u16 {
    #[inline(always)]
    fn light(self) -> f32 {
        self as f32 * (1.0 / 65535.0)
    }
    #[inline(always)]
    fn of(light: f32) -> u16 {
        level(light, 65535.0) as u16
    }
}

/// The most light a float sample may hold: its 2.4th power, summed, still fits.
const MOST_LIGHT: f32 = 1e15;

/// What an infinite sample counts as: the most a 16-bit float holds, since
/// those overflow first.
const OVERFLOWED: f32 = 65504.0;

impl Sample for f32 {
    const CLIPS: bool = false;
    /// NaN and minus infinity count as black, plus infinity as very bright.
    #[inline(always)]
    fn light(self) -> f32 {
        if self.abs() <= MOST_LIGHT {
            self
        } else if self > 0.0 {
            OVERFLOWED
        } else {
            0.0
        }
    }
    #[inline(always)]
    fn of(light: f32) -> f32 {
        light
    }
}

/// `x` to the power `y`, for x over 0 (anything else gives some number): right
/// to 7e-7 of the value, 3e-7 for what `to_srgb` asks.
#[inline(always)]
fn power(x: f32, y: f32) -> f32 {
    // x = m * 2^e with m from sqrt(1/2) to sqrt(2); log2 m from the series of
    // artanh, then 2^p from that of exp.
    let bits = x.to_bits() as i32;
    let e = bits.wrapping_sub(0x3F35_04F3) >> 23;
    let m = f32::from_bits(bits.wrapping_sub(e << 23) as u32);
    let t = (m - 1.0) / (m + 1.0);
    let u = t * t;
    let log = t * (2.885_39 + u * (0.961_796_7 + u * (0.577_078 + u * (0.412_198_6 + u * 0.320_598_9))));
    let p = (e as f32 + log) * y;
    let up = p + 12_582_912.0; // 1.5 * 2^23: the sum holds the nearest whole number
    let n = up - 12_582_912.0;
    let f = p - n;
    let part = 1.0
        + f * (0.693_147_2
            + f * (0.240_226_5 + f * (0.055_504_11 + f * (0.009_618_129 + f * (0.001_333_355_8 + f * (0.000_154_035_3 + f * 0.000_015_252_734))))));
    // 2^n, put together from its bits.
    part * f32::from_bits((up.to_bits() as i32).wrapping_sub(0x4B40_0000 - 127).wrapping_shl(23) as u32)
}

/// An sRGB level as linear light; past white the curve goes on, below black it
/// is mirrored.
#[inline(always)]
fn to_linear(v: f32) -> f32 {
    let a = v.abs();
    let curve = power((a + 0.055) * (1.0 / 1.055), 2.4);
    (if a <= 0.04045 { a * (1.0 / 12.92) } else { curve }).copysign(v)
}

/// The way back.
#[inline(always)]
fn to_srgb(v: f32) -> f32 {
    let a = v.abs();
    let curve = 1.055 * power(a, 1.0 / 2.4) - 0.055;
    (if a <= 0.0031308 { a * 12.92 } else { curve }).copysign(v)
}

/// Opacity under half a step of 16 bits: nothing is there, and its colour
/// would be a division of one rounding error by another.
const EMPTY: f32 = 0.5 / 65535.0;

/// Opacity from here on is whole: the weights add up to one only as nearly as
/// single precision can say, and what was opaque has to stay it.
const WHOLE: f32 = 1.0 - 1.0 / (1 << 20) as f32;

// -- The inner loops ---------------------------------------------------------------

/// `C` numbers a pixel: 3, or 4 with the opacity last. Samples to the numbers
/// the sums are made of.
#[inline(always)]
fn unpack<T: Sample, const C: usize>(from: &[T], linear: bool, to: &mut [f32]) {
    for (o, s) in to.iter_mut().zip(from) {
        *o = s.light();
    }
    if C == 3 {
        if linear {
            for o in to.iter_mut() {
                *o = to_linear(*o);
            }
        }
        return;
    }
    if linear {
        for p in to.chunks_exact_mut(4) {
            let a = p[3];
            for v in p.iter_mut() {
                *v = to_linear(*v);
            }
            p[3] = a;
        }
    }
    by_opacity(to);
}

/// The colours times the opacity.
#[inline(always)]
fn by_opacity(line: &mut [f32]) {
    for p in line.chunks_exact_mut(4) {
        let a = clipped(p[3]);
        let by = [a, a, a, 1.0];
        p[3] = a;
        for (v, b) in p.iter_mut().zip(by) {
            *v *= b;
        }
    }
}

/// The way back, `line` (used up on the way) to samples.
#[inline(always)]
fn pack<T: Sample, const C: usize>(line: &mut [f32], linear: bool, to: &mut [T]) {
    if C == 4 {
        for p in line.chunks_exact_mut(4) {
            // By the opacity as it came out, which may be over 1 beside an
            // edge: the colours have the same too much. Only then is it held.
            let a = p[3];
            let by = if a > EMPTY { 1.0 / a } else { 0.0 };
            for v in p.iter_mut() {
                *v *= by;
            }
            p[3] = if a > EMPTY { a } else { 0.0 };
            p[3] = if p[3] < WHOLE { p[3] } else { 1.0 };
        }
    }
    if linear {
        if C == 3 {
            for v in line.iter_mut() {
                *v = to_srgb(*v);
            }
        } else {
            for p in line.chunks_exact_mut(4) {
                let a = p[3];
                for v in p.iter_mut() {
                    *v = to_srgb(*v);
                }
                p[3] = a;
            }
        }
    }
    for (o, v) in to.iter_mut().zip(line) {
        *o = T::of(*v);
    }
}

/// `pack` and `unpack` in one, without rounding: a row of numbers from one step
/// to the next, in the light the samples are in, clipped if samples would be.
#[inline(always)]
fn between<const C: usize>(line: &mut [f32], linear: bool, clips: bool, to: &mut [f32]) {
    pack::<f32, C>(line, linear, to);
    if clips {
        for v in to.iter_mut() {
            *v = clipped(*v);
        }
    }
    if C == 4 {
        by_opacity(to);
    }
}

/// sums += weight * row.
#[inline(always)]
fn add(sums: &mut [f32], row: &[f32], weight: f32) {
    for (s, v) in sums.iter_mut().zip(row) {
        *s += weight * *v;
    }
}

/// Along a row of sums, whose first pixel is source column `c0`: the pixels
/// from `x0` on into `out`. Four sums side by side, added at the end.
#[inline(always)]
fn along<const C: usize>(sums: &[f32], c0: u32, windows: &Windows, x0: u32, out: &mut [f32]) {
    for (x, o) in out.chunks_exact_mut(C).enumerate() {
        let (first, weights) = windows.of(x0 + x as u32);
        let from = &sums[(first - c0) as usize * C..][..weights.len() * C];
        let mut acc = [[0f32; 4]; 4];
        let mut fours = from.chunks_exact(4 * C);
        let mut by = weights.chunks_exact(4);
        for (p, w) in (&mut fours).zip(&mut by) {
            for k in 0..4 {
                for c in 0..C {
                    acc[k][c] += w[k] * p[k * C + c];
                }
            }
        }
        for (k, (p, w)) in fours.remainder().chunks_exact(C).zip(by.remainder()).enumerate() {
            for c in 0..C {
                acc[k][c] += w * p[c];
            }
        }
        for c in 0..C {
            o[c] = (acc[0][c] + acc[1][c]) + (acc[2][c] + acc[3][c]);
        }
    }
}

/// A row of a turned tile: `n` results, the first from the place (`x`, `y`) in
/// `patch` (rows of `pw` pixels), each `step` further on.
#[inline(always)]
fn across<const C: usize>(patch: &[f32], pw: usize, at: (f64, f64), step: (f64, f64), out: &mut [f32]) {
    let last = (pw - 3, patch.len() / (pw * C) - 3);
    for (i, o) in out.chunks_exact_mut(C).enumerate() {
        let (x, y) = (at.0 + step.0 * i as f64, at.1 + step.1 * i as f64);
        // (The patch is made so that these hold already but for rounding.)
        let (ix, iy) = ((x as usize).clamp(1, last.0), (y as usize).clamp(1, last.1));
        let (wx, wy) = (cubic((x - ix as f64) as f32), cubic((y - iy as f64) as f32));
        let mut down = [0f32; 16];
        for (j, w) in wy.iter().enumerate() {
            let row = &patch[((iy - 1 + j) * pw + ix - 1) * C..][..4 * C];
            for (d, v) in down[..4 * C].iter_mut().zip(row) {
                *d += w * v;
            }
        }
        for c in 0..C {
            o[c] = wx[0] * down[c] + wx[1] * down[C + c] + wx[2] * down[2 * C + c] + wx[3] * down[3 * C + c];
        }
    }
}

/// The weights of the four samples around a place `x` (0 to 1) past the
/// second: Catmull-Rom, dfv_core's `affine`.
#[inline(always)]
fn cubic(x: f32) -> [f32; 4] {
    [
        ((-0.5 * x + 1.0) * x - 0.5) * x,
        (1.5 * x - 2.5) * x * x + 1.0,
        ((-1.5 * x + 2.0) * x + 0.5) * x,
        (0.5 * x - 0.5) * x * x,
    ]
}

/// Which copy of the loops runs: as they are, or built once more for AVX2.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Simd {
    Plain,
    #[cfg(target_arch = "x86_64")]
    Avx2,
}

macro_rules! loops {
    ($($name:ident [$($g:tt)*] [$($a:ident),*] ($($arg:ident: $t:ty),*);)*) => {
        #[cfg(target_arch = "x86_64")]
        mod avx2 {
            use super::*;
            $(#[target_feature(enable = "avx2")]
            pub unsafe fn $name<$($g)*>($($arg: $t),*) {
                super::$name::<$($a),*>($($arg),*)
            })*
        }
        impl Simd {
            $(#[inline]
            #[allow(clippy::too_many_arguments)]
            fn $name<$($g)*>(self, $($arg: $t),*) {
                match self {
                    Simd::Plain => $name::<$($a),*>($($arg),*),
                    // SAFETY: `best` hands this out only on a CPU that has it.
                    #[cfg(target_arch = "x86_64")]
                    Simd::Avx2 => unsafe { avx2::$name::<$($a),*>($($arg),*) },
                }
            })*
        }
    };
}

loops! {
    unpack [T: Sample, const C: usize] [T, C] (from: &[T], linear: bool, to: &mut [f32]);
    pack [T: Sample, const C: usize] [T, C] (line: &mut [f32], linear: bool, to: &mut [T]);
    between [const C: usize] [C] (line: &mut [f32], linear: bool, clips: bool, to: &mut [f32]);
    add [] [] (sums: &mut [f32], row: &[f32], weight: f32);
    along [const C: usize] [C] (sums: &[f32], c0: u32, windows: &Windows, x0: u32, out: &mut [f32]);
    across [const C: usize] [C] (patch: &[f32], pw: usize, at: (f64, f64), step: (f64, f64), out: &mut [f32]);
}

impl Simd {
    fn best() -> Simd {
        #[cfg(target_arch = "x86_64")]
        if dfv_core::api::cpu_level() >= 3 && std::is_x86_feature_detected!("avx2") {
            return Simd::Avx2;
        }
        Simd::Plain
    }
}

// -- What a call works on ------------------------------------------------------------

/// The part of a picture that is read; its edge is the picture's edge.
#[derive(Clone, Copy)]
struct From<'a, T> {
    samples: &'a [T],
    /// Samples from one row to the next.
    stride: usize,
    w: u32,
    h: u32,
}

impl<'a, T> From<'a, T> {
    /// (`Picture::check` has passed.)
    fn new<const C: usize>(samples: &'a [T], width: u32, [x, y, w, h]: [u32; 4]) -> From<'a, T> {
        let stride = width as usize * C;
        From { samples: &samples[y as usize * stride + x as usize * C..], stride, w, h }
    }

    fn row<const C: usize>(&self, y: u32, x0: u32, x1: u32) -> &'a [T] {
        &self.samples[y as usize * self.stride..][x0 as usize * C..x1 as usize * C]
    }
}

/// The result, written tile by tile from many threads.
struct To<T> {
    at: *mut T,
    len: usize,
    /// Samples a row.
    row: usize,
}
unsafe impl<T: Send> Sync for To<T> {}

impl<T> To<T> {
    fn new(samples: &mut [T], row: usize) -> To<T> {
        To { at: samples.as_mut_ptr(), len: samples.len(), row }
    }

    /// Samples `a..b` of row `y`.
    ///
    /// # Safety
    /// The result is alive and no other thread has these samples.
    #[allow(clippy::mut_from_ref)]
    unsafe fn part(&self, y: u32, a: usize, b: usize) -> &mut [T] {
        let start = y as usize * self.row;
        assert!(a <= b && b <= self.row && start + self.row <= self.len);
        std::slice::from_raw_parts_mut(self.at.add(start + a), b - a)
    }
}

/// A tile of the result: columns x0..x1 of rows y0..y1.
#[derive(Clone, Copy)]
struct Tile {
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
}

/// A thread's buffers.
#[derive(Default)]
struct Held {
    /// A source row, the open sums, a row of the result.
    row: Vec<f32>,
    sums: Vec<f32>,
    line: Vec<f32>,
    /// What a turned tile is made from.
    patch: Vec<f32>,
}

/// Runs `work` for every tile of `tile_w` x `tile_h` of a result of `w` x `h`
/// on up to `workers` threads; each has buffers of its own, kept from tile to
/// tile and given back at the end.
fn tiles(
    (w, h): (u32, u32),
    (tile_w, tile_h): (u32, u32),
    workers: usize,
    cancel: &AtomicI32,
    work: impl Fn(Tile, &mut Held) -> Result<(), Error> + Sync,
) -> Result<(), Error> {
    let across = w.div_ceil(tile_w) as usize;
    let n = across.checked_mul(h.div_ceil(tile_h) as usize).ok_or_else(no_memory)?;
    let spare: Mutex<Vec<Held>> = Mutex::new(Vec::new());
    let of = || spare.lock().unwrap_or_else(|e| e.into_inner());
    work::run_tasks(n, workers, cancel, |i| {
        let (x0, y0) = ((i % across) as u32 * tile_w, (i / across) as u32 * tile_h);
        let t = Tile { x0, x1: x0.saturating_add(tile_w).min(w), y0, y1: y0.saturating_add(tile_h).min(h) };
        let taken = of().pop();
        let mut held = taken.unwrap_or_default();
        work(t, &mut held)?;
        of().push(held);
        Ok(())
    })
}

/// `n` numbers of `v`, whatever is in them; memory that isn't there is an error.
fn grow(v: &mut Vec<f32>, n: usize) -> Result<&mut [f32], Error> {
    if v.len() < n {
        *v = Vec::new(); // (given back first: not both at a time)
        v.try_reserve_exact(n).map_err(|_| no_memory())?;
        v.resize(n, 0.0);
    }
    Ok(&mut v[..n])
}

fn stopped(cancel: &AtomicI32) -> Result<(), Error> {
    if cancel.load(Ordering::Relaxed) != 0 {
        return Err(Error::cancelled());
    }
    Ok(())
}

// -- Lanczos3 ------------------------------------------------------------------------

/// Pixels on either side that a result is made of, at scale 1.
const SUPPORT: f64 = 3.0;

/// From this many source rows a result on (a window of 1,800), what `SOME`
/// rows come to is added up by itself first: one after the other, 20,000 small
/// numbers lose enough against the big sum to be a level off.
const MANY: f64 = 300.0;
const SOME: usize = 256;

/// Each result's window on the source samples of one axis, as dfv_core's.
struct Windows {
    /// (first source sample, samples, where its weights start)
    spans: Vec<(u32, u32, usize)>,
    weights: Vec<f32>,
}

impl Windows {
    /// `n` results made from the stretch `from .. from + n * scale` of `n_in`
    /// samples: result i covers i .. i + 1, the curve widens with the shrink,
    /// samples outside the picture are left out, and the weights add up to one.
    fn new(n_in: u32, from: f64, scale: f64, n: u32) -> Result<Windows, Error> {
        use std::f64::consts::PI;
        let wide = scale.max(1.0);
        let reach = SUPPORT * wide;
        let most = ((2.0 * reach).ceil() as usize + 2).min(n_in as usize);
        let mut w = Windows { spans: Vec::new(), weights: Vec::new() };
        w.spans.try_reserve_exact(n as usize).map_err(|_| no_memory())?;
        w.weights.try_reserve_exact(most.checked_mul(n as usize).ok_or_else(no_memory)?).map_err(|_| no_memory())?;
        // sin(pi x) and sin(pi x / 3) of the window's evenly spaced places,
        // each from the one before: a sine is slow and there are two a weight.
        let (step1, step3) = ((PI / wide).sin_cos(), (PI / wide / 3.0).sin_cos());
        let next = |(s, c): (f64, f64), (ds, dc): (f64, f64)| (s * dc + c * ds, c * dc - s * ds);
        let mut window: Vec<f64> = Vec::new();
        window.try_reserve_exact(most).map_err(|_| no_memory())?;
        for i in 0..n {
            let centre = from + (i as f64 + 0.5) * scale;
            let lo = ((centre - reach).floor().max(0.0) as u32).min(n_in - 1);
            let hi = ((centre + reach).ceil().min(n_in as f64) as u32).max(lo + 1);
            let place = |j: u32| (j as f64 + 0.5 - centre) / wide;
            let (mut one, mut third) = ((PI * place(lo)).sin_cos(), (PI * place(lo) / 3.0).sin_cos());
            window.clear();
            for x in (lo..hi).map(place) {
                window.push(if x.abs() >= SUPPORT {
                    0.0
                } else if x.abs() < 1e-6 {
                    1.0
                } else {
                    3.0 * one.0 * third.0 / (PI * PI * x * x)
                });
                (one, third) = (next(one, step1), next(third, step3));
            }
            let sum: f64 = window.iter().sum();
            let to_one = if sum != 0.0 && sum.is_finite() { 1.0 / sum } else { 1.0 };
            w.spans.push((lo, hi - lo, w.weights.len()));
            w.weights.extend(window.iter().map(|v| (v * to_one) as f32));
        }
        Ok(w)
    }

    fn of(&self, i: u32) -> (u32, &[f32]) {
        let (first, n, at) = self.spans[i as usize];
        (first, &self.weights[at..at + n as usize])
    }

    /// The source samples that results a..b are made from. (Windows start and
    /// end no earlier than the one before.)
    fn reach(&self, a: u32, b: u32) -> (u32, u32) {
        let (first, last) = (self.spans[a as usize], self.spans[b as usize - 1]);
        (first.0, last.0 + last.1)
    }

    /// The most windows of a..b that any one source sample lies in.
    fn most_open(&self, a: u32, b: u32) -> usize {
        let mut started = a;
        let mut most = 1;
        for i in a..b {
            let (_, end) = self.reach(i, i + 1);
            while started < b && self.spans[started as usize].0 < end {
                started += 1;
            }
            most = most.max(started - i);
        }
        most as usize
    }
}

/// The part `[x, y, w, h]` of `area`, in its pixels and parts of pixels (as
/// `geometry::ResizeCall::crop`), as `out_w` x `out_h` pixels of the same kind
/// of samples. `area` (x, y, w, h: `ResizeCall::region`) is the part of `from`
/// that is read: its edge is taken for the picture's. `linear`: in linear
/// light, as the plain road's resizer; the samples are taken for sRGB levels,
/// so say no for a float picture that is light already. `threads`: the most to
/// use. `cancel` other than 0: stop, with the Cancelled error.
#[allow(clippy::too_many_arguments)]
pub fn resize(
    from: &Picture,
    area: [u32; 4],
    part: [f64; 4],
    out_w: u32,
    out_h: u32,
    linear: bool,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<Picture, Error> {
    resize_on(Simd::best(), from, area, part, out_w, out_h, linear, threads, cancel)
}

#[allow(clippy::too_many_arguments)]
fn resize_on(
    simd: Simd,
    from: &Picture,
    area: [u32; 4],
    part: [f64; 4],
    out_w: u32,
    out_h: u32,
    linear: bool,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<Picture, Error> {
    from.check("resize", area)?;
    // (Before the weights: asked for a size there is no memory for, it says so at once.)
    let mut out = Picture::blank(out_w, out_h, from.alpha, from.bits())?;
    let how = Smaller::new(simd, area, part, out_w, out_h, linear, cancel)?;
    match (&from.samples, &mut out.samples) {
        (Samples::U8(a), Samples::U8(b)) => how.run(a, from, area, threads, b)?,
        (Samples::U16(a), Samples::U16(b)) => how.run(a, from, area, threads, b)?,
        (Samples::F32(a), Samples::F32(b)) => how.run(a, from, area, threads, b)?,
        _ => unreachable!("made of the same kind"),
    }
    Ok(out)
}

/// A resize, ready to be done tile by tile. (Bigger, too, when `resize` is asked.)
struct Smaller<'a> {
    simd: Simd,
    along: Windows,
    down: Windows,
    linear: bool,
    /// Source pixels a result pixel.
    sx: f64,
    sy: f64,
    cancel: &'a AtomicI32,
}

impl<'a> Smaller<'a> {
    fn new(
        simd: Simd,
        area: [u32; 4],
        [x, y, w, h]: [f64; 4],
        out_w: u32,
        out_h: u32,
        linear: bool,
        cancel: &'a AtomicI32,
    ) -> Result<Smaller<'a>, Error> {
        let (aw, ah) = (area[2] as f64, area[3] as f64);
        // (Written so that a NaN anywhere fails; the 1e-6 is dfv_core's.)
        let inside = x >= 0.0 && y >= 0.0 && x < aw && y < ah && w > 0.0 && h > 0.0 && x + w <= aw + 1e-6 && y + h <= ah + 1e-6;
        if !inside || out_w == 0 || out_h == 0 {
            return Err(Error::value(format!("resize: the box {x}, {y}, {w} x {h} of {aw} x {ah} to {out_w} x {out_h}")));
        }
        stopped(cancel)?;
        let (sx, sy) = (w.min(aw - x) / out_w as f64, h.min(ah - y) / out_h as f64);
        let along = Windows::new(area[2], x, sx, out_w)?;
        let down = Windows::new(area[3], y, sy, out_h)?;
        Ok(Smaller { simd, along, down, linear, sx, sy, cancel })
    }

    fn size(&self) -> (u32, u32) {
        (self.along.spans.len() as u32, self.down.spans.len() as u32)
    }

    fn run<T: Sample>(&self, samples: &[T], from: &Picture, area: [u32; 4], threads: usize, out: &mut [T]) -> Result<(), Error> {
        if from.alpha {
            self.tiles::<T, 4>(From::new::<4>(samples, from.width, area), threads, out)
        } else {
            self.tiles::<T, 3>(From::new::<3>(samples, from.width, area), threads, out)
        }
    }

    fn tiles<T: Sample, const C: usize>(&self, from: From<T>, threads: usize, out: &mut [T]) -> Result<(), Error> {
        let size = self.size();
        // Tiles by the source they read: about 1024 x 256 pixels, so that a
        // row stays in the first cache and the open sums in the second.
        let tile = (((1024.0 / self.sx) as u32).clamp(16, 1024), ((256.0 / self.sy) as u32).clamp(8, 256));
        let ((c0, c1), (r0, r1)) = (self.along.reach(0, size.0), self.down.reach(0, size.1));
        let read = (c1 - c0) as usize * (r1 - r0) as usize;
        let workers = work::workers_for_in(read.max(out.len() / C), 128 << 10, threads);
        let to = To::new(out, size.0 as usize * C);
        tiles(size, tile, workers, self.cancel, |t, held| {
            let Held { row, sums, line, .. } = held;
            self.tile::<T, C>(&from, t, row, sums, line, |y, line| {
                // SAFETY: the result outlives the call, and only this task has this tile.
                let d = unsafe { to.part(y, t.x0 as usize * C, t.x1 as usize * C) };
                self.simd.pack::<T, C>(line, self.linear, d);
            })
        })
    }

    /// Hands every row of a tile to `done`, in order, as the numbers that `pack`
    /// makes samples of. Down the columns first, source row by source row: each
    /// is added, times its weight, to the sums of every result row it lies in
    /// the window of. A row of sums is open from the first of its window to the
    /// last; then the result is made along it, and the next takes its place.
    fn tile<T: Sample, const C: usize>(
        &self,
        from: &From<T>,
        t: Tile,
        row: &mut Vec<f32>,
        sums: &mut Vec<f32>,
        line: &mut Vec<f32>,
        mut done: impl FnMut(u32, &mut [f32]),
    ) -> Result<(), Error> {
        let (c0, c1) = self.along.reach(t.x0, t.x1);
        let (r0, r1) = self.down.reach(t.y0, t.y1);
        let wide = (c1 - c0) as usize * C;
        let places = self.down.most_open(t.y0, t.y1);
        let row = grow(row, wide)?;
        let all = wide.checked_mul(places).ok_or_else(no_memory)?;
        let many = self.sy > MANY;
        let (sums, some) = grow(sums, if many { all.checked_mul(2).ok_or_else(no_memory)? } else { all })?.split_at_mut(all);
        some.fill(0.0);
        let line = grow(line, (t.x1 - t.x0) as usize * C)?;
        let place = |y: u32| (y - t.y0) as usize % places * wide;
        let (mut open, mut next) = (t.y0, t.y0);
        for r in r0..r1 {
            stopped(self.cancel)?;
            self.simd.unpack::<T, C>(from.row::<C>(r, c0, c1), self.linear, row);
            while next < t.y1 && self.down.of(next).0 <= r {
                sums[place(next)..][..wide].fill(0.0);
                next += 1;
            }
            for y in open..next {
                let (first, weights) = self.down.of(y);
                let (n, sum) = ((r - first) as usize, &mut sums[place(y)..][..wide]);
                if !many {
                    self.simd.add(sum, row, weights[n]);
                    continue;
                }
                let some = &mut some[place(y)..][..wide];
                self.simd.add(some, row, weights[n]);
                if n % SOME == SOME - 1 || n + 1 == weights.len() {
                    self.simd.add(sum, some, 1.0);
                    some.fill(0.0);
                }
            }
            while open < next && self.down.reach(open, open + 1).1 == r + 1 {
                self.simd.along::<C>(&sums[place(open)..][..wide], c0, &self.along, t.x0, line);
                done(open, line);
                open += 1;
            }
        }
        Ok(())
    }
}

// -- Bicubic -------------------------------------------------------------------------

/// `call` (whose matrix takes a result pixel's index to one in the area; pixel
/// k is centred on k) done on `area` of `from`, whose edge pixels go on
/// outside it: dfv_core's `affine`, in the light the samples are in.
pub fn turn(from: &Picture, area: [u32; 4], call: &AffineCall, threads: usize, cancel: &AtomicI32) -> Result<Picture, Error> {
    turn_on(Simd::best(), from, area, None, call, threads, cancel)
}

/// `turn`, of what `small` makes of the area when there is one.
fn turn_on(
    simd: Simd,
    from: &Picture,
    area: [u32; 4],
    small: Option<Smaller>,
    call: &AffineCall,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<Picture, Error> {
    from.check("turn", area)?;
    let m = call.matrix;
    // dfv_core's limit, written so that a NaN fails.
    let far = |a: f64, b: f64, c: f64| a.abs() * call.w as f64 + b.abs() * call.h as f64 + c.abs();
    if !(far(m[0], m[1], m[2]) <= 1e9 && far(m[3], m[4], m[5]) <= 1e9) || call.w == 0 || call.h == 0 {
        return Err(Error::value(format!("turn: {m:?} to {} x {}", call.w, call.h)));
    }
    stopped(cancel)?;
    let how = Turn { simd, small, call, cancel };
    let mut out = Picture::blank(call.w, call.h, from.alpha, from.bits())?;
    match (&from.samples, &mut out.samples) {
        (Samples::U8(a), Samples::U8(b)) => how.run(a, from, area, threads, b)?,
        (Samples::U16(a), Samples::U16(b)) => how.run(a, from, area, threads, b)?,
        (Samples::F32(a), Samples::F32(b)) => how.run(a, from, area, threads, b)?,
        _ => unreachable!("made of the same kind"),
    }
    Ok(out)
}

struct Turn<'a> {
    simd: Simd,
    small: Option<Smaller<'a>>,
    call: &'a AffineCall,
    cancel: &'a AtomicI32,
}

/// Of `n` places from `at` on, those inside 0..size: (the first, the one after
/// the last, where the first is). None inside: the first alone, at the edge.
fn inside(at: i64, n: usize, size: u32) -> (usize, usize, u32) {
    let (a, b) = ((-at).clamp(0, n as i64), (size as i64 - at).clamp(0, n as i64));
    if a < b {
        (a as usize, b as usize, (at + a) as u32)
    } else {
        (0, 1, at.clamp(0, size as i64 - 1) as u32)
    }
}

impl Turn<'_> {
    fn run<T: Sample>(&self, samples: &[T], from: &Picture, area: [u32; 4], threads: usize, out: &mut [T]) -> Result<(), Error> {
        if from.alpha {
            self.tiles::<T, 4>(From::new::<4>(samples, from.width, area), threads, out)
        } else {
            self.tiles::<T, 3>(From::new::<3>(samples, from.width, area), threads, out)
        }
    }

    fn tiles<T: Sample, const C: usize>(&self, from: From<T>, threads: usize, out: &mut [T]) -> Result<(), Error> {
        let (w, h, m) = (self.call.w, self.call.h, self.call.matrix);
        // 128 x 128, or less for a matrix that shrinks: a tile's patch is
        // never over 256 x 256 pixels.
        let reach = (m[0].abs() + m[1].abs()).max(m[3].abs() + m[4].abs());
        let side = (248.0 / reach).clamp(1.0, 128.0) as u32;
        let workers = work::workers_for_in(w as usize * h as usize, 64 << 10, threads);
        let to = To::new(out, w as usize * C);
        tiles((w, h), (side, side), workers, self.cancel, |t, held| self.tile::<T, C>(&from, &to, t, held))
    }

    fn tile<T: Sample, const C: usize>(&self, from: &From<T>, to: &To<T>, t: Tile, held: &mut Held) -> Result<(), Error> {
        stopped(self.cancel)?;
        let m = self.call.matrix;
        // The places of one axis: (at the tile's first pixel, the least, the most).
        let places = |a: f64, b: f64, c: f64| {
            let start = a * t.x0 as f64 + b * t.y0 as f64 + c;
            let (over, down) = (a * (t.x1 - t.x0 - 1) as f64, b * (t.y1 - t.y0 - 1) as f64);
            (start, start + over.min(0.0) + down.min(0.0), start + over.max(0.0) + down.max(0.0))
        };
        let (xs, ys) = (places(m[0], m[1], m[2]), places(m[3], m[4], m[5]));
        // The patch: from one pixel before the first place to two after the
        // last, and one more on each side for what rounding does in between.
        let (ox, oy) = (xs.1.floor() as i64 - 2, ys.1.floor() as i64 - 2);
        let (pw, ph) = ((xs.2.floor() as i64 + 4 - ox) as usize, (ys.2.floor() as i64 + 4 - oy) as usize);
        let Held { row, sums, line, patch } = held;
        let (patch, wide) = (grow(patch, pw * ph * C)?, pw * C);
        let (w, h) = self.small.as_ref().map_or((from.w, from.h), |s| s.size());
        let ((i0, i1, x0), (j0, j1, y0)) = (inside(ox, pw, w), inside(oy, ph, h));
        let (x1, y1) = (x0 + (i1 - i0) as u32, y0 + (j1 - j0) as u32);
        match &self.small {
            Some(small) => small.tile::<T, C>(from, Tile { x0, x1, y0, y1 }, row, sums, line, |y, line| {
                let to = &mut patch[(j0 + (y - y0) as usize) * wide..][i0 * C..i1 * C];
                self.simd.between::<C>(line, small.linear, T::CLIPS, to);
            })?,
            None => {
                for y in y0..y1 {
                    let to = &mut patch[(j0 + (y - y0) as usize) * wide..][i0 * C..i1 * C];
                    self.simd.unpack::<T, C>(from.row::<C>(y, x0, x1), false, to);
                }
            }
        }
        // The edge's pixels go on outside.
        for row in patch[j0 * wide..j1 * wide].chunks_exact_mut(wide) {
            for i in 0..i0 {
                row.copy_within(i0 * C..(i0 + 1) * C, i * C);
            }
            for i in i1..pw {
                row.copy_within((i1 - 1) * C..i1 * C, i * C);
            }
        }
        for j in (0..j0).chain(j1..ph) {
            let edge = if j < j0 { j0 } else { j1 - 1 };
            patch.copy_within(edge * wide..(edge + 1) * wide, j * wide);
        }
        let line = grow(line, (t.x1 - t.x0) as usize * C)?;
        for y in t.y0..t.y1 {
            let down = (y - t.y0) as f64;
            let at = (xs.0 + m[1] * down - ox as f64, ys.0 + m[4] * down - oy as f64);
            self.simd.across::<C>(patch, pw, at, (m[0], m[3]), line);
            // SAFETY: the result outlives the call, and only this task has this tile.
            let d = unsafe { to.part(y, t.x0 as usize * C, t.x1 as usize * C) };
            self.simd.pack::<T, C>(line, false, d);
        }
        Ok(())
    }
}

// -- The plain road's plan -----------------------------------------------------------

/// The level crop `area` of `from` as `out_w` x `out_h` pixels, by the plan of
/// `geometry::native_resized`: made smaller with Lanczos3 (in linear light if
/// asked), bigger with the bicubic. At its own size: a copy.
#[allow(clippy::too_many_arguments)]
pub fn resized(from: &Picture, area: [u32; 4], out_w: u32, out_h: u32, linear: bool, threads: usize, cancel: &AtomicI32) -> Result<Picture, Error> {
    from.check("resize", area)?;
    let plan = geometry::resized_plan(area[2], area[3], out_w, out_h, linear);
    let whole = [0.0, 0.0, area[2] as f64, area[3] as f64];
    match (&plan.resize, &plan.affine) {
        (Some(c), None) => resize(from, area, whole, c.w, c.h, c.linear, threads, cancel),
        (None, Some(c)) => turn(from, area, c, threads, cancel),
        (Some(small), Some(c)) => both(from, area, small, c, threads, cancel),
        (None, None) => copied(from, area, threads, cancel),
    }
}

/// Made smaller, then the bicubic.
fn both(
    from: &Picture,
    area: [u32; 4],
    small: &ResizeCall,
    call: &AffineCall,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<Picture, Error> {
    from.check("resize", area)?;
    let (simd, part) = (Simd::best(), small.crop.unwrap_or([0.0, 0.0, area[2] as f64, area[3] as f64]));
    let small = Smaller::new(simd, area, part, small.w, small.h, small.linear, cancel)?;
    turn_on(simd, from, area, Some(small), call, threads, cancel)
}

/// The box `b` of `from`, turned by `angle` degrees about its centre, as
/// `out_w` x `out_h` pixels, by the plan of `geometry::native_turned`.
#[allow(clippy::too_many_arguments)]
pub fn turned(
    from: &Picture,
    b: CropBox,
    angle: f64,
    out_w: u32,
    out_h: u32,
    linear: bool,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<Picture, Error> {
    let plan = geometry::turned_plan(from.width, from.height, b, angle, out_w, out_h, linear)?;
    match &plan.resize {
        Some(small) => both(from, small.region, small, &plan.affine, threads, cancel),
        None => turn(from, from.whole(), &plan.affine, threads, cancel),
    }
}

/// `area` of `from`, sample for sample.
fn copied(from: &Picture, area: [u32; 4], threads: usize, cancel: &AtomicI32) -> Result<Picture, Error> {
    fn rows<T: Sample>(s: &[T], from: &Picture, [x, y, w, h]: [u32; 4], out: &mut [T], threads: usize, cancel: &AtomicI32) -> Result<(), Error> {
        let (c, wide) = (from.channels(), w as usize * from.channels());
        let to = To::new(out, wide);
        let workers = work::workers_for_in(wide * h as usize, 4 << 20, threads);
        tiles((w, h), (w, 64), workers, cancel, |t, _| {
            for i in t.y0..t.y1 {
                let at = (y + i) as usize * from.width as usize * c + x as usize * c;
                // SAFETY: the result outlives the call, and only this task has these rows.
                unsafe { to.part(i, 0, wide) }.copy_from_slice(&s[at..at + wide]);
            }
            Ok(())
        })
    }
    let mut out = Picture::blank(area[2], area[3], from.alpha, from.bits())?;
    match (&from.samples, &mut out.samples) {
        (Samples::U8(a), Samples::U8(b)) => rows(a, from, area, b, threads, cancel)?,
        (Samples::U16(a), Samples::U16(b)) => rows(a, from, area, b, threads, cancel)?,
        (Samples::F32(a), Samples::F32(b)) => rows(a, from, area, b, threads, cancel)?,
        _ => unreachable!("made of the same kind"),
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
