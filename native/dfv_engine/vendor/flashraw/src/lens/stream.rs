//! The geometric correction as a stream: bands of output rows, each demosaicing only the
//! camera rows it samples, resampled from planar rows and encoded straight into the output.
//!
//! No full-resolution camera or linear image exists at any point. [`super::engine`] holds the
//! scalar reference of the resampling; this renderer samples the same positions with the same
//! filters and gives the same pixels to within floating-point rounding (the sums run in
//! another order, in lanes the compiler turns into SSE, NEON or WebAssembly SIMD).

use super::Resampling;
use super::engine::{Area, Finish, Gain, GainTable, MINIFICATION, Post, SamplingGrid, weights};
use super::kernel;
use crate::Result;
use flashraw_core::par;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

/// Output rows of one band: a strip of the demosaic ([`crate::process`], 64 rows) for every
/// thread, so that all of them have work, within bounds that keep the band's buffers small.
pub(crate) fn band_rows() -> usize {
    (64 * par::threads()).clamp(256, 1024)
}

/// Writes camera rows `a..b` into its third argument, each row as its red, then its green,
/// then its blue samples.
pub(crate) type Develop<'a> = dyn FnMut(usize, usize, &mut [f32]) -> Result<()> + 'a;

/// Rows `first..first + rows` of the camera image (`width` x `height` pixels, `step` active
/// pixels each). A row holds `width` samples of each channel in turn, so that the taps of a
/// filter are contiguous.
pub(crate) struct Window {
    pub width: usize,
    pub height: usize,
    pub step: f64,
    first: usize,
    rows: usize,
    data: Vec<f32>,
}

impl Window {
    pub fn new(width: usize, height: usize, step: f64) -> Self {
        Window { width, height, step, first: 0, rows: 0, data: Vec::new() }
    }

    /// Make rows `lo..hi` available. Rows already held are kept, so a stream of bands develops
    /// every row once.
    pub fn cover(&mut self, lo: usize, hi: usize, develop: &mut Develop<'_>) -> Result<()> {
        let stride = 3 * self.width;
        let hi = hi.min(self.height);
        let lo = lo.min(hi.saturating_sub(1));
        let end = self.first + self.rows;
        if lo < self.first || lo > end {
            // The mapping jumped back (or past everything held): start over.
            (self.first, self.rows) = (lo, 0);
        } else {
            let drop = lo - self.first;
            self.data.copy_within(drop * stride..self.rows * stride, 0);
            (self.first, self.rows) = (lo, self.rows - drop);
        }
        let from = self.first + self.rows;
        if hi <= from {
            return Ok(());
        }
        let len = (hi - self.first) * stride;
        if self.data.len() < len {
            // Room for the following bands too: growing would copy the rows.
            // DFV CHANGE: the first room is asked for as zeros, which the system hands out to
            // the threads that write it, instead of being written here by one.
            if self.rows == 0 {
                self.data = Vec::new();
                self.data = vec![0.0; len + len / 8];
            } else {
                self.data.resize(len + len / 8, 0.0);
            }
        }
        develop(from, hi, &mut self.data[self.rows * stride..len])?;
        self.rows = hi - self.first;
        Ok(())
    }

    /// Image coordinates of an active-area position.
    #[inline(always)]
    fn local(&self, p: f32) -> f32 {
        let step = self.step as f32;
        (p - (step - 1.0) * 0.5) * (1.0 / step)
    }

    /// One sample of channel `c` with an `N`-tap filter, the image's edges repeated.
    #[inline(always)]
    fn sample<const N: usize>(&self, c: usize, t: &Taps<N>) -> f32 {
        let (w, h) = (self.width as isize, self.height as isize);
        let (data, stride) = (&self.data[..], 3 * self.width);
        if t.x0 >= 0 && t.y0 >= 0 && t.x0 + N as isize <= w && t.y0 + N as isize <= h {
            if N == 4 {
                let start = (t.y0 as usize - self.first) * stride + c * self.width + t.x0 as usize;
                // The rows held cover the image rows the taps reach.
                assert!(start + 3 * stride + 4 <= self.rows * stride);
                let wx: &[f32; 4] = t.wx[..].try_into().expect("N is 4");
                let wy: &[f32; 4] = t.wy[..].try_into().expect("N is 4");
                // SAFETY: bounded by the assertion above.
                return unsafe { kernel::sum_4x4(data, start, stride, wx, wy) };
            }
            // Inside the image: rows of contiguous taps, summed down the columns first, which
            // is one vector operation per row.
            let mut at = (t.y0 as usize - self.first) * stride + c * self.width + t.x0 as usize;
            let mut columns = [0f32; N];
            for &ky in &t.wy {
                let row: &[f32; N] = data[at..at + N].try_into().expect("N taps");
                for (s, &v) in columns.iter_mut().zip(row) {
                    *s += ky * v;
                }
                at += stride;
            }
            let mut sum = 0.0;
            for (s, &kx) in columns.iter().zip(&t.wx) {
                sum += s * kx;
            }
            sum
        } else {
            let mut sum = 0.0;
            for (j, &ky) in t.wy.iter().enumerate() {
                let row = ((t.y0 + j as isize).clamp(0, h - 1) as usize - self.first) * stride + c * self.width;
                for (i, &kx) in t.wx.iter().enumerate() {
                    sum += ky * kx * data[row + (t.x0 + i as isize).clamp(0, w - 1) as usize];
                }
            }
            sum
        }
    }

    /// DFV CHANGE: the first row held, and the rows.
    pub(super) fn held(&self) -> (usize, &[f32]) {
        (self.first, &self.data[..self.rows * 3 * self.width])
    }

