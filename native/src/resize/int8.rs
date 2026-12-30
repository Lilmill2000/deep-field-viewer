//! The kernels that ring (Lanczos3, Catmull-Rom, Mitchell), shrinking 8-bit
//! pixels outside linear light, in whole numbers with AVX2, SSE4.1 or NEON: the
//! common case of an export. Exact in the sense that matters (see the top of resize.rs):
//! nothing is clipped between the passes.
//!
//! Down the columns, u8 levels times Q14 weights are summed exactly in i32
//! (pmaddwd on pairs of rows) and kept as level x 64 in i16, signed, so what
//! the first pass under- and overshoots survives. Along the rows, those i16
//! times Q14 weights are summed in i32, then rounded and clipped once, at the
//! very end. Against a float64 reference it is within 0.52 of a level, and it
//! differs from the single-precision path in about 0.02% of samples, by one
//! level. Measured against the float path, best of 7 back to back: 1.13 to
//! 2.36 times as fast at 28 threads (10800 x 7200 to 8640 x 5760, 5400 x 3600
//! and 3600 x 2400; 6000 x 4000 to 1920 x 1280; 24000 x 16000 to 3000 x
//! 2000), 1.33 to 1.77 at 8 threads, 1.53 to 1.88 on one.
//!
//! Each output row reads its own window of source rows, so the work grows
//! with the shrink faster than the float path's (which adds each source row
//! into every output row it reaches): above an 8x shrink the float path is
//! the faster, and it takes those. It also takes enlargements, linear light,
//! the kernels that do not ring, every x64 CPU without SSE4.1, and windows whose
//! weights could leave the i16 range (none of the three kernels has any).
//!
//! Without AVX2 it is the same sums sixteen samples at a time instead of 32
//! (P6-R5z), so the pixels don't depend on the CPU. 6000 x 4000 to 3000 x
//! 2000, one thread of a 9950X3D: 39 ms without AVX2 (69 in single
//! precision), 35 with it. At half the width all outputs have the same
//! weights, and eight at a time are made of planes, one for each colour
//! (`halved`: the same sums again).
//!
//! On Arm it is NEON, which every such CPU has, and again the same sums (P6-R5n):
//! half to two thirds of the instructions of the float path, which was taken there
//! before. So the pixels are those of x64 now, too.

use super::{tiles, wide_tile, Job, Strided, Tile, Windows};
use crate::cpu::Level;
use crate::pool::{self, Hooks};
use crate::NoMemory;
use fast_image_resize::pixels::U8x3;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(target_arch = "aarch64")]
use neon::{along, halved};

/// Most shrink (source pixels per output pixel, on either axis) taken here.
pub(super) const MOST_SHRINK: f64 = 8.0;

/// Each output sample's window in Q14 weights that add up to exactly 16384,
/// two to an i32 (the low half the first).
pub(super) struct IntWindows {
    /// (first source sample, samples, pairs, where its pairs start)
    spans: Vec<(u32, u32, u32, usize)>,
    pairs: Vec<i32>,
    /// The most any window's weights add up to, as |weight| / 16384.
    most_gain: f64,
    /// Outputs from .. to whose windows have the same weights, an even number of them, and lie
    /// two samples apart: of a picture made half as wide all but those at its edges.
    halves: (u32, u32),
}

