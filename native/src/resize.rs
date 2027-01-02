//! Lanczos resize of 8-bit RGB pixels that are already in memory, optionally
//! averaged in linear light.
//!
//! The output is cut into tiles and each tile is resized by a task of the
//! shared pool, so a task's working set stays inside its CPU cache and no
//! image-sized temporary is ever allocated. The result is the same as one
//! whole-image call.
//!
//! The kernels that ring (Lanczos, the cubics), and everything in linear
//! light, are resized here in single-precision numbers: a kernel with
//! negative lobes undershoots black and overshoots white next to a bright
//! star (by up to 27% of the step for Lanczos3), and the second of the two
//! passes cancels most of what the first overshot, which it cannot do when
//! the first pass's result has been clipped to 0..255 in between (pixels
//! around saturated star cores then come out up to 47 levels wrong). So
//! nothing is clipped or rounded before the very end. (The common case, a
//! shrink of up to 8x outside linear light on a CPU with SSE4.1, is done in
//! whole numbers instead, with the same rule: resize/int8.rs.) The kernels that are
//! positive throughout go to fast_image_resize on the 8-bit pixels (AVX2 /
//! SSE4.1 with a plain fallback), tile by tile with a fractional crop box.
//!
//! Memory that cannot be had is an error, not an abort.

use std::marker::PhantomData;
use std::sync::OnceLock;

use fast_image_resize as fir;
use fir::pixels::{InnerPixel, U8x3};
use fir::{FilterType, ImageView, ImageViewMut, ResizeAlg, ResizeOptions, Resizer};

use crate::cpu::{self, Level};
use crate::pool::{self, Hooks, Progress};
use crate::{check_image, grow, guard, Fail, NoMemory, OK};
use std::ffi::c_void;
use std::sync::atomic::AtomicI32;

/// dfv_resize_rgb8 flag: average in linear light (sRGB transfer curve).
pub const FLAG_LINEAR: u32 = 1;

// ---------------------------------------------------------------------------
// A view of pixels reached through a pointer and a row stride.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Strided<P> {
    ptr: *mut u8,
    pub stride: isize,
    pub w: u32,
    pub h: u32,
    _p: PhantomData<P>,
}

// The exported functions' callers promise the memory stays valid and is not
// written by anyone else for the length of the call; tasks write disjoint
// parts of the output.
unsafe impl<P> Send for Strided<P> {}
unsafe impl<P> Sync for Strided<P> {}

impl<P: InnerPixel> Strided<P> {
    pub fn new(ptr: *mut u8, stride: isize, w: u32, h: u32) -> Self {
        Self { ptr, stride, w, h, _p: PhantomData }
    }

    /// The rectangle (x, y, w, h) of this view. The caller keeps it inside.
    fn sub(&self, x: u32, y: u32, w: u32, h: u32) -> Self {
        let ptr = unsafe { self.row_ptr(y).add(x as usize * std::mem::size_of::<P>()) };
        Self { ptr, stride: self.stride, w, h, _p: PhantomData }
    }

    #[inline(always)]
    pub fn row_ptr(&self, y: u32) -> *mut u8 {
        unsafe { self.ptr.offset(y as isize * self.stride) }
    }
}

unsafe impl<P: InnerPixel> ImageView for Strided<P> {
    type Pixel = P;

    fn width(&self) -> u32 {
        self.w
    }

    fn height(&self) -> u32 {
        self.h
    }

    fn iter_rows(&self, start_row: u32) -> impl Iterator<Item = &[P]> {
        let w = self.w as usize;
        (start_row..self.h).map(move |y| unsafe { std::slice::from_raw_parts(self.row_ptr(y) as *const P, w) })
    }
}

unsafe impl<P: InnerPixel> ImageViewMut for Strided<P> {
    fn iter_rows_mut(&mut self, start_row: u32) -> impl Iterator<Item = &mut [P]> {
        let w = self.w as usize;
        let me = *self;
        (start_row..self.h).map(move |y| unsafe { std::slice::from_raw_parts_mut(me.row_ptr(y) as *mut P, w) })
    }
}

// ---------------------------------------------------------------------------
// Kernels and look-up tables
// ---------------------------------------------------------------------------

// Lanczos3 from a table: two sin() for every weight of every call add up.
// Linear interpolation in 4096 steps a pixel is exact to 3e-8, at the limit
// of the single-precision weights.
const LZ_STEPS: f64 = 4096.0;

fn lanczos_table() -> &'static [f64] {
    static T: OnceLock<Vec<f64>> = OnceLock::new();
    T.get_or_init(|| {
        let n = (3.0 * LZ_STEPS) as usize;
        let mut t = Vec::with_capacity(n + 2);
        for i in 0..=n {
            let x = i as f64 / LZ_STEPS;
            let v = if i == 0 {
                1.0
            } else if i == n {
                0.0
            } else {
                let a = x * std::f64::consts::PI;
                let b = a / 3.0;
                (a.sin() / a) * (b.sin() / b)
            };
            t.push(v);
        }
        t.push(0.0);
        t
    })
}