    /// DFV CHANGE: one sample of channel `c` by the bicubic weights in lane `k` of `w`, four
    /// along the row and four down.
    #[inline(always)]
    pub(super) fn sample_4x4<const L: usize>(&self, c: usize, (x0, y0): (isize, isize), w: &[[f32; L]; 8], k: usize) -> f32 {
        self.sample::<4>(c, &Taps { x0, y0, wx: std::array::from_fn(|i| w[i][k]), wy: std::array::from_fn(|i| w[4 + i][k]) })
    }

    /// DFV CHANGE: one sample of channel `c` at an image position by the bicubic filter, its
    /// weights as [`Run::fill`] has them.
    pub(super) fn bicubic(&self, c: usize, [x, y]: [f32; 2]) -> f32 {
        let (x, y) = (x.clamp(-4.0, self.width as f32 + 4.0), y.clamp(-4.0, self.height as f32 + 4.0));
        let (bx, by) = (floor(x), floor(y));
        let w = |f: f32| -> [f32; 4] { std::array::from_fn(|i| ((A[i] * f + B[i]) * f + C[i]) * f + D[i]) };
        let (wx, wy) = (w(x - bx as f32), w(y - by as f32));
        self.sample(c, &Taps::<4> { x0: bx as isize - 1, y0: by as isize - 1, wx, wy })
    }

    #[inline(always)]
    fn at(&self, c: usize, col: usize, row: usize) -> f32 {
        self.data[((row - self.first) * 3 + c) * self.width + col]
    }
}

/// The filter placed at one position.
#[derive(Clone, Copy)]
struct Taps<const N: usize> {
    x0: isize,
    y0: isize,
    wx: [f32; N],
    wy: [f32; N],
}

/// `floor` without a call into the maths library (which `f32::floor` is on x86-64 before
/// SSE4.1), for values far inside the range of `i32`.
#[inline(always)]
fn floor(v: f32) -> i32 {
    let t = v as i32;
    t - i32::from(t as f32 > v)
}

impl<const N: usize> Taps<N> {
    #[inline(always)]
    fn new(win: &Window, [x, y]: [f32; 2], kind: Resampling) -> Self {
        let x = x.clamp(-4.0, win.width as f32 + 4.0);
        let y = y.clamp(-4.0, win.height as f32 + 4.0);
        let (bx, by) = (floor(x), floor(y));
        let (mut wx, mut wy) = ([0f32; 6], [0f32; 6]);
        let (off, _) = weights(kind, x - bx as f32, &mut wx);
        weights(kind, y - by as f32, &mut wy);
        Taps {
            x0: bx as isize + off,
            y0: by as isize + off,
            wx: std::array::from_fn(|i| wx[i]),
            wy: std::array::from_fn(|i| wy[i]),
        }
    }
}

/// Pixels whose positions and weights are computed together.
const RUN: usize = 16;

/// The filters of a run of pixels, computed in loops over the run so that they vectorise.
#[derive(Clone, Copy)]
struct Run<const N: usize> {
    taps: [Taps<N>; RUN],
}

impl<const N: usize> Run<N> {
    fn empty() -> Self {
        Run { taps: [Taps { x0: 0, y0: 0, wx: [0.0; N], wy: [0.0; N] }; RUN] }
    }

    /// The filters at image positions `(u[k], v[k])`.
    #[inline(always)]
    fn fill(&mut self, win: &Window, u: &[f32; RUN], v: &[f32; RUN], kind: Resampling) {
        let (right, bottom) = (win.width as f32 + 4.0, win.height as f32 + 4.0);
        if kind == Resampling::Lanczos3 {
            for (k, t) in self.taps.iter_mut().enumerate() {
                let x = u[k].clamp(-4.0, right);
                let y = v[k].clamp(-4.0, bottom);
                let (bx, by) = (floor(x), floor(y));
                let (mut wx, mut wy) = ([0f32; 6], [0f32; 6]);
                weights(kind, x - bx as f32, &mut wx);
                weights(kind, y - by as f32, &mut wy);
                (t.wx, t.wy) = (std::array::from_fn(|i| wx[i]), std::array::from_fn(|i| wy[i]));
                (t.x0, t.y0) = (bx as isize - 2, by as isize - 2);
            }
            return;
        }
        // Positions and fractions of the whole run, in loops over the pixels (vectorised), then
        // the weights, one tap at a time over the pixels, and last the packing per pixel.
        let (mut bx, mut by) = ([0i32; RUN], [0i32; RUN]);
        let (mut fx, mut fy) = ([0f32; RUN], [0f32; RUN]);
        for k in 0..RUN {
            let (x, y) = (u[k].clamp(-4.0, right), v[k].clamp(-4.0, bottom));
            (bx[k], by[k]) = (floor(x), floor(y));
            (fx[k], fy[k]) = (x - bx[k] as f32, y - by[k] as f32);
        }
        let off: i32 = if kind == Resampling::Bilinear { 0 } else { -1 };
        let (mut wx, mut wy) = ([[0f32; RUN]; 4], [[0f32; RUN]; 4]);
        if kind == Resampling::Bilinear {
            for k in 0..RUN {
                (wx[0][k], wx[1][k], wy[0][k], wy[1][k]) = (1.0 - fx[k], fx[k], 1.0 - fy[k], fy[k]);
            }
        } else {
            const A: [f32; 4] = [-0.5, 1.5, -1.5, 0.5];
            const B: [f32; 4] = [1.0, -2.5, 2.0, -0.5];
            const C: [f32; 4] = [-0.5, 0.0, 0.5, 0.0];
            const D: [f32; 4] = [0.0, 1.0, 0.0, 0.0];
            for i in 0..4 {
                for k in 0..RUN {
                    wx[i][k] = ((A[i] * fx[k] + B[i]) * fx[k] + C[i]) * fx[k] + D[i];
                    wy[i][k] = ((A[i] * fy[k] + B[i]) * fy[k] + C[i]) * fy[k] + D[i];
                }
            }
        }
        for (k, t) in self.taps.iter_mut().enumerate() {
            t.wx = std::array::from_fn(|i| if i < 4 { wx[i][k] } else { 0.0 });
            t.wy = std::array::from_fn(|i| if i < 4 { wy[i][k] } else { 0.0 });
            (t.x0, t.y0) = ((bx[k] + off) as isize, (by[k] + off) as isize);
        }
    }
}