impl IntWindows {
    pub(super) fn new(w: &Windows) -> Result<IntWindows, NoMemory> {
        let mut spans = Vec::new();
        spans.try_reserve_exact(w.spans.len()).map_err(|_| NoMemory)?;
        let mut pairs = Vec::new();
        pairs.try_reserve_exact(w.weights.len() / 2 + w.spans.len()).map_err(|_| NoMemory)?;
        let mut q: Vec<i32> = Vec::new();
        let mut most_gain = 0f64;
        for &(first, n, at) in &w.spans {
            let ws = &w.weights[at..at + n as usize];
            q.clear();
            q.try_reserve(ws.len()).map_err(|_| NoMemory)?;
            q.extend(ws.iter().map(|v| (*v as f64 * 16384.0).round() as i32));
            // The weights add up to exactly one: what rounding left over goes to the biggest.
            let sum: i32 = q.iter().sum();
            let big = (0..q.len()).max_by_key(|&i| q[i]).unwrap_or(0);
            q[big] += 16384 - sum;
            let gain = q.iter().map(|v| v.unsigned_abs() as f64).sum::<f64>() / 16384.0;
            most_gain = most_gain.max(if q.iter().all(|v| (-32768..=32767).contains(v)) { gain } else { f64::INFINITY });
            spans.push((first, n, n.div_ceil(2), pairs.len()));
            for c in q.chunks(2) {
                let a = c[0] as i16 as u16 as u32;
                let b = if c.len() > 1 { c[1] as i16 as u16 as u32 } else { 0 };
                pairs.push((a | (b << 16)) as i32);
            }
        }
        let mut w = IntWindows { spans, pairs, most_gain, halves: (0, 0) };
        let (all, mid) = (w.spans.len() as u32, w.spans.len() as u32 / 2);
        if all > 0 && w.of(mid).1 % 2 == 0 {
            let alike = |i: u32| {
                let ((first, n, pairs), (at, taps, like)) = (w.of(i), w.of(mid));
                first as i64 - at as i64 == 2 * (i as i64 - mid as i64) && n == taps && pairs == like
            };
            let from = (0..mid).rev().take_while(|&i| alike(i)).last().unwrap_or(mid);
            w.halves = (from, (mid..all).take_while(|&i| alike(i)).last().map_or(mid, |i| i + 1));
        }
        Ok(w)
    }

    #[inline(always)]
    fn of(&self, i: u32) -> (u32, u32, &[i32]) {
        let (first, n, np, at) = self.spans[i as usize];
        (first, n, &self.pairs[at..at + np as usize])
    }
}

/// May this resize be done here? (`sx`, `sy`: source pixels per output pixel.)
pub(super) fn takes(job: &Job, ringing: bool, sx: f64, sy: f64) -> bool {
    ringing
        && !job.linear
        && (job.level != Level::Sse2 || cfg!(target_arch = "aarch64")) // (what x64 without SSE4.1 is, and an Arm CPU called)
        && (1.0..=MOST_SHRINK).contains(&sx)
        && (1.0..=MOST_SHRINK).contains(&sy)
}

/// Are the windows' sums sure to stay in range? Down the columns a sum is
/// level x 64 in i16: 255 x 64 x gain must stay under 32767. Along the rows
/// the i32 sums then have room to spare.
pub(super) fn fits(across: &IntWindows, down: &IntWindows) -> bool {
    down.most_gain * 255.0 * 64.0 + 1.0 < 32767.0 && across.most_gain < 3.9
}

/// What a tile is made with.
struct Tiled<'a> {
    src: &'a Strided<U8x3>,
    dst: &'a Strided<U8x3>,
    across: &'a IntWindows,
    down: &'a IntWindows,
}