fn lanczos3_fast(x: f64) -> f64 {
    let x = x.abs();
    // Also turns away NaN, which must not become a table index.
    if !(x < 3.0) {
        return 0.0;
    }
    let t = x * LZ_STEPS;
    let i = t as usize;
    let f = t - i as f64;
    let tab = lanczos_table();
    // i <= 3 * LZ_STEPS - 1 here, and the table has two more entries than that.
    tab[i] + (tab[i + 1] - tab[i]) * f
}

/// Catmull-Rom (a = -0.5).
fn catmull_rom(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.0 {
        (1.5 * x - 2.5) * x * x + 1.0
    } else if x < 2.0 {
        ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
    } else {
        0.0
    }
}

/// Mitchell-Netravali (B = C = 1/3).
fn mitchell(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.0 {
        (7.0 * x / 6.0 - 2.0) * x * x + 16.0 / 18.0
    } else if x < 2.0 {
        ((2.0 - 7.0 * x / 18.0) * x - 10.0 / 3.0) * x + 16.0 / 9.0
    } else {
        0.0
    }
}

fn bilinear(x: f64) -> f64 {
    (1.0 - x.abs()).max(0.0)
}

fn box_kernel(x: f64) -> f64 {
    if x > -0.5 && x <= 0.5 {
        1.0
    } else {
        0.0
    }
}

fn hamming(x: f64) -> f64 {
    let x = x.abs();
    if x == 0.0 {
        1.0
    } else if x >= 1.0 {
        0.0
    } else {
        let a = x * std::f64::consts::PI;
        (0.54 + 0.46 * a.cos()) * a.sin() / a
    }
}

/// Sigma 0.5, cut off at 3.
fn gaussian(x: f64) -> f64 {
    if x.abs() <= 3.0 {
        (-2.0 * x * x).exp()
    } else {
        0.0
    }
}

struct Kernel {
    curve: fn(f64) -> f64,
    /// Support in source pixels at scale 1.
    support: f64,
    /// The resize crate's algorithm for this kernel, where the crate may be
    /// given the 8-bit pixels as they are: see `resize`.
    direct: Option<ResizeAlg>,
}

// Which kernels the resize crate is trusted with.
//
// Only kernels that are positive ALL THROUGH their support. Two reasons:
//
// 1. The crate drops weights that are exactly 0.0 from both ends of an output
//    pixel's window and then takes for granted that the first output pixel of
//    a call has the lowest window start and the last one the highest window
//    end (its resizer.rs: `b.start -= x_first`, a temporary image of
//    `last.start + last.size - x_first` columns). A kernel with a zero INSIDE
//    its support breaks that. The crate's own Catmull-Rom is exactly 0 one
//    pixel from its centre, so an output pixel centred on a source pixel kept
//    a window of one pixel, starting later than its neighbour's: with such a
//    pixel first in a tile the subtraction wrapped and the crate read
//    gigabytes outside the source (the process died); with one last, the
//    temporary image came out a column short and the pixels before it were
//    made from stale memory. (Zeros AT the edge of the support are harmless:
//    trimming those only drops pixels that lie outside it.)
// 2. A kernel with negative lobes overshoots, and the crate keeps 8-bit
//    pixels between its two passes: see the top of this file.
//
// So the kernels that ring (Lanczos, the two cubics) never reach the crate,
// and any kernel added to its side of this table has to be positive wherever
// it is not cut off. The tests hold the four below to that.
fn filter_of(code: i32) -> Option<Kernel> {
    let ours = |curve: fn(f64) -> f64, support: f64| Some(Kernel { curve, support, direct: None });
    let theirs = |curve: fn(f64) -> f64, support: f64, alg: ResizeAlg| Some(Kernel { curve, support, direct: Some(alg) });
    match code {
        0 => ours(lanczos3_fast, 3.0),
        1 => ours(catmull_rom, 2.0),
        2 => ours(mitchell, 2.0),
        3 => theirs(bilinear, 1.0, ResizeAlg::Convolution(FilterType::Bilinear)),
        4 => theirs(box_kernel, 0.5, ResizeAlg::Convolution(FilterType::Box)),
        5 => theirs(hamming, 1.0, ResizeAlg::Convolution(FilterType::Hamming)),
        6 => theirs(gaussian, 3.0, ResizeAlg::Convolution(FilterType::Gaussian)),
        7 => theirs(box_kernel, 0.5, ResizeAlg::Nearest),
        _ => None,
    }
}

/// sRGB levels to linear light and back. Linear light runs from 0.0 to
/// LIGHT_ONE, in steps fine enough that the two darkest levels are 9 apart.
struct Luts {
    to_light: [f32; 256],
    to_srgb: Vec<u8>, // LIGHT_ONE + 1 entries
}

const LIGHT_ONE: usize = 32000;

fn luts() -> &'static Luts {
    static L: OnceLock<Luts> = OnceLock::new();
    L.get_or_init(|| {
        let mut to_light = [0f32; 256];
        for (i, v) in to_light.iter_mut().enumerate() {
            let s = i as f64 / 255.0;
            let l = if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) };
            *v = (l * LIGHT_ONE as f64).round() as f32;
        }
        let mut to_srgb = vec![0u8; LIGHT_ONE + 1];
        for (i, v) in to_srgb.iter_mut().enumerate() {
            let l = i as f64 / LIGHT_ONE as f64;
            let s = if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
            *v = (s * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        Luts { to_light, to_srgb }
    })
}