// DFV CHANGE (from here): the usual correction (bicubic, no gains between the camera image and
// the result) a run of pixels at a time: neighbours of the output nearly always sample
// neighbours of the camera image in the same rows, so that the sixteen products of a filter are
// sixteen of whole vectors, not of one pixel. The same operations on every sample in the same
// order as `kernel::sum_4x4`, so the same bits.

/// Pixels summed together.
const LANE: usize = 8;

/// The bicubic weights of a sample at fraction `f`: `((A f + B) f + C) f + D` for each tap.
const A: [f32; 4] = [-0.5, 1.5, -1.5, 0.5];
const B: [f32; 4] = [1.0, -2.5, 2.0, -0.5];
const C: [f32; 4] = [-0.5, 0.0, 0.5, 0.0];
const D: [f32; 4] = [0.0, 1.0, 0.0, 0.0];

/// The bicubic filters of a run, one array per tap.
struct Lanes {
    bx: [i32; RUN],
    by: [i32; RUN],
    wx: [[f32; RUN]; 4],
    wy: [[f32; RUN]; 4],
}

impl Lanes {
    /// The filters at image positions `(u[k], v[k])`, as [`Run::fill`] has them. `WIDE`: the
    /// caller is compiled for AVX2 and the CPU has it.
    #[inline(always)]
    fn new<const WIDE: bool>(win: &Window, u: &[f32; RUN], v: &[f32; RUN]) -> Self {
        #[cfg(target_arch = "x86_64")]
        if WIDE {
            // SAFETY: the CPU supports AVX2 (`WIDE`).
            return unsafe { wide::filters(win, u, v) };
        }
        let (right, bottom) = (win.width as f32 + 4.0, win.height as f32 + 4.0);
        let mut l = Lanes { bx: [0; RUN], by: [0; RUN], wx: [[0.0; RUN]; 4], wy: [[0.0; RUN]; 4] };
        let (mut fx, mut fy) = ([0f32; RUN], [0f32; RUN]);
        for k in 0..RUN {
            let (x, y) = (u[k].max(-4.0).min(right), v[k].max(-4.0).min(bottom));
            (l.bx[k], l.by[k]) = (floor(x), floor(y));
            (fx[k], fy[k]) = (x - l.bx[k] as f32, y - l.by[k] as f32);
        }
        for i in 0..4 {
            for k in 0..RUN {
                l.wx[i][k] = ((A[i] * fx[k] + B[i]) * fx[k] + C[i]) * fx[k] + D[i];
                l.wy[i][k] = ((A[i] * fy[k] + B[i]) * fy[k] + C[i]) * fy[k] + D[i];
            }
        }
        l
    }

    /// Channel `c` at the first `len` positions.
    #[inline(always)]
    fn sample<const WIDE: bool>(&self, win: &Window, c: usize, len: usize, out: &mut [f32; RUN]) {
        let mut k = 0;
        while k < len {
            if k + LANE <= RUN && self.together::<LANE, WIDE>(win, c, k, out) {
                k += LANE;
            } else if k + LANE / 2 <= RUN && self.together::<{ LANE / 2 }, WIDE>(win, c, k, out) {
                k += LANE / 2;
            } else {
                let t = Taps::<4> {
                    x0: self.bx[k] as isize - 1,
                    y0: self.by[k] as isize - 1,
                    wx: std::array::from_fn(|i| self.wx[i][k]),
                    wy: std::array::from_fn(|i| self.wy[i][k]),
                };
                out[k] = win.sample(c, &t);
                k += 1;
            }
        }
    }

    /// Positions `k..k + L` at once, where they are neighbours in the same rows and all
    /// inside the image: whether they are.
    #[inline(always)]
    fn together<const L: usize, const WIDE: bool>(&self, win: &Window, c: usize, k: usize, out: &mut [f32; RUN]) -> bool {
        let (x, y) = (self.bx[k], self.by[k]);
        let mut apart = 0;
        for i in 0..L {
            apart |= (self.bx[k + i] - i as i32) ^ x | self.by[k + i] ^ y;
        }
        let inside = x >= 1 && y >= 1 && x as usize + L + 2 <= win.width && y as usize + 3 <= win.height;
        if apart != 0 || !inside {
            return false;
        }
        let stride = 3 * win.width;
        let start = (y as usize - 1 - win.first) * stride + c * win.width + x as usize - 1;
        #[cfg(target_arch = "x86_64")]
        if WIDE && L == wide::LANE {
            // SAFETY: the CPU supports AVX2 (`WIDE`).
            unsafe { wide::sum(self, &win.data, start, stride, k, out) };
            return true;
        }
        let lanes = |w: &[f32; RUN]| -> [f32; L] { w[k..k + L].try_into().expect("L positions") };
        let wy: [[f32; L]; 4] = std::array::from_fn(|j| lanes(&self.wy[j]));
        let rows: [&[f32]; 4] = std::array::from_fn(|j| &win.data[start + j * stride..][..L + 3]);
        let mut products = [[0f32; L]; 4];
        for i in 0..4 {
            let at: [&[f32; L]; 4] = std::array::from_fn(|j| rows[j][i..i + L].try_into().expect("L samples"));
            let wx = lanes(&self.wx[i]);
            for n in 0..L {
                let column = at[0][n] * wy[0][n] + at[1][n] * wy[1][n] + at[2][n] * wy[2][n] + at[3][n] * wy[3][n];
                products[i][n] = column * wx[n];
            }
        }
        for n in 0..L {
            out[k + n] = (products[0][n] + products[2][n]) + (products[1][n] + products[3][n]);
        }
        true
    }
}