/// One output tile.
///
/// # Safety
/// The CPU has what `WIDE` (AVX2; the caller is compiled for it) says; the windows lie
/// inside the source and the tile inside the output.
#[inline(always)]
unsafe fn tile<const WIDE: bool>(with: &Tiled, reach: (u32, u32), t: &Tile, line: &mut [i16], rows: &mut Vec<(*const u8, *const u8)>) {
    let (c0, c1) = reach;
    let wide = (c1 - c0) as usize * 3;
    let (line, planes) = line.split_at_mut(wide + PAST);
    // The outputs made many at a time, and those before and after them.
    let (from, to) = (with.across.halves.0.clamp(t.x0, t.x1), with.across.halves.1.clamp(t.x0, t.x1));
    let to = if planes.is_empty() || to <= from { from } else { from + (to - from) / 8 * 8 };
    for y in t.y0..t.y1 {
        let (first, n_taps, pw) = with.down.of(y);
        rows.clear();
        for k in 0..pw.len() as u32 {
            let a = first + 2 * k;
            // An odd last tap is paired with itself, at weight 0.
            let b = if 2 * k + 1 < n_taps { a + 1 } else { a };
            rows.push((with.src.row_ptr(a).add(c0 as usize * 3) as *const u8, with.src.row_ptr(b).add(c0 as usize * 3) as *const u8));
        }
        // Down the columns: 32 or 16 samples at a time, then one at a time.
        let out = line.as_mut_ptr();
        #[cfg(target_arch = "x86_64")]
        let mut x = if WIDE { columns_avx2(rows, pw, out, wide) } else { columns_sse2(rows, pw, out, wide) };
        #[cfg(target_arch = "aarch64")]
        let mut x = neon::columns(rows, pw, out, wide);
        while x < wide {
            let mut acc = 0i32;
            for (&(pa, pb), w) in rows.iter().zip(pw) {
                acc += *w as i16 as i32 * *pa.add(x) as i32 + (*w >> 16) as i16 as i32 * *pb.add(x) as i32;
            }
            *out.add(x) = ((acc + 128) >> 8) as i16;
            x += 1;
        }
        along(with, c0, y, line, (t.x0, from));
        if from < to {
            halved::<WIDE>(with, c0, y, line, planes, (from, to));
        }
        along(with, c0, y, line, (to, t.x1));
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn tile_sse41(with: &Tiled, reach: (u32, u32), t: &Tile, line: &mut [i16], rows: &mut Vec<(*const u8, *const u8)>) {
    tile::<false>(with, reach, t, line, rows)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tile_avx2(with: &Tiled, reach: (u32, u32), t: &Tile, line: &mut [i16], rows: &mut Vec<(*const u8, *const u8)>) {
    tile::<true>(with, reach, t, line, rows)
}

/// The sums down the columns of `rows`, pairs of source rows with the weights `pw`, for the
/// first samples of `wide`: how many there are of them. Q14 x level becomes level x 64,
/// rounded (the sums are in range: see `fits`).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn columns_avx2(rows: &[(*const u8, *const u8)], pw: &[i32], out: *mut i16, wide: usize) -> usize {
    let (zero, half) = (_mm256_setzero_si256(), _mm256_set1_epi32(128));
    let mut x = 0;
    while x + 32 <= wide {
        let mut sums = [zero; 4];
        for (&(pa, pb), w) in rows.iter().zip(pw) {
            let w = _mm256_set1_epi32(*w);
            let a = _mm256_loadu_si256(pa.add(x) as *const __m256i);
            let b = _mm256_loadu_si256(pb.add(x) as *const __m256i);
            let (lo, hi) = (_mm256_unpacklo_epi8(a, b), _mm256_unpackhi_epi8(a, b));
            sums[0] = _mm256_add_epi32(sums[0], _mm256_madd_epi16(_mm256_unpacklo_epi8(lo, zero), w));
            sums[1] = _mm256_add_epi32(sums[1], _mm256_madd_epi16(_mm256_unpackhi_epi8(lo, zero), w));
            sums[2] = _mm256_add_epi32(sums[2], _mm256_madd_epi16(_mm256_unpacklo_epi8(hi, zero), w));
            sums[3] = _mm256_add_epi32(sums[3], _mm256_madd_epi16(_mm256_unpackhi_epi8(hi, zero), w));
        }
        let r = |v| _mm256_srai_epi32(_mm256_add_epi32(v, half), 8);
        let p01 = _mm256_packs_epi32(r(sums[0]), r(sums[1]));
        let p23 = _mm256_packs_epi32(r(sums[2]), r(sums[3]));
        _mm256_storeu_si256(out.add(x) as *mut __m256i, _mm256_permute2x128_si256(p01, p23, 0x20));
        _mm256_storeu_si256(out.add(x + 16) as *mut __m256i, _mm256_permute2x128_si256(p01, p23, 0x31));
        x += 32;
    }
    x
}

/// `columns_avx2` with what every x64 CPU has.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn columns_sse2(rows: &[(*const u8, *const u8)], pw: &[i32], out: *mut i16, wide: usize) -> usize {
    let (zero, half) = (_mm_setzero_si128(), _mm_set1_epi32(128));
    let mut x = 0;
    while x + 16 <= wide {
        let mut sums = [zero; 4];
        for (&(pa, pb), w) in rows.iter().zip(pw) {
            let w = _mm_set1_epi32(*w);
            let a = _mm_loadu_si128(pa.add(x) as *const __m128i);
            let b = _mm_loadu_si128(pb.add(x) as *const __m128i);
            let (lo, hi) = (_mm_unpacklo_epi8(a, b), _mm_unpackhi_epi8(a, b));
            sums[0] = _mm_add_epi32(sums[0], _mm_madd_epi16(_mm_unpacklo_epi8(lo, zero), w));
            sums[1] = _mm_add_epi32(sums[1], _mm_madd_epi16(_mm_unpackhi_epi8(lo, zero), w));
            sums[2] = _mm_add_epi32(sums[2], _mm_madd_epi16(_mm_unpacklo_epi8(hi, zero), w));
            sums[3] = _mm_add_epi32(sums[3], _mm_madd_epi16(_mm_unpackhi_epi8(hi, zero), w));
        }
        let r = |v| _mm_srai_epi32(_mm_add_epi32(v, half), 8);
        _mm_storeu_si128(out.add(x) as *mut __m128i, _mm_packs_epi32(r(sums[0]), r(sums[1])));
        _mm_storeu_si128(out.add(x + 8) as *mut __m128i, _mm_packs_epi32(r(sums[2]), r(sums[3])));
        x += 16;
    }
    x
}

/// Samples to spare after a row's sums: the pass along the rows reads up to a vector past them.
const PAST: usize = 32;

/// Outputs `span` of row `y`, whole eights of `IntWindows::halves`, as `along` makes them: with
/// each colour in a plane of its own, two neighbours are the two halves of a lane, and so are the
/// next two those of the next lane, which is the next output's.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
#[inline]
unsafe fn halved<const WIDE: bool>(with: &Tiled, c0: u32, y: u32, line: &[i16], planes: &mut [i16], span: (u32, u32)) {
    let (first, n_taps, pw) = with.across.of(span.0);
    let wide = (span.1 - span.0) as usize * 2 + n_taps as usize; // (source pixels)
    let room = planes.len() / 3;
    assert!(room >= wide + 16 && line.len() >= ((first - c0) as usize + wide) * 3 + 24);
    let from = line.as_ptr().add((first - c0) as usize * 3);
    let to = planes.as_mut_ptr();
    // Eight pixels in three registers to eight of each colour.
    let at = |v: [i8; 8]| -> __m128i {
        let mut m = [-1i8; 16];
        for (i, &k) in v.iter().enumerate().filter(|(_, k)| **k >= 0) {
            (m[2 * i], m[2 * i + 1]) = (2 * k, 2 * k + 1);
        }
        _mm_loadu_si128(m.as_ptr() as *const __m128i)
    };
    const N: i8 = -1;
    let pick = [
        [at([0, 3, 6, N, N, N, N, N]), at([N, N, N, 1, 4, 7, N, N]), at([N, N, N, N, N, N, 2, 5])],
        [at([1, 4, 7, N, N, N, N, N]), at([N, N, N, 2, 5, N, N, N]), at([N, N, N, N, N, 0, 3, 6])],
        [at([2, 5, N, N, N, N, N, N]), at([N, N, 0, 3, 6, N, N, N]), at([N, N, N, N, N, 1, 4, 7])],
    ];
    let mut x = 0;
    while x < wide {
        let v = [0, 8, 16].map(|k| from.add(3 * x + k) as *const __m128i);
        let v = [_mm_loadu_si128(v[0]), _mm_loadu_si128(v[1]), _mm_loadu_si128(v[2])];
        for (c, m) in pick.iter().enumerate() {
            let p = _mm_or_si128(_mm_or_si128(_mm_shuffle_epi8(v[0], m[0]), _mm_shuffle_epi8(v[1], m[1])), _mm_shuffle_epi8(v[2], m[2]));
            _mm_storeu_si128(to.add(c * room + x) as *mut __m128i, p);
        }
        x += 8;
    }
    let mut d = with.dst.row_ptr(y).add(span.0 as usize * 3) as *mut u8;
    // Eight of red and then green, and of blue, to 24 bytes.
    let bytes = |v: [i8; 16]| _mm_loadu_si128(v.as_ptr() as *const __m128i);
    let (rg0, b0) = (bytes([0, 8, N, 1, 9, N, 2, 10, N, 3, 11, N, 4, 12, N, 5]), bytes([N, N, 0, N, N, 1, N, N, 2, N, N, 3, N, N, 4, N]));
    let (rg1, b1) = (bytes([13, N, 6, 14, N, 7, 15, N, N, N, N, N, N, N, N, N]), bytes([N, 5, N, N, 6, N, N, 7, N, N, N, N, N, N, N, N]));
    for o in (0..(span.1 - span.0) as usize).step_by(8) {
        let mut sums = [_mm_setzero_si128(); 3];
        for (c, s) in sums.iter_mut().enumerate() {
            let p = to.add(c * room + 2 * o) as *const i16;
            *s = if WIDE { eight_avx2(p, pw) } else { eight_sse2(p, pw) };
        }
        let (rg, b) = (_mm_packus_epi16(sums[0], sums[1]), _mm_packus_epi16(sums[2], sums[2]));
        _mm_storeu_si128(d as *mut __m128i, _mm_or_si128(_mm_shuffle_epi8(rg, rg0), _mm_shuffle_epi8(b, b0)));
        _mm_storel_epi64(d.add(16) as *mut __m128i, _mm_or_si128(_mm_shuffle_epi8(rg, rg1), _mm_shuffle_epi8(b, b1)));
        d = d.add(24);
    }
}

/// Eight outputs of one colour: the sums of the windows from `p` on, each two samples further.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn eight_sse2(p: *const i16, pw: &[i32]) -> __m128i {
    let round = _mm_set1_epi32(1 << 19);
    let (mut a, mut b) = (round, round);
    for (k, w) in pw.iter().enumerate() {
        let w = _mm_set1_epi32(*w);
        a = _mm_add_epi32(a, _mm_madd_epi16(_mm_loadu_si128(p.add(2 * k) as *const __m128i), w));
        b = _mm_add_epi32(b, _mm_madd_epi16(_mm_loadu_si128(p.add(2 * k + 8) as *const __m128i), w));
    }
    _mm_packs_epi32(_mm_srai_epi32(a, 20), _mm_srai_epi32(b, 20))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
unsafe fn eight_avx2(p: *const i16, pw: &[i32]) -> __m128i {
    let mut a = _mm256_set1_epi32(1 << 19);
    for (k, w) in pw.iter().enumerate() {
        a = _mm256_add_epi32(a, _mm256_madd_epi16(_mm256_loadu_si256(p.add(2 * k) as *const __m256i), _mm256_set1_epi32(*w)));
    }
    let a = _mm256_srai_epi32(a, 20);
    _mm_packs_epi32(_mm256_castsi256_si128(a), _mm256_extracti128_si256(a, 1))
}

/// Outputs `span` of the tile's row `y` from its sums in `line`, whose first is column `c0`'s: two
/// pixels' worth of taps per multiply-add, four lanes a pixel (the fourth is not a colour),
/// rounded and clipped once.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn along(with: &Tiled, c0: u32, y: u32, line: &[i16], span: (u32, u32)) {
    let d = with.dst.row_ptr(y);
    let round = _mm_set1_epi32(1 << 19);
    let lp = line.as_ptr();
    for ox in span.0..span.1 {
        let (first, n_taps, pw) = with.across.of(ox);
        let mut p = lp.add((first - c0) as usize * 3);
        let (mut s0, mut s1) = (_mm_setzero_si128(), _mm_setzero_si128());
        let full = (n_taps / 2) as usize;
        let mut k = 0;
        while k + 2 <= full {
            let q0 = _mm_unpacklo_epi16(_mm_loadl_epi64(p as *const __m128i), _mm_loadl_epi64(p.add(3) as *const __m128i));
            let q1 = _mm_unpacklo_epi16(_mm_loadl_epi64(p.add(6) as *const __m128i), _mm_loadl_epi64(p.add(9) as *const __m128i));
            s0 = _mm_add_epi32(s0, _mm_madd_epi16(q0, _mm_set1_epi32(pw[k])));
            s1 = _mm_add_epi32(s1, _mm_madd_epi16(q1, _mm_set1_epi32(pw[k + 1])));
            p = p.add(12);
            k += 2;
        }
        if k < full {
            let q0 = _mm_unpacklo_epi16(_mm_loadl_epi64(p as *const __m128i), _mm_loadl_epi64(p.add(3) as *const __m128i));
            s0 = _mm_add_epi32(s0, _mm_madd_epi16(q0, _mm_set1_epi32(pw[k])));
            p = p.add(6);
            k += 1;
        }
        if n_taps & 1 == 1 {
            let q0 = _mm_unpacklo_epi16(_mm_loadl_epi64(p as *const __m128i), _mm_setzero_si128());
            s1 = _mm_add_epi32(s1, _mm_madd_epi16(q0, _mm_set1_epi32(pw[k])));
        }
        let v = _mm_srai_epi32(_mm_add_epi32(_mm_add_epi32(s0, s1), round), 20);
        let b = _mm_packus_epi16(_mm_packs_epi32(v, v), v);
        let px = _mm_cvtsi128_si32(b) as u32;
        let o = d.add(ox as usize * 3);
        *o = px as u8;
        *o.add(1) = (px >> 8) as u8;
        *o.add(2) = (px >> 16) as u8;
    }
}