/// A resizer held to `level` (which the CPU must support).
fn resizer(level: Level) -> Resizer {
    #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))]
    let mut rz = Resizer::new();
    #[cfg(target_arch = "x86_64")]
    {
        let want = match level {
            Level::Avx2 => fir::CpuExtensions::Avx2,
            Level::Sse41 => fir::CpuExtensions::Sse4_1,
            Level::Sse2 => fir::CpuExtensions::None,
        };
        if want.is_supported() {
            // SAFETY: only an extension the CPU reports is ever set.
            unsafe { rz.set_cpu_extensions(want) };
        }
    }
    let _ = level;
    rz
}

// ---------------------------------------------------------------------------
// Tiles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub(crate) struct Crop {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

struct Tile {
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
}

/// The output's rows `rows` cut in tiles.
fn tiles(dst_w: u32, rows: (u32, u32), tile_w: u32, tile_h: u32) -> Vec<Tile> {
    let mut v = Vec::new();
    let (mut y0, end) = rows;
    while y0 < end {
        let y1 = y0.saturating_add(tile_h).min(end);
        let mut x0 = 0;
        while x0 < dst_w {
            let x1 = x0.saturating_add(tile_w).min(dst_w);
            v.push(Tile { x0, x1, y0, y1 });
            x0 = x1;
        }
        y0 = y1;
    }
    v
}