/// [`Lanes`] by AVX2, the same operations in the same order: what the compiler makes of the
/// loops above takes twice as long.
#[cfg(target_arch = "x86_64")]
mod wide {
    use super::{A, B, C, D, Lanes, RUN, Window};
    use std::arch::x86_64::*;

    pub(super) const LANE: usize = 8;
    const _: () = assert!(RUN % LANE == 0);

    /// The whole parts of eight positions, held between -4 and `end`, and their weights.
    #[target_feature(enable = "avx2")]
    #[inline]
    fn weights(at: __m256, end: f32) -> (__m256i, [__m256; 4]) {
        let at = _mm256_min_ps(_mm256_max_ps(at, _mm256_set1_ps(-4.0)), _mm256_set1_ps(end));
        let whole = _mm256_floor_ps(at);
        let f = _mm256_sub_ps(at, whole);
        let mut w = [_mm256_setzero_ps(); 4];
        for (i, w) in w.iter_mut().enumerate() {
            let step = |sum, next| _mm256_add_ps(_mm256_mul_ps(sum, f), _mm256_set1_ps(next));
            *w = step(step(step(_mm256_set1_ps(A[i]), B[i]), C[i]), D[i]);
        }
        (_mm256_cvttps_epi32(whole), w)
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    pub(super) fn filters(win: &Window, u: &[f32; RUN], v: &[f32; RUN]) -> Lanes {
        let mut l = Lanes { bx: [0; RUN], by: [0; RUN], wx: [[0.0; RUN]; 4], wy: [[0.0; RUN]; 4] };
        for k in (0..RUN).step_by(LANE) {
            for (at, size, whole, w) in [(u, win.width, &mut l.bx, &mut l.wx), (v, win.height, &mut l.by, &mut l.wy)] {
                let at: &[f32; LANE] = at[k..k + LANE].try_into().expect("eight");
                let whole: &mut [i32; LANE] = (&mut whole[k..k + LANE]).try_into().expect("eight");
                // SAFETY: eight values each.
                let (b, f) = weights(unsafe { _mm256_loadu_ps(at.as_ptr()) }, size as f32 + 4.0);
                unsafe { _mm256_storeu_si256(whole.as_mut_ptr().cast(), b) };
                for (w, f) in w.iter_mut().zip(f) {
                    let w: &mut [f32; LANE] = (&mut w[k..k + LANE]).try_into().expect("eight");
                    // SAFETY: eight values.
                    unsafe { _mm256_storeu_ps(w.as_mut_ptr(), f) };
                }
            }
        }
        l
    }

    /// The filters `k..k + 8` over the samples from `data[start]` on, one further for each.
    #[target_feature(enable = "avx2")]
    #[inline]
    pub(super) fn sum(l: &Lanes, data: &[f32], start: usize, stride: usize, k: usize, out: &mut [f32; RUN]) {
        assert!(k + LANE <= RUN && start + 3 * stride + LANE + 3 <= data.len());
        // SAFETY: eight values from `k` on, and four rows of eleven samples: asserted above.
        unsafe {
            let load = |w: &[f32; RUN]| _mm256_loadu_ps(w.as_ptr().add(k));
            let wy = [load(&l.wy[0]), load(&l.wy[1]), load(&l.wy[2]), load(&l.wy[3])];
            let mut products = [_mm256_setzero_ps(); 4];
            for i in 0..4 {
                let first = data.as_ptr().add(start + i);
                let mut column = _mm256_mul_ps(_mm256_loadu_ps(first), wy[0]);
                for j in 1..4 {
                    column = _mm256_add_ps(column, _mm256_mul_ps(_mm256_loadu_ps(first.add(j * stride)), wy[j]));
                }
                products[i] = _mm256_mul_ps(column, load(&l.wx[i]));
            }
            let halves = (_mm256_add_ps(products[0], products[2]), _mm256_add_ps(products[1], products[3]));
            _mm256_storeu_ps(out.as_mut_ptr().add(k), _mm256_add_ps(halves.0, halves.1));
        }
    }
}
// DFV CHANGE (to here)

/// Per-thread scratch of [`Stream::row`]: the grid's nodes at the row, each pixel as measured,
/// and the black pixels.
type Scratch<'a> = (&'a mut [Vec<[f32; 2]>; 3], &'a mut Vec<[f32; 3]>, &'a mut Vec<usize>);

/// DFV CHANGE: the room of that, for the rows of one task.
#[derive(Default)]
pub(crate) struct RowRoom {
    nodes: [Vec<[f32; 2]>; 3],
    held: Vec<[f32; 3]>,
    black: Vec<usize>,
    planes: [Vec<f32>; 3],
}

/// What the bands of one correction share.
pub(crate) struct Stream<'a> {
    pub grid: Option<&'a SamplingGrid>,
    pub area: Area,
    pub source_gains: Vec<GainTable>,
    pub destination_gains: Vec<GainTable>,
    pub resampling: Resampling,
    pub black_outside: bool,
    /// Steps on whole rows of the corrected image, before colour.
    pub post: Option<&'a Post<'a>>,
    /// Without aberration the three channels share their positions.
    shared: bool,
    /// DFV CHANGE: the pixels are only moved, as `super::usual` does.
    usual: bool,
}