/// Resize with the windows given (made by the caller from the crop box).
/// The result does not depend on the tile size.
#[allow(clippy::too_many_arguments)]
pub(super) fn resize(src: Strided<U8x3>, dst: Strided<U8x3>, rows: (u32, u32), fa: &Windows, across: &IntWindows, down: &IntWindows,
                     sx: f64, support: f64, job: &Job, hooks: &Hooks) -> Result<(), pool::Stop> {
    let picked = wide_tile(sx, support);
    let tile_w = if job.tile.0 == 0 { picked.0 } else { job.tile.0 };
    let tile_h = if job.tile.1 == 0 { picked.1.max(64) } else { job.tile.1 };
    let tiles = tiles(dst.w, rows, tile_w, tile_h);
    struct Scratch(Vec<i16>, Vec<(*const u8, *const u8)>);
    let init = || Scratch(Vec::new(), Vec::new());
    let with = Tiled { src: &src, dst: &dst, across, down };
    #[cfg(target_arch = "x86_64")]
    let avx2 = job.level == Level::Avx2 && std::is_x86_feature_detected!("avx2");
    pool::for_each(job.threads, tiles.len(), hooks, (0.0, 100.0), init, |sc, i| {
        let t = &tiles[i];
        let reach = fa.reach(t.x0, t.x1);
        let wide = (reach.1 - reach.0) as usize;
        // (The planes, where there is a use for them.)
        let halves = across.halves.1 - across.halves.0 >= 8;
        let need = wide * 3 + PAST + if halves { (wide + 32) * 3 } else { 0 };
        crate::grow(&mut sc.0, need).map_err(super::no_memory)?;
        sc.1.try_reserve(64).map_err(super::no_memory)?;
        let line = &mut sc.0[..need];
        // SAFETY: AVX2 or SSE4.1 (`takes`) is there, or NEON; the windows lie inside the source
        // (Windows::new keeps them there) and the tile inside the output.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            if avx2 { tile_avx2(&with, reach, t, line, &mut sc.1) } else { tile_sse41(&with, reach, t, line, &mut sc.1) }
        };
        #[cfg(target_arch = "aarch64")]
        unsafe {
            tile::<false>(&with, reach, t, line, &mut sc.1)
        };
        Ok(())
    })
}