/// The part of the crop box that one output tile is made from.
fn tile_crop(c: Crop, t: &Tile, dst_w: u32, dst_h: u32) -> Crop {
    let sx = c.w / dst_w as f64;
    let sy = c.h / dst_h as f64;
    let x0 = c.x + t.x0 as f64 * sx;
    let y0 = c.y + t.y0 as f64 * sy;
    let x1 = if t.x1 == dst_w { c.x + c.w } else { c.x + t.x1 as f64 * sx };
    let y1 = if t.y1 == dst_h { c.y + c.h } else { c.y + t.y1 as f64 * sy };
    Crop { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// Tiles are sized by the source pixels they read, so that a task's data
/// stays in its own cache whatever the scale: about 1024 x 256 source pixels
/// where the resize crate works on the 8-bit pixels. `sx`, `sy` are source
/// pixels per output pixel.
fn default_tile(sx: f64, sy: f64) -> (u32, u32) {
    let pick = |target: f64, scale: f64, lo: u32, hi: u32| ((target / scale).round() as u32).clamp(lo, hi);
    (pick(1024.0, sx, 32, 2048), pick(256.0, sy, 16, 256))
}

/// Tiles of our own passes: about 4096 source pixels wide, and as many output
/// rows as keep a tile's sums near a megabyte (8 at least, which is what
/// bounds a tile's memory for a very large shrink: 100 bytes or so for every
/// source column it reads).
fn wide_tile(sx: f64, support: f64) -> (u32, u32) {
    let tile_w = ((4096.0 / sx).round() as u32).clamp(16, 2048);
    let columns = tile_w as f64 * sx + 2.0 * support * sx.max(1.0) + 4.0;
    let tile_h = (((1 << 20) as f64 / (columns * 12.0)) as u32).clamp(8, 128);
    (tile_w, tile_h)
}

// ---------------------------------------------------------------------------
// Resize
// ---------------------------------------------------------------------------

pub(crate) struct Job {
    pub level: Level,
    pub filter: i32,
    pub linear: bool,
    pub threads: i32,
    /// Output tile size; 0 = pick.
    pub tile: (u32, u32),
}

/// Each output sample's window on the source samples of one axis.
#[derive(Default)]
struct Windows {
    /// (first source sample, samples, where its weights start in `weights`)
    spans: Vec<(u32, u32, usize)>,
    weights: Vec<f32>,
}

impl Windows {
    /// The windows of `n_out` output samples made from the stretch
    /// `from .. from + n_out * scale` of `n_in` source samples: sample k
    /// covers k .. k + 1, the kernel widens with the shrink, samples outside
    /// the picture are left out, and each window's weights add up to one.
    fn new(kernel: &Kernel, n_in: u32, from: f64, scale: f64, n_out: u32) -> Result<Windows, NoMemory> {
        let wide = scale.max(1.0);
        let reach = kernel.support * wide;
        let most = (2.0 * reach).ceil() as usize + 2;
        let mut w = Windows::default();
        crate::reserve(&mut w.spans, n_out as usize)?;
        crate::reserve(&mut w.weights, most.checked_mul(n_out as usize).ok_or(NoMemory)?)?;
        for i in 0..n_out {
            let centre = from + (i as f64 + 0.5) * scale;
            let lo = ((centre - reach).floor().max(0.0) as u32).min(n_in - 1);
            let hi = ((centre + reach).ceil().min(n_in as f64) as u32).max(lo + 1);
            let weight = |j: u32| (kernel.curve)((j as f64 + 0.5 - centre) / wide);
            let sum: f64 = (lo..hi).map(weight).sum();
            let to_one = if sum != 0.0 && sum.is_finite() { 1.0 / sum } else { 1.0 };
            w.spans.push((lo, hi - lo, w.weights.len()));
            w.weights.extend((lo..hi).map(|j| (weight(j) * to_one) as f32));
        }
        Ok(w)
    }

    /// The source samples that output samples `a..b` are made from.
    /// (`source_rows` says the same without the windows.)
    fn reach(&self, a: u32, b: u32) -> (u32, u32) {
        let spans = &self.spans[a as usize..b as usize];
        let first = spans.iter().map(|s| s.0).min().unwrap_or(0);
        let end = spans.iter().map(|s| s.0 + s.1).max().unwrap_or(0);
        (first, end)
    }

    fn of(&self, i: u32) -> (u32, &[f32]) {
        let (first, n, at) = self.spans[i as usize];
        (first, &self.weights[at..at + n as usize])
    }
}

/// So many source rows are added to an output row's sums in one go, one after the
/// other in the same step: the sums are read and written once for them all.
const ROWS: usize = 4;

/// What a task of our own passes keeps between tiles.
struct Scratch {
    /// `ROWS` source rows as numbers: levels, or linear light.
    row: Vec<f32>,
    /// The weighted sums of source rows: one row of them for each output row
    /// of the tile, as wide as the source columns the tile reads.
    sums: Vec<f32>,
}

// The inner loops of the pass down the columns: a row of levels as
// single-precision numbers, and sums += weight * row, for one row and for `ROWS`. Plain loops that the
// compiler turns into SIMD; the copies below are the same code built for
// AVX2 and SSE4.1, picked by the CPU level. Every version does the same
// single-precision multiply and add for each value, so all give the same bits.
#[inline(always)]
fn spread(row: &mut [f32], levels: &[u8]) {
    for (o, v) in row.iter_mut().zip(levels) {
        *o = *v as f32;
    }
}

#[inline(always)]
fn add(sums: &mut [f32], row: &[f32], weight: f32) {
    for (s, v) in sums.iter_mut().zip(row) {
        *s += weight * *v;
    }
}

/// `add` of `ROWS` rows, `sums.len()` numbers each and one after the other in
/// `rows`, in that order.
#[inline(always)]
fn add_rows(sums: &mut [f32], rows: &[f32], weights: &[f32; ROWS]) {
    let n = sums.len();
    let (a, rest) = rows.split_at(n);
    let (b, rest) = rest.split_at(n);
    let (c, d) = rest.split_at(n);
    for ((((s, a), b), c), d) in sums.iter_mut().zip(a).zip(b).zip(c).zip(d) {
        *s = (((*s + weights[0] * *a) + weights[1] * *b) + weights[2] * *c) + weights[3] * *d;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn add_rows_avx2(sums: &mut [f32], rows: &[f32], weights: &[f32; ROWS]) {
    add_rows(sums, rows, weights)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn spread_avx2(row: &mut [f32], levels: &[u8]) {
    spread(row, levels)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn add_avx2(sums: &mut [f32], row: &[f32], weight: f32) {
    add(sums, row, weight)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn spread_sse41(row: &mut [f32], levels: &[u8]) {
    spread(row, levels)
}

/// Which copies of those loops this CPU may run at `level`.
#[derive(Clone, Copy)]
enum Simd {
    Plain,
    #[cfg(target_arch = "x86_64")]
    Sse41,
    #[cfg(target_arch = "x86_64")]
    Avx2,
}

impl Simd {
    fn of(level: Level) -> Simd {
        #[cfg(target_arch = "x86_64")]
        {
            if level == Level::Avx2 && std::is_x86_feature_detected!("avx2") {
                return Simd::Avx2;
            }
            if level != Level::Sse2 && std::is_x86_feature_detected!("sse4.1") {
                return Simd::Sse41;
            }
        }
        let _ = level;
        Simd::Plain
    }

    #[inline]
    fn spread(self, row: &mut [f32], levels: &[u8]) {
        match self {
            Simd::Plain => spread(row, levels),
            // SAFETY: `of` hands these out only on a CPU that has the instructions.
            #[cfg(target_arch = "x86_64")]
            Simd::Sse41 => unsafe { spread_sse41(row, levels) },
            #[cfg(target_arch = "x86_64")]
            Simd::Avx2 => unsafe { spread_avx2(row, levels) },
        }
    }

    #[inline]
    fn add(self, sums: &mut [f32], row: &[f32], weight: f32) {
        match self {
            // SAFETY: as above.
            #[cfg(target_arch = "x86_64")]
            Simd::Avx2 => unsafe { add_avx2(sums, row, weight) },
            // Four numbers at a time is what every x86-64 has.
            _ => add(sums, row, weight),
        }
    }

    #[inline]
    fn add_rows(self, sums: &mut [f32], rows: &[f32], weights: &[f32; ROWS]) {
        match self {
            // SAFETY: as above.
            #[cfg(target_arch = "x86_64")]
            Simd::Avx2 => unsafe { add_rows_avx2(sums, rows, weights) },
            _ => add_rows(sums, rows, weights),
        }
    }
}

/// One output pixel of the pass along a row: the weighted sum of the pixels
/// from `px` on (three numbers each; the fourth of the result is not a
/// colour). Four sums are kept side by side and added at the end, in the
/// same order on every CPU, so every CPU gives the same bits.
///
/// # Safety
/// `px` must be good for reading `3 * weights.len() + 1` numbers.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn along(px: *const f32, weights: &[f32]) -> Quad {
    // SSE2 is part of every x86-64.
    use std::arch::x86_64::*;
    let n = weights.len();
    let w = weights.as_ptr();
    let tap = |k: usize| _mm_mul_ps(_mm_set1_ps(*w.add(k)), _mm_loadu_ps(px.add(k * 3)));
    let (mut a0, mut a1, mut a2, mut a3) = (_mm_setzero_ps(), _mm_setzero_ps(), _mm_setzero_ps(), _mm_setzero_ps());
    let mut k = 0;
    while k + 4 <= n {
        a0 = _mm_add_ps(a0, tap(k));
        a1 = _mm_add_ps(a1, tap(k + 1));
        a2 = _mm_add_ps(a2, tap(k + 2));
        a3 = _mm_add_ps(a3, tap(k + 3));
        k += 4;
    }
    if k < n {
        a0 = _mm_add_ps(a0, tap(k));
    }
    if k + 1 < n {
        a1 = _mm_add_ps(a1, tap(k + 1));
    }
    if k + 2 < n {
        a2 = _mm_add_ps(a2, tap(k + 2));
    }
    _mm_add_ps(_mm_add_ps(a0, a1), _mm_add_ps(a2, a3))
}

#[cfg(target_arch = "x86_64")]
type Quad = std::arch::x86_64::__m128;
#[cfg(target_arch = "aarch64")]
type Quad = std::arch::aarch64::float32x4_t;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
type Quad = [f32; 4];

/// The four numbers rounded to whole numbers and held to 0..=`most`
/// (`most` < 32768).
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn rounded(v: Quad, most: f32) -> [u16; 4] {
    use std::arch::x86_64::*;
    let v = _mm_min_ps(_mm_max_ps(_mm_add_ps(v, _mm_set1_ps(0.5)), _mm_setzero_ps()), _mm_set1_ps(most));
    let v = _mm_cvttps_epi32(v);
    let mut out = [0u16; 4];
    _mm_storel_epi64(out.as_mut_ptr() as *mut __m128i, _mm_packs_epi32(v, v));
    out
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn rounded(v: Quad, most: f32) -> [u16; 4] {
    use std::arch::aarch64::*;
    let v = vminq_f32(vmaxq_f32(vaddq_f32(v, vdupq_n_f32(0.5)), vdupq_n_f32(0.0)), vdupq_n_f32(most));
    let mut out = [0u16; 4];
    vst1_u16(out.as_mut_ptr(), vmovn_u32(vcvtq_u32_f32(v)));
    out
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
unsafe fn rounded(v: Quad, most: f32) -> [u16; 4] {
    v.map(|v| (v + 0.5).max(0.0).min(most) as u16)
}

/// The same with NEON (and no fused multiply-add, whose bits are others).
///
/// # Safety
/// As above; every 64-bit Arm has NEON.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn along(px: *const f32, weights: &[f32]) -> Quad {
    use std::arch::aarch64::*;
    let mut sums = [vdupq_n_f32(0.0); 4];
    let mut p = px;
    let fours = weights.chunks_exact(4);
    let rest = fours.remainder();
    for w in fours {
        for (k, sum) in sums.iter_mut().enumerate() {
            *sum = vaddq_f32(*sum, vmulq_n_f32(vld1q_f32(p.add(k * 3)), w[k]));
        }
        p = p.add(12);
    }
    for (k, w) in rest.iter().enumerate() {
        sums[k] = vaddq_f32(sums[k], vmulq_n_f32(vld1q_f32(p.add(k * 3)), *w));
    }
    vaddq_f32(vaddq_f32(sums[0], sums[1]), vaddq_f32(sums[2], sums[3]))
}

/// The same arithmetic in the same order, for other CPUs.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
unsafe fn along(px: *const f32, weights: &[f32]) -> Quad {
    let mut acc = [[0f32; 4]; 4];
    for (k, w) in weights.iter().enumerate() {
        let p = std::ptr::read_unaligned(px.add(k * 3) as *const [f32; 4]);
        for c in 0..4 {
            acc[k & 3][c] += w * p[c];
        }
    }
    let mut out = [0f32; 4];
    for c in 0..4 {
        out[c] = (acc[0][c] + acc[1][c]) + (acc[2][c] + acc[3][c]);
    }
    out
}

fn no_memory<E>(_: E) -> String {
    pool::NO_MEMORY.to_string()
}

/// Resize the part of `src` inside `crop` to fill `dst`. The edge of `src`
/// is the edge of the picture: the kernels never read past it.
#[cfg(test)]
pub(crate) fn resize(src: Strided<U8x3>, crop: Crop, dst: Strided<U8x3>, job: &Job, hooks: &Hooks) -> Result<(), pool::Stop> {
    resize_rows(src, crop, dst, (0, dst.h), job, hooks)
}

/// The rows of a source of `src_h` that the output rows `rows` are made from
/// with Lanczos3, when the output's `dst_h` rows are made from the stretch
/// `y .. y + h`: what `Windows::reach` says of them.
pub(crate) fn source_rows(src_h: u32, y: f64, h: f64, dst_h: u32, rows: (u32, u32)) -> (u32, u32) {
    let scale = h / dst_h as f64;
    let reach = 3.0 * scale.max(1.0);
    let centre = |i: u32| y + (i as f64 + 0.5) * scale;
    let lo = ((centre(rows.0) - reach).floor().max(0.0) as u32).min(src_h - 1);
    let last = ((centre(rows.1 - 1) - reach).floor().max(0.0) as u32).min(src_h - 1);
    (lo, ((centre(rows.1 - 1) + reach).ceil().min(src_h as f64) as u32).max(last + 1))
}

/// `resize`, for the output's rows `rows` only: each comes out as it does in
/// the whole. No other row of `dst` is touched, and of `src` only those that
/// `source_rows` names are read (with Lanczos3).
pub(crate) fn resize_rows(src: Strided<U8x3>, crop: Crop, dst: Strided<U8x3>, rows: (u32, u32), job: &Job, hooks: &Hooks) -> Result<(), pool::Stop> {
    let kernel = filter_of(job.filter).ok_or_else(|| pool::Stop::Failed("unknown resize filter".into()))?;
    let (dst_w, dst_h) = (dst.w, dst.h);
    let (sx, sy) = (crop.w / dst_w as f64, crop.h / dst_h as f64);

    // The resize crate, on the 8-bit pixels as they are: for the kernels it
    // is trusted with (see `filter_of`), outside linear light. Nearest
    // neighbour averages nothing, so it is the same in linear light.
    if let Some(alg) = kernel.direct.filter(|alg| !job.linear || matches!(alg, ResizeAlg::Nearest)) {
        let picked = default_tile(sx, sy);
        let tile_w = if job.tile.0 == 0 { picked.0 } else { job.tile.0 };
        let tile_h = if job.tile.1 == 0 { picked.1 } else { job.tile.1 };
        let tiles = tiles(dst_w, rows, tile_w, tile_h);
        let failed = |e: fir::ResizeError| format!("the resize failed: {e}");
        return pool::for_each(job.threads, tiles.len(), hooks, (0.0, 100.0), || resizer(job.level), |rz, i| {
            let t = &tiles[i];
            let c = tile_crop(crop, t, dst_w, dst_h);
            let opt = ResizeOptions::new().resize_alg(alg).crop(c.x, c.y, c.w, c.h);
            let mut d = dst.sub(t.x0, t.y0, t.x1 - t.x0, t.y1 - t.y0);
            rz.resize_typed(&src, &mut d, &opt).map_err(failed)
        });
    }

    // Everything else is done here, in single-precision numbers: nothing is
    // clipped or rounded before the very end (see the top of this file).
    //
    // A tile first goes down the columns, source row by source row: each row
    // it reads is added, times its weight, to the sums of the output rows
    // whose windows it lies in. Then it goes along each row of sums. So what
    // a tile holds is one row of sums for each of its output rows, as wide as
    // the source columns it reads, whatever the shrink; it never holds a copy
    // of the source pixels under its kernels, which grows with the SQUARE of
    // the shrink factor (it once did: 115 MB a thread for a 250x shrink, and
    // no limit).
    Ready::new(&kernel, (src.w, src.h), crop, (dst_w, dst_h), job).map_err(|_| pool::Stop::NoMemory)?.rows(src, dst, rows, job, hooks)
}

/// A resize of our own passes, its weights worked out: any of its rows can
/// be made then, in as many calls as there are.
pub(crate) struct Ready {
    across: Windows,
    down: Windows,
    /// Source pixels per output pixel along a row, and how far the kernel reaches.
    sx: f64,
    support: f64,
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    whole: Option<(int8::IntWindows, int8::IntWindows)>,
}

impl Ready {
    fn new(kernel: &Kernel, (sw, sh): (u32, u32), crop: Crop, (dw, dh): (u32, u32), job: &Job) -> Result<Ready, NoMemory> {
        let (sx, sy) = (crop.w / dw as f64, crop.h / dh as f64);
        let across = Windows::new(kernel, sw, crop.x, sx, dw)?;
        let down = Windows::new(kernel, sh, crop.y, sy, dh)?;
        // The common case of an export, a shrink of up to 8x outside linear
        // light with SSE4.1 or on Arm, in whole numbers: also unclipped between the
        // passes, and faster (see resize/int8.rs).
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let whole = if int8::takes(job, kernel.direct.is_none(), sx, sy) {
            Some((int8::IntWindows::new(&across)?, int8::IntWindows::new(&down)?)).filter(|(a, d)| int8::fits(a, d))
        } else {
            None
        };
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let _ = job;
        Ok(Ready {
            across,
            down,
            sx,
            support: kernel.support,
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            whole,
        })
    }

    /// With Lanczos3, for pictures and a box that `checked` would take.
    pub(crate) fn lanczos(src: (u32, u32), crop: Crop, dst: (u32, u32), job: &Job) -> Result<Ready, NoMemory> {
        Ready::new(&filter_of(0).expect("Lanczos3"), src, crop, dst, job)
    }

    /// The source rows that the output rows `rows` are made from.
    pub(crate) fn source_rows(&self, rows: (u32, u32)) -> (u32, u32) {
        self.down.reach(rows.0, rows.1)
    }

    /// The output's rows `rows`. (`job` as it was in `new`.)
    pub(crate) fn rows(&self, src: Strided<U8x3>, dst: Strided<U8x3>, rows: (u32, u32), job: &Job, hooks: &Hooks) -> Result<(), pool::Stop> {
        let (across, down, sx) = (&self.across, &self.down, self.sx);
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if let Some((a, d)) = &self.whole {
            return int8::resize(src, dst, rows, across, a, d, sx, self.support, job, hooks);
        }
        own_rows(src, dst, rows, across, down, wide_tile(sx, self.support), job, hooks)
    }
}

/// `Ready::rows` in single-precision numbers, in tiles of `picked` unless `job` says others.
#[allow(clippy::too_many_arguments)]
fn own_rows(src: Strided<U8x3>, dst: Strided<U8x3>, rows: (u32, u32), across: &Windows, down: &Windows, picked: (u32, u32), job: &Job,
            hooks: &Hooks) -> Result<(), pool::Stop> {
    let dst_w = dst.w;
    let tile_w = if job.tile.0 == 0 { picked.0 } else { job.tile.0 };
    let tile_h = if job.tile.1 == 0 { picked.1 } else { job.tile.1 };
    let tiles = tiles(dst_w, rows, tile_w, tile_h);
    let linear = job.linear;
    let l = luts();
    let simd = Simd::of(job.level);
    // Where the result is clipped: at white.
    let most = if linear { LIGHT_ONE as f32 } else { 255.0 };
    let init = || Scratch { row: Vec::new(), sums: Vec::new() };
    pool::for_each(job.threads, tiles.len(), hooks, (0.0, 100.0), init, |sc, i| {
        let t = &tiles[i];
        let (c0, c1) = across.reach(t.x0, t.x1);
        let (r0, r1) = down.reach(t.y0, t.y1);
        let (w, th) = ((c1 - c0) as usize, (t.y1 - t.y0) as usize);
        // Sized to what this tile needs and no more (one number to spare:
        // `along` reads four where a pixel has three), and it is an error,
        // not the end of the process, when the memory is not there.
        let wide = w.checked_mul(3).ok_or_else(|| pool::NO_MEMORY.to_string())?;
        let cells = wide.checked_mul(th).and_then(|n| n.checked_add(1)).ok_or_else(|| pool::NO_MEMORY.to_string())?;
        let held = wide.checked_mul(ROWS).ok_or_else(|| pool::NO_MEMORY.to_string())?;
        grow(&mut sc.row, held).map_err(no_memory)?;
        grow(&mut sc.sums, cells).map_err(no_memory)?;
        let row = &mut sc.row[..held];
        let sums = &mut sc.sums[..cells];
        sums.fill(0.0);

        // Down the columns.
        for r in (r0..r1).step_by(ROWS) {
            let some = (r1 - r).min(ROWS as u32);
            for (row, r) in row.chunks_exact_mut(wide).zip(r..r + some) {
                // SAFETY: r < src.h, and columns c0..c1 lie inside the source.
                let s = unsafe { std::slice::from_raw_parts(src.row_ptr(r).add(c0 as usize * 3), wide) };
                if linear {
                    for (o, i) in row.iter_mut().zip(s) {
                        *o = l.to_light[*i as usize];
                    }
                } else {
                    simd.spread(row, s);
                }
            }
            for (y, into) in sums.chunks_exact_mut(wide).enumerate() {
                let (first, weights) = down.of(t.y0 + y as u32);
                // (Those of these rows that lie in its window.)
                let (from, to) = (first.clamp(r, r + some), (first + weights.len() as u32).clamp(r, r + some));
                if from >= to {
                    continue;
                }
                let weights = &weights[(from - first) as usize..(to - first) as usize];
                if let Ok(weights) = weights.try_into() {
                    simd.add_rows(into, row, weights);
                } else {
                    for (row, w) in row[(from - r) as usize * wide..].chunks_exact(wide).zip(weights) {
                        simd.add(into, row, *w);
                    }
                }
            }
        }

        // Along the rows.
        for y in 0..th {
            let line = &sums[y * wide..];
            // SAFETY: the tile lies inside the output.
            let d = unsafe {
                std::slice::from_raw_parts_mut(dst.row_ptr(t.y0 + y as u32).add(t.x0 as usize * 3), (t.x1 - t.x0) as usize * 3)
            };
            for (x, o) in d.chunks_exact_mut(3).enumerate() {
                let (first, weights) = across.of(t.x0 + x as u32);
                let at = (first - c0) as usize * 3;
                // The window lies inside c0..c1, and one number follows the
                // last pixel of every row of sums.
                assert!(at + weights.len() * 3 + 1 <= line.len());
                // SAFETY: checked on the line above.
                let v = unsafe { rounded(along(line.as_ptr().add(at), weights), most) };
                if linear {
                    for c in 0..3 {
                        o[c] = l.to_srgb[v[c] as usize];
                    }
                } else {
                    for c in 0..3 {
                        o[c] = v[c] as u8;
                    }
                }
            }
        }
        Ok(())
    })
}

/// Resize a crop of an 8-bit RGB image.
///
/// src, src_stride, src_w, src_h   the pixels the kernels may read (stride in
///                                 bytes between rows). The edge of this area
///                                 is treated as the edge of the picture.
/// crop_x, crop_y, crop_w, crop_h  the box inside it that becomes the output,
///                                 in source pixels (edges, so the whole image
///                                 is 0, 0, src_w, src_h; fractions allowed)
/// dst, dst_stride, dst_w, dst_h   where the result goes; must not overlap src
/// filter      0 Lanczos3, 1 Catmull-Rom, 2 Mitchell, 3 bilinear, 4 box,
///             5 Hamming, 6 Gaussian, 7 nearest
/// flags       1 = average in linear light
/// threads     most threads of the shared pool to use at once
/// tile_w/h    output tile size; 0 = pick
/// cancel      NULL, or an int the caller sets non-zero (from any thread) to stop
/// progress    NULL, or a callback run on the calling thread every ms or
///             so with 0..100; non-zero from it also stops the work
/// Returns 0 done, 1 cancelled (the output is then unfinished), negative on
/// error (see dfv_last_error).
///
/// # Safety
/// The pointers must describe readable / writable memory of the stated size.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_resize_rgb8(
    src: *const u8,
    src_stride: isize,
    src_w: i32,
    src_h: i32,
    crop_x: f64,
    crop_y: f64,
    crop_w: f64,
    crop_h: f64,
    dst: *mut u8,
    dst_stride: isize,
    dst_w: i32,
    dst_h: i32,
    filter: i32,
    flags: u32,
    threads: i32,
    tile_w: i32,
    tile_h: i32,
    cancel: *const i32,
    progress: Option<Progress>,
    user: *mut c_void,
) -> i32 {
    guard(|| {
        let hooks = Hooks { cancel: cancel as *const AtomicI32, progress, user, told: None };
        checked(
            (src, src_stride, src_w, src_h),
            [crop_x, crop_y, crop_w, crop_h],
            (dst, dst_stride, dst_w, dst_h),
            None,
            filter,
            flags,
            threads,
            (tile_w, tile_h),
            &hooks,
        )
    })
}

/// The resize that is asked for, once it is known to be one that can be done;
/// `rows`: only these of the output (`resize_rows`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn checked(
    (src, src_stride, src_w, src_h): (*const u8, isize, i32, i32),
    [crop_x, crop_y, crop_w, crop_h]: [f64; 4],
    (dst, dst_stride, dst_w, dst_h): (*mut u8, isize, i32, i32),
    rows: Option<(u32, u32)>,
    filter: i32,
    flags: u32,
    threads: i32,
    (tile_w, tile_h): (i32, i32),
    hooks: &Hooks,
) -> Result<i32, Fail> {
    let (sw, sh) = check_image("resize: source", src, src_stride, src_w as i64, src_h as i64)?;
    let (dw, dh) = check_image("resize: output", dst, dst_stride, dst_w as i64, dst_h as i64)?;
    // Written so that a NaN anywhere fails the test.
    let inside = crop_w > 0.0
        && crop_h > 0.0
        && crop_x >= 0.0
        && crop_y >= 0.0
        && crop_x + crop_w <= sw as f64 + 1e-6
        && crop_y + crop_h <= sh as f64 + 1e-6;
    if !inside {
        return Err(Fail::args(format!(
            "resize: the box {crop_x}, {crop_y}, {crop_w} x {crop_h} is not inside the {sw} x {sh} source"
        )));
    }
    if filter_of(filter).is_none() || flags & !FLAG_LINEAR != 0 || tile_w < 0 || tile_h < 0 {
        return Err(Fail::args("resize: unknown filter or flag, or a negative tile size"));
    }
    let rows = rows.unwrap_or((0, dh as u32));
    if rows.0 >= rows.1 || rows.1 > dh as u32 {
        return Err(Fail::args(format!("resize: there are no rows {} to {} in an output of {dh}", rows.0, rows.1)));
    }
    let crop = Crop { x: crop_x, y: crop_y, w: crop_w.min(sw as f64 - crop_x), h: crop_h.min(sh as f64 - crop_y) };
    if !(crop.w > 0.0 && crop.h > 0.0) {
        return Err(Fail::args("resize: the box has no area inside the source"));
    }
    let job = Job {
        level: cpu::level(),
        filter,
        linear: flags & FLAG_LINEAR != 0,
        threads,
        tile: (tile_w as u32, tile_h as u32),
    };
    let s = Strided::<U8x3>::new(src as *mut u8, src_stride, sw as u32, sh as u32);
    let d = Strided::<U8x3>::new(dst, dst_stride, dw as u32, dh as u32);
    resize_rows(s, crop, d, rows, &job, hooks)?;
    Ok(OK)
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod int8;

#[cfg(test)]
mod tests;