impl<'a> Stream<'a> {
    pub fn new(
        grid: Option<&'a SamplingGrid>,
        area: Area,
        source_gains: &[Gain<'_>],
        destination_gains: &[Gain<'_>],
        resampling: Resampling,
        black_outside: bool,
        post: Option<&'a Post<'a>>,
    ) -> Self {
        let shared = grid.is_none_or(|g| g.positions[0] == g.positions[1] && g.positions[2] == g.positions[1]);
        let usual = resampling == Resampling::Bicubic
            && source_gains.is_empty()
            && destination_gains.is_empty()
            && post.is_none()
            && area.step == 1.0
            && grid.is_some_and(|g| g.never_minifies(1.0));
        Stream {
            grid,
            area,
            source_gains: source_gains.iter().map(GainTable::new).collect(),
            destination_gains: destination_gains.iter().map(GainTable::new).collect(),
            resampling,
            black_outside,
            post,
            shared,
            usual,
        }
    }

    /// The camera rows `lo..hi` that output rows `j0..j1` read.
    pub fn source_rows(&self, win: &Window, j0: usize, j1: usize) -> (usize, usize) {
        let (mut min, mut max) = (f32::INFINITY, f32::NEG_INFINITY);
        match self.grid {
            None => {
                for j in [j0, j1 - 1] {
                    let y = win.local(self.area.position(0.0, j as f64)[1] as f32);
                    (min, max) = (min.min(y), max.max(y));
                }
            }
            Some(g) => {
                // Positions between nodes are interpolated from them: the nodes around the
                // band bound every position in it.
                let (columns, cell) = (g.columns as usize, g.cell as usize);
                let first = (j0 / cell).min(g.rows as usize - 2);
                let last = ((j1 - 1) / cell + 1).min(g.rows as usize - 1);
                for c in 0..3 {
                    for p in &g.positions[c][first * columns..(last + 1) * columns] {
                        let y = win.local(p[1]);
                        (min, max) = (min.min(y), max.max(y));
                    }
                }
            }
        }
        // Six taps reach three rows beyond a position; the supersampled positions of a
        // shrinking mapping lie a quarter of an output pixel further.
        let clamp = |v: f32| if v.is_finite() { v.clamp(0.0, win.height as f32) } else { 0.0 };
        let lo = (clamp(min) as usize).saturating_sub(5).min(win.height - 1);
        let hi = (clamp(max) as usize + 7).min(win.height).max(lo + 1);
        (lo, hi)
    }

    /// Fill `out` (`area.width` pixels per row, rows `j0..`) with `finish(corrected,
    /// measured)`. Returns the number of pixels the source does not cover.
    #[cfg(test)]
    pub fn render<F>(&self, win: &Window, j0: usize, out: &mut [f32], parallel: bool, finish: &F) -> u64
    where
        F: Finish,
    {
        let outside = AtomicU64::new(0);
        par::for_each_row_chunk(out, self.area.width * 3, 4, parallel, |first, chunk| {
            let mut room = RowRoom::default();
            for (j, row) in chunk.chunks_exact_mut(self.area.width * 3).enumerate() {
                outside.fetch_add(self.render_row(win, j0 + first + j, row, &mut room, finish), Ordering::Relaxed);
            }
        });
        outside.into_inner()
    }

    /// DFV CHANGE: one row of that, row `j` of the area, for who has one at a time.
    pub fn render_row<F>(&self, win: &Window, j: usize, row: &mut [f32], room: &mut RowRoom, finish: &F) -> u64
    where
        F: Finish,
    {
        match self.resampling {
            Resampling::Bilinear => self.row_taps::<2, F>(win, j, row, room, finish),
            Resampling::Bicubic => self.row_taps::<4, F>(win, j, row, room, finish),
            Resampling::Lanczos3 => self.row_taps::<6, F>(win, j, row, room, finish),
        }
    }

    fn row_taps<const N: usize, F>(&self, win: &Window, j: usize, row: &mut [f32], room: &mut RowRoom, finish: &F) -> u64
    where
        F: Finish,
    {
        let RowRoom { nodes, held, black, planes } = room;
        if let Some(g) = self.grid.filter(|_| self.usual && win.width >= 16) {
            let width = self.area.width;
            self.nodes_at(g, j as f32, nodes);
            for p in planes.iter_mut().filter(|p| p.is_empty()) {
                *p = crate::room::zeros(width + super::usual::PAST);
            }
            black.clear();
            let line = super::usual::Line { nodes, shared: self.shared, cell: g.cell as usize };
            super::usual::row(win, &line, width, planes, black);
            black.sort_unstable();
            black.dedup();
            if self.black_outside {
                for p in planes.iter_mut() {
                    black.iter().for_each(|&i| p[i] = 0.0);
                }
            }
            let [r, g, b] = &planes;
            for (((px, r), g), b) in row.chunks_exact_mut(3).zip(&r[..width]).zip(&g[..width]).zip(&b[..width]) {
                (px[0], px[1], px[2]) = (*r, *g, *b);
            }
            finish.moved(row);
            return black.len() as u64;
        }
        #[cfg(target_arch = "x86_64")]
        if crate::own::wide() {
            // SAFETY: the CPU supports AVX2 (checked above).
            return unsafe { self.row_avx2::<N, F>(win, j, row, (nodes, held, black), finish) };
        }
        self.row::<N, F, false>(win, j, row, (nodes, held, black), finish)
    }

    /// [`Stream::row`] compiled for AVX2: the same operations on wider vectors.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn row_avx2<const N: usize, F>(
        &self,
        win: &Window,
        j: usize,
        row: &mut [f32],
        scratch: Scratch<'_>,
        finish: &F,
    ) -> u64
    where
        F: Finish,
    {
        self.row::<N, F, true>(win, j, row, scratch, finish)
    }

    /// The grid's nodes interpolated to row `y`.
    #[inline(always)]
    fn nodes_at(&self, g: &SamplingGrid, y: f32, nodes: &mut [Vec<[f32; 2]>; 3]) {
        let (columns, cell) = (g.columns as usize, g.cell as f32);
        let v = y / cell;
        let line = (v as usize).min(g.rows as usize - 2);
        let f = v - line as f32;
        for (c, out) in nodes.iter_mut().enumerate() {
            let (above, below) = g.positions[c][line * columns..][..2 * columns].split_at(columns);
            out.clear();
            out.extend(above.iter().zip(below).map(|(a, b)| [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]));
        }
    }

    /// One output row. `nodes` is scratch space for the grid's nodes interpolated to it.
    #[inline(always)]
    fn row<const N: usize, F, const WIDE: bool>(
        &self,
        win: &Window,
        j: usize,
        row: &mut [f32],
        (nodes, held, black): Scratch<'_>,
        finish: &F,
    ) -> u64
    where
        F: Finish,
    {
        held.clear();
        black.clear();
        let area = self.area;
        let kind = self.resampling;
        let (wmax, hmax) = (win.width as f32 - 0.5, win.height as f32 - 0.5);
        let y = j as f32;
        if let Some(g) = self.grid {
            self.nodes_at(g, y, nodes);
        }
        let mut missed = 0;
        let channels = if self.shared { 1 } else { 3 };
        let step = win.step as f32;
        let (offset, scale) = ((step - 1.0) * 0.5, 1.0 / step);
        let mut runs: [Run<N>; 3] = [Run::empty(); 3];
        // The cells of the grid are no wider than a run and divide it.
        let spacing = self.grid.map_or(RUN, |g| g.cell as usize);
        debug_assert!(RUN % spacing == 0);
        for (run, out) in row.chunks_mut(RUN * 3).enumerate() {
            let i0 = run * RUN;
            let len = out.len() / 3;
            // Per cell of the grid: does the mapping shrink enough to sample four positions?
            let mut four = [false; RUN];
            if let Some(g) = self.grid {
                for (part, flags) in four.chunks_mut(spacing).enumerate() {
                    flags.fill(g.minifies((i0 + part * spacing) as f32, y, area.step as f32));
                }
            }
            let gains = !self.source_gains.is_empty() || !self.destination_gains.is_empty();
            let destination: [[f32; 2]; RUN] = if gains || self.grid.is_none() {
                std::array::from_fn(|k| area.position((i0 + k) as f64, j as f64).map(|v| v as f32))
            } else {
                [[0.0; 2]; RUN]
            };
            // Source positions per channel in active-area coordinates, and in image ones.
            let mut source = [[[0f32; 2]; RUN]; 3];
            let mut u = [[0f32; RUN]; 3];
            let mut v = [[0f32; RUN]; 3];
            for c in 0..channels {
                match self.grid {
                    Some(g) => {
                        // A run covers one cell of the grid, or several finer ones.
                        let inverse = 1.0 / spacing as f32;
                        for (part, at) in source[c].chunks_mut(spacing).enumerate() {
                            let x0 = i0 + part * spacing;
                            let node = (x0 / spacing).min(g.columns as usize - 2);
                            let (a, b) = (nodes[c][node], nodes[c][node + 1]);
                            // Positions beyond the last cell are extrapolated from it.
                            let first = x0 as f32 - (node * spacing) as f32;
                            for (k, at) in at.iter_mut().enumerate() {
                                let f = (first + k as f32) * inverse;
                                *at = [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f];
                            }
                        }
                    }
                    None => source[c] = destination,
                }
                for k in 0..RUN {
                    u[c][k] = (source[c][k][0] - offset) * scale;
                    v[c][k] = (source[c][k][1] - offset) * scale;
                }
            }
            for c in channels..3 {
                (source[c], u[c], v[c]) = (source[0], u[0], v[0]);
            }
            // DFV CHANGE (from here)
            if N == 4 && kind == Resampling::Bicubic && !gains && self.grid.is_some() && !four.contains(&true) {
                let mut samples = [[0f32; RUN]; 3];
                if self.shared {
                    let lanes = Lanes::new::<WIDE>(win, &u[0], &v[0]);
                    for (c, out) in samples.iter_mut().enumerate() {
                        lanes.sample::<WIDE>(win, c, len, out);
                    }
                } else {
                    for (c, out) in samples.iter_mut().enumerate() {
                        Lanes::new::<WIDE>(win, &u[c], &v[c]).sample::<WIDE>(win, c, len, out);
                    }
                }
                let mut covered = [true; RUN];
                for c in 0..channels {
                    for k in 0..RUN {
                        let (a, b) = (u[c][k], v[c][k]);
                        covered[k] &= (a >= -0.5) & (a <= wmax) & (b >= -0.5) & (b <= hmax);
                    }
                }
                for (k, &covered) in covered[..len].iter().enumerate() {
                    if !covered {
                        missed += 1;
                        if self.black_outside {
                            (samples[0][k], samples[1][k], samples[2][k]) = (0.0, 0.0, 0.0);
                            if self.post.is_some() {
                                black.push(i0 + k);
                            }
                        }
                    }
                }
                let mut pixels = [[0f32; 3]; RUN];
                for (k, p) in pixels.iter_mut().enumerate() {
                    *p = [samples[0][k], samples[1][k], samples[2][k]];
                }
                out.copy_from_slice(&pixels.as_flattened()[..out.len()]);
                held.extend_from_slice(&pixels[..len]);
                continue;
            }
            // DFV CHANGE (to here)
            if self.grid.is_some() && four.contains(&false) {
                for c in 0..channels {
                    runs[c].fill(win, &u[c], &v[c], kind);
                }
            }
            for (k, px) in out.chunks_exact_mut(3).enumerate().take(len) {
                let mut covered = true;
                for c in 0..channels {
                    let (a, b) = (u[c][k], v[c][k]);
                    covered &= a >= -0.5 && a <= wmax && b >= -0.5 && b <= hmax;
                }
                let mut measured: [f32; 3] = match self.grid {
                    None => {
                        // No geometry: the pixel itself.
                        let col = ((u[1][k] + 0.5).max(0.0) as usize).min(win.width - 1);
                        let line = ((v[1][k] + 0.5).max(0.0) as usize).min(win.height - 1);
                        [win.at(0, col, line), win.at(1, col, line), win.at(2, col, line)]
                    }
                    Some(g) if four[k] => std::array::from_fn(|c| {
                        let x = (i0 + k) as f32;
                        let mut sum = 0.0;
                        for (dx, dy) in [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)] {
                            let s = g.source(c, x + dx, y + dy);
                            sum += win.sample(c, &Taps::<N>::new(win, [win.local(s[0]), win.local(s[1])], kind));
                        }
                        sum * 0.25
                    }),
                    Some(_) if self.shared => {
                        let t = &runs[0].taps[k];
                        [win.sample(0, t), win.sample(1, t), win.sample(2, t)]
                    }
                    Some(_) => [
                        win.sample(0, &runs[0].taps[k]),
                        win.sample(1, &runs[1].taps[k]),
                        win.sample(2, &runs[2].taps[k]),
                    ],
                };
                let mut corrected = measured;
                if gains {
                    // Channels at one position share its gain.
                    for g in &self.source_gains {
                        if self.shared {
                            g.apply_pixel(&mut corrected, source[0][k]);
                        } else {
                            for (v, at) in corrected.iter_mut().zip(&source) {
                                *v = g.apply(*v, at[k]);
                            }
                        }
                    }
                    for g in &self.destination_gains {
                        g.apply_pixel(&mut corrected, destination[k]);
                    }
                }
                if !covered {
                    missed += 1;
                    if self.black_outside {
                        (corrected, measured) = ([0.0; 3], [0.0; 3]);
                    }
                }
                px.copy_from_slice(&corrected);
                held.push(measured);
                if self.post.is_some() && !covered && self.black_outside {
                    black.push(i0 + k);
                }
            }
        }
        if let Some(post) = self.post {
            post.apply(j, row);
            for &i in black.iter() {
                row[3 * i..3 * i + 3].fill(0.0);
            }
        }
        finish.row(row, held);
        missed
    }
}

