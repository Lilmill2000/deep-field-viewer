//! The kernels that ring (Lanczos3, Catmull-Rom, Mitchell), shrinking 8-bit
//! pixels outside linear light, in whole numbers with AVX2: the common case
//! of an export. Exact in the sense that matters (see the top of resize.rs):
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
//! the kernels that do not ring, every CPU without AVX2, and windows whose
//! weights could leave the i16 range (none of the three kernels has any).

use super::{tiles, wide_tile, Job, Strided, Tile, Windows};
use crate::cpu::Level;
use crate::pool::{self, Hooks};
use crate::NoMemory;
use fast_image_resize::pixels::U8x3;
use std::arch::x86_64::*;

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
        Ok(IntWindows { spans, pairs, most_gain })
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
        && job.level == Level::Avx2
        && std::is_x86_feature_detected!("avx2")
        && (1.0..=MOST_SHRINK).contains(&sx)
        && (1.0..=MOST_SHRINK).contains(&sy)
}

/// Are the windows' sums sure to stay in range? Down the columns a sum is
/// level x 64 in i16: 255 x 64 x gain must stay under 32767. Along the rows
/// the i32 sums then have room to spare.
pub(super) fn fits(across: &IntWindows, down: &IntWindows) -> bool {
    down.most_gain * 255.0 * 64.0 + 1.0 < 32767.0 && across.most_gain < 3.9
}

/// One output tile.
///
/// # Safety
/// AVX2 is there; the windows lie inside the source and the tile inside the output.
#[target_feature(enable = "avx2")]
unsafe fn tile_avx2(src: &Strided<U8x3>, dst: &Strided<U8x3>, across: &IntWindows, down: &IntWindows, reach: (u32, u32),
                    t: &Tile, line: &mut [i16], rows: &mut Vec<(*const u8, *const u8)>) {
    let (c0, c1) = reach;
    let wide = (c1 - c0) as usize * 3;
    debug_assert!(line.len() >= wide + 8);
    let zero = _mm256_setzero_si256();
    let half = _mm256_set1_epi32(128);
    for y in t.y0..t.y1 {
        let (first, n_taps, pw) = down.of(y);
        rows.clear();
        for k in 0..pw.len() as u32 {
            let a = first + 2 * k;
            // An odd last tap is paired with itself, at weight 0.
            let b = if 2 * k + 1 < n_taps { a + 1 } else { a };
            rows.push((src.row_ptr(a).add(c0 as usize * 3) as *const u8, src.row_ptr(b).add(c0 as usize * 3) as *const u8));
        }
        // Down the columns: 32 samples at a time, then one at a time.
        let out = line.as_mut_ptr();
        let mut x = 0usize;
        while x + 32 <= wide {
            let (mut a0, mut a1, mut a2, mut a3) = (zero, zero, zero, zero);
            for (k, &(pa, pb)) in rows.iter().enumerate() {
                let w = _mm256_set1_epi32(pw[k]);
                let a = _mm256_loadu_si256(pa.add(x) as *const __m256i);
                let b = _mm256_loadu_si256(pb.add(x) as *const __m256i);
                let lo = _mm256_unpacklo_epi8(a, b);
                let hi = _mm256_unpackhi_epi8(a, b);
                a0 = _mm256_add_epi32(a0, _mm256_madd_epi16(_mm256_unpacklo_epi8(lo, zero), w));
                a1 = _mm256_add_epi32(a1, _mm256_madd_epi16(_mm256_unpackhi_epi8(lo, zero), w));
                a2 = _mm256_add_epi32(a2, _mm256_madd_epi16(_mm256_unpacklo_epi8(hi, zero), w));
                a3 = _mm256_add_epi32(a3, _mm256_madd_epi16(_mm256_unpackhi_epi8(hi, zero), w));
            }
            // Q14 x level -> level x 64, rounded (the sums are in range: see `fits`).
            let r = |v| _mm256_srai_epi32(_mm256_add_epi32(v, half), 8);
            let p01 = _mm256_packs_epi32(r(a0), r(a1));
            let p23 = _mm256_packs_epi32(r(a2), r(a3));
            _mm256_storeu_si256(out.add(x) as *mut __m256i, _mm256_permute2x128_si256(p01, p23, 0x20));
            _mm256_storeu_si256(out.add(x + 16) as *mut __m256i, _mm256_permute2x128_si256(p01, p23, 0x31));
            x += 32;
        }
        while x < wide {
            let mut acc = 0i32;
            for (k, &(pa, pb)) in rows.iter().enumerate() {
                let wa = pw[k] as i16 as i32;
                let wb = (pw[k] >> 16) as i16 as i32;
                acc += wa * *pa.add(x) as i32 + wb * *pb.add(x) as i32;
            }
            *out.add(x) = ((acc + 128) >> 8) as i16;
            x += 1;
        }
        // Along the row: two pixels' worth of taps per multiply-add, four lanes
        // a pixel (the fourth is not a colour), rounded and clipped once.
        let d = dst.row_ptr(y).add(t.x0 as usize * 3);
        let round = _mm_set1_epi32(1 << 19);
        let lp = line.as_ptr();
        for ox in t.x0..t.x1 {
            let (first, n_taps, pw) = across.of(ox);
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
            let o = d.add((ox - t.x0) as usize * 3);
            *o = px as u8;
            *o.add(1) = (px >> 8) as u8;
            *o.add(2) = (px >> 16) as u8;
        }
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
    pool::for_each(job.threads, tiles.len(), hooks, (0.0, 100.0), init, |sc, i| {
        let t = &tiles[i];
        let reach = fa.reach(t.x0, t.x1);
        // Eight to spare: the pass along the rows reads four samples where a pixel has three.
        let need = (reach.1 - reach.0) as usize * 3 + 8;
        crate::grow(&mut sc.0, need).map_err(super::no_memory)?;
        sc.1.try_reserve(64).map_err(super::no_memory)?;
        // SAFETY: AVX2 was checked by `takes`; the windows lie inside the
        // source (Windows::new keeps them there) and the tile inside the output.
        unsafe { tile_avx2(&src, &dst, across, down, reach, t, &mut sc.0[..need], &mut sc.1) };
        Ok(())
    })
}