/// [`MINIFICATION`] is what [`SamplingGrid::minifies`] tests: a position further than that from
/// its neighbour is outside the rows [`Stream::source_rows`] reserves for.
const _: () = assert!(MINIFICATION < 4.0);

#[cfg(test)]
mod tests {
    use super::super::engine::{self, Pass, Planes};
    use super::super::model::{ChannelWarp, RadialFn, Warp};
    use super::*;

    fn warp(scale: [f64; 3], r2: f64) -> Warp {
        Warp {
            center: [159.5, 119.5],
            radius: 200.0,
            pixel_aspect: 1.0,
            channels: std::array::from_fn(|c| ChannelWarp::radial(RadialFn::Polynomial(vec![scale[c], 0.0, r2]))),
        }
    }

    /// DFV CHANGE: a run at a time gives the bits of a pixel at a time, with and without AVX2,
    /// inside the image and at its edges, for neighbours that lie together and that don't.
    #[test]
    fn runs_give_the_bits_of_pixels() {
        let (w, h) = (90usize, 50usize);
        let mut win = Window::new(w, h, 1.0);
        let fill = &mut |_: usize, _: usize, out: &mut [f32]| {
            for (i, v) in out.iter_mut().enumerate() {
                *v = ((i as u32).wrapping_mul(2_654_435_761) >> 7) as f32 / 3.0e7 - 0.1;
            }
            Ok(())
        };
        win.cover(0, h, fill).unwrap();
        let mut seed = 7u32;
        let mut next = |span: f32| {
            seed = seed.wrapping_mul(48_271).wrapping_add(11);
            (seed >> 8) as f32 / (1u32 << 24) as f32 * span
        };
        let mut together = 0;
        for n in 0..4000 {
            let (x, y) = (next(w as f32 + 8.0) - 12.0, next(h as f32 + 8.0) - 4.0);
            let (dx, dy, rough) = (0.9 + next(0.2), next(0.1) - 0.05, if n % 4 == 0 { 3.0 } else { 0.0 });
            let u: [f32; RUN] = std::array::from_fn(|k| x + k as f32 * dx + next(rough));
            let v: [f32; RUN] = std::array::from_fn(|k| y + k as f32 * dy + next(rough));
            let mut run = Run::<4>::empty();
            run.fill(&win, &u, &v, Resampling::Bicubic);
            let check = |lanes: Lanes, got: &dyn Fn(&Lanes, usize, usize, &mut [f32; RUN])| {
                for (c, len) in [(0, RUN), (1, RUN), (2, 1 + n % RUN)] {
                    let mut out = [f32::NAN; RUN];
                    got(&lanes, c, len, &mut out);
                    for k in 0..len {
                        assert_eq!(out[k].to_bits(), win.sample(c, &run.taps[k]).to_bits(), "{n}: {c} {k}");
                    }
                }
                let mut out = [0f32; RUN];
                usize::from(lanes.together::<LANE, false>(&win, 0, 0, &mut out))
            };
            together += check(Lanes::new::<false>(&win, &u, &v), &|l, c, len, out| l.sample::<false>(&win, c, len, out));
            #[cfg(target_arch = "x86_64")]
            if std::arch::is_x86_feature_detected!("avx2") {
                check(Lanes::new::<true>(&win, &u, &v), &|l, c, len, out| l.sample::<true>(&win, c, len, out));
            }
        }
        assert!((400..3600).contains(&together), "{together}");
    }

    /// DFV CHANGE: rows of the usual correction have the bits a run at a time gives, in the middle
    /// and at the edges, drawn in and out and turned, with and without AVX2.
    #[test]
    fn usual_rows_have_the_bits_of_runs() {
        let (w, h) = (330usize, 240usize);
        let mut win = Window::new(w, h, 1.0);
        win.cover(0, h, &mut |_: usize, _: usize, out: &mut [f32]| {
            for (i, v) in out.iter_mut().enumerate() {
                *v = ((i as u32).wrapping_mul(2_654_435_761) >> 7) as f32 / 3.0e7 - 0.1;
            }
            Ok(())
        })
        .unwrap();
        let area = Area { x: 0.0, y: 0.0, width: w - 3, height: h, step: 1.0 };
        for (n, model) in [
            warp([1.0; 3], -0.02),
            warp([1.002, 1.0, 0.997], 0.03),
            warp([1.08, 1.083, 1.08], 0.0),
            warp([0.9; 3], 0.05),
        ]
        .iter()
        .enumerate()
        {
            for (cell, black, turn) in [(16, false, 0.0), (8, true, 0.04), (4, false, -0.1)] {
                let mut grid = SamplingGrid::new(Some(model), area, 1.0, 1.0, cell, false);
                for p in grid.positions.iter_mut().flatten() {
                    *p = [p[0] + turn * p[1], p[1] - turn * p[0]];
                }
                let mut stream = Stream::new(Some(&grid), area, &[], &[], Resampling::Bicubic, black, None);
                assert!(stream.usual);
                let mut rows = |usual: bool, j: usize| {
                    stream.usual = usual;
                    let mut row = vec![0f32; area.width * 3];
                    let missed = stream.render_row(&win, j, &mut row, &mut RowRoom::default(), &|a: [f32; 3], b: [f32; 3]| {
                        [a[0], b[1], a[2]]
                    });
                    (missed, row.iter().map(|v| v.to_bits()).collect::<Vec<_>>())
                };
                for j in 0..h {
                    let (want, got) = (rows(false, j), rows(true, j));
                    assert_eq!(want.0, got.0, "{n} {cell}: row {j}");
                    let bad = want.1.iter().zip(&got.1).position(|(a, b)| a != b && (a | b) & !(1 << 31) != 0);
                    assert_eq!(bad, None, "{n} {cell}: row {j}");
                }
            }
        }
    }

    /// The streamed renderer against the whole-image reference, with and without aberration,
    /// for every filter, with a mapping that leaves the source and one that shrinks.
    #[test]
    fn streaming_matches_the_reference() {
        let (w, h) = (320usize, 240usize);
        let rgb: Vec<f32> =
            (0..w * h * 3).map(|i| ((i.wrapping_mul(2_654_435_761) >> 9) % 1000) as f32 / 1000.0).collect();
        let area = Area { x: 0.0, y: 0.0, width: w, height: h, step: 1.0 };
        for model in [warp([1.0; 3], -0.12), warp([1.002, 1.0, 0.997], 0.15), warp([1.6; 3], 0.05)] {
            for kind in [Resampling::Bilinear, Resampling::Bicubic, Resampling::Lanczos3] {
                let grid = SamplingGrid::new(Some(&model), area, 1.0, 1.0, 16, false);
                let pass = Pass {
                    grid: Some(&grid),
                    area,
                    source_gains: &[],
                    destination_gains: &[],
                    resampling: kind,
                    black_outside: false,
                    post: None,
                };
                let mut want = vec![0f32; w * h * 3];
                let src = Planes { rgb: &rgb, width: w, height: h, step: 1.0 };
                let missed = engine::render(src, &pass, &mut want, false, &|c, _| c);
                let stream = Stream::new(Some(&grid), area, &[], &[], kind, false, None);
                let mut win = Window::new(w, h, 1.0);
                let mut developed = 0;
                let mut got = vec![0f32; w * h * 3];
                let mut got_missed = 0;
                for (b, out) in got.chunks_mut(w * 3 * 32).enumerate() {
                    let (j0, j1) = (b * 32, b * 32 + out.len() / (w * 3));
                    let (lo, hi) = stream.source_rows(&win, j0, j1);
                    win.cover(lo, hi, &mut |a, z, out| {
                        developed += z - a;
                        for (row, px) in out.chunks_exact_mut(3 * w).zip(rgb[a * w * 3..z * w * 3].chunks_exact(3 * w))
                        {
                            for x in 0..w {
                                (row[x], row[w + x], row[2 * w + x]) = (px[3 * x], px[3 * x + 1], px[3 * x + 2]);
                            }
                        }
                        Ok(())
                    })
                    .unwrap();
                    got_missed += stream.render(&win, j0, out, true, &|c, _| c);
                }
                assert_eq!(got_missed, missed);
                let worst = want.iter().zip(&got).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                assert!(worst < 2e-6, "{kind:?}: {worst}");
                // A monotonic mapping develops each camera row once.
                assert!(developed <= h + 32, "{developed} rows developed of {h}");
            }
        }
    }
}
