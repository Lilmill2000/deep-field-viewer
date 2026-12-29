//! Half-size copy of 8-bit RGB: each output pixel is the rounded mean of a
//! 2x2 block, `(a + b + c + d + 2) >> 2`. This is the zoom pyramid's inner
//! loop; the app calls it for many bands at once from its own threads.
//!
//! Five versions that give the same bytes: a plain loop (the definition, and
//! the end of every row), one for any x86-64 CPU (SSE2), one for SSE4.1,
//! one for AVX2 and one for 64-bit Arm (NEON, which takes the three colours
//! apart as it loads them). Those for SSE4.1 and AVX2 shuffle each pixel's bytes next to those of
//! its right-hand neighbour, add the pairs into 16-bit lanes (pmaddubsw with
//! ones), add the two rows, round and pack. SSE2 has no byte shuffle: it
//! widens to 16 bits first and brings the neighbours together with whole-
//! register byte shifts.

use crate::cpu::Level;

/// The definition, and the tail of every row in the fast versions.
#[inline(always)]
pub fn half_row_plain(top: &[u8], bottom: &[u8], out: &mut [u8]) {
    for ((o, t), b) in out.chunks_exact_mut(3).zip(top.chunks_exact(6)).zip(bottom.chunks_exact(6)) {
        o[0] = ((t[0] as u16 + t[3] as u16 + b[0] as u16 + b[3] as u16 + 2) >> 2) as u8;
        o[1] = ((t[1] as u16 + t[4] as u16 + b[1] as u16 + b[4] as u16 + 2) >> 2) as u8;
        o[2] = ((t[2] as u16 + t[5] as u16 + b[2] as u16 + b[5] as u16 + 2) >> 2) as u8;
    }
}

/// For CPUs without SSE4.1. Two output pixels a step: 12 bytes of each source
/// row (16 are loaded) make 6 bytes of output (8 are stored), so the loop
/// stops 3 pixels from the end.
#[cfg(target_arch = "x86_64")]
#[inline]
fn half_row_sse2(top: &[u8], bottom: &[u8], out: &mut [u8]) {
    use std::arch::x86_64::*;
    let w = out.len() / 3;
    assert!(top.len() >= 6 * w && bottom.len() >= 6 * w);
    let mut x = 0;
    // SAFETY: SSE2 is part of x86-64. Inside the loop x + 3 <= w, so the 16
    // bytes read at 6 * x end at or before 6 * w (checked above against both
    // rows) and the 8 bytes stored at 3 * x end before 3 * w <= out.len().
    unsafe {
        let zero = _mm_setzero_si128();
        let two = _mm_set1_epi16(2);
        let low3 = _mm_set_epi16(0, 0, 0, 0, 0, -1, -1, -1);
        while x + 3 <= w {
            let t = _mm_loadu_si128(top.as_ptr().add(6 * x) as *const __m128i);
            let b = _mm_loadu_si128(bottom.as_ptr().add(6 * x) as *const __m128i);
            // the two rows added, as 16-bit lanes: bytes 0..8 and 8..16
            let lo = _mm_add_epi16(_mm_unpacklo_epi8(t, zero), _mm_unpacklo_epi8(b, zero));
            let hi = _mm_add_epi16(_mm_unpackhi_epi8(t, zero), _mm_unpackhi_epi8(b, zero));
            // first pixel pair: lanes 0..3 plus lanes 3..6
            let first = _mm_add_epi16(lo, _mm_srli_si128::<6>(lo));
            // second pair: lanes 6..9 plus lanes 9..12
            let mid = _mm_or_si128(_mm_srli_si128::<12>(lo), _mm_slli_si128::<4>(hi));
            let second = _mm_add_epi16(mid, _mm_srli_si128::<6>(mid));
            let first = _mm_srli_epi16::<2>(_mm_add_epi16(first, two));
            let second = _mm_srli_epi16::<2>(_mm_add_epi16(second, two));
            let both = _mm_or_si128(_mm_and_si128(first, low3), _mm_slli_si128::<6>(_mm_and_si128(second, low3)));
            _mm_storel_epi64(out.as_mut_ptr().add(3 * x) as *mut __m128i, _mm_packus_epi16(both, zero));
            x += 2;
        }
    }
    half_row_plain(&top[6 * x..], &bottom[6 * x..], &mut out[3 * x..]);
}

/// Two output pixels a step: 12 bytes of each source row (16 are loaded) make
/// 6 bytes of output (8 are stored), so the loop stops 3 pixels from the end.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1,ssse3")]
unsafe fn half_row_sse41(top: &[u8], bottom: &[u8], out: &mut [u8]) {
    use std::arch::x86_64::*;
    let w = out.len() / 3;
    let pairs = _mm_setr_epi8(0, 3, 1, 4, 2, 5, 6, 9, 7, 10, 8, 11, -1, -1, -1, -1);
    let ones = _mm_set1_epi8(1);
    let two = _mm_set1_epi16(2);
    let mut x = 0;
    while x + 3 <= w {
        let t = _mm_shuffle_epi8(_mm_loadu_si128(top.as_ptr().add(6 * x) as *const __m128i), pairs);
        let b = _mm_shuffle_epi8(_mm_loadu_si128(bottom.as_ptr().add(6 * x) as *const __m128i), pairs);
        let sum = _mm_add_epi16(_mm_maddubs_epi16(t, ones), _mm_maddubs_epi16(b, ones));
        let mean = _mm_srli_epi16(_mm_add_epi16(sum, two), 2);
        _mm_storel_epi64(out.as_mut_ptr().add(3 * x) as *mut __m128i, _mm_packus_epi16(mean, mean));
        x += 2;
    }
    half_row_plain(&top[6 * x..], &bottom[6 * x..], &mut out[3 * x..]);
}

/// Four output pixels a step, two in each half of the register: reads 28
/// bytes of each source row and stores 14, so it stops 5 pixels from the end.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn half_row_avx2(top: &[u8], bottom: &[u8], out: &mut [u8]) {
    use std::arch::x86_64::*;
    let w = out.len() / 3;
    let pairs = _mm256_setr_epi8(
        0, 3, 1, 4, 2, 5, 6, 9, 7, 10, 8, 11, -1, -1, -1, -1, 0, 3, 1, 4, 2, 5, 6, 9, 7, 10, 8, 11, -1, -1, -1, -1,
    );
    let ones = _mm256_set1_epi8(1);
    let two = _mm256_set1_epi16(2);
    #[inline(always)]
    unsafe fn load(p: *const u8) -> __m256i {
        _mm256_inserti128_si256::<1>(
            _mm256_castsi128_si256(_mm_loadu_si128(p as *const __m128i)),
            _mm_loadu_si128(p.add(12) as *const __m128i),
        )
    }
    let mut x = 0;
    while x + 5 <= w {
        let t = _mm256_shuffle_epi8(load(top.as_ptr().add(6 * x)), pairs);
        let b = _mm256_shuffle_epi8(load(bottom.as_ptr().add(6 * x)), pairs);
        let sum = _mm256_add_epi16(_mm256_maddubs_epi16(t, ones), _mm256_maddubs_epi16(b, ones));
        let mean = _mm256_srli_epi16(_mm256_add_epi16(sum, two), 2);
        let bytes = _mm256_packus_epi16(mean, mean);
        let o = out.as_mut_ptr().add(3 * x);
        _mm_storel_epi64(o as *mut __m128i, _mm256_castsi256_si128(bytes));
        _mm_storel_epi64(o.add(6) as *mut __m128i, _mm256_extracti128_si256::<1>(bytes));
        x += 4;
    }
    half_row_plain(&top[6 * x..], &bottom[6 * x..], &mut out[3 * x..]);
}

/// Eight output pixels a step.
#[cfg(target_arch = "aarch64")]
#[inline]
fn half_row_neon(top: &[u8], bottom: &[u8], out: &mut [u8]) {
    use std::arch::aarch64::*;
    let w = out.len() / 3;
    assert!(top.len() >= 6 * w && bottom.len() >= 6 * w);
    let mut x = 0;
    while x + 8 <= w {
        // SAFETY: every 64-bit Arm has NEON. The 48 bytes read at 6 * x end at or
        // before 6 * w (checked above against both rows), and the 24 stored at 3 * x
        // before 3 * w <= out.len().
        unsafe {
            let (t, b) = (vld3q_u8(top.as_ptr().add(6 * x)), vld3q_u8(bottom.as_ptr().add(6 * x)));
            let mean = |t, b| vrshrn_n_u16::<2>(vpadalq_u8(vpaddlq_u8(t), b));
            vst3_u8(out.as_mut_ptr().add(3 * x), uint8x8x3_t(mean(t.0, b.0), mean(t.1, b.1), mean(t.2, b.2)));
        }
        x += 8;
    }
    half_row_plain(&top[6 * x..], &bottom[6 * x..], &mut out[3 * x..]);
}

/// One row with the code for `level`. The caller must not ask for a level
/// the CPU lacks (see cpu::level).
#[inline(always)]
unsafe fn half_row(level: Level, top: &[u8], bottom: &[u8], out: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    match level {
        Level::Avx2 => return half_row_avx2(top, bottom, out),
        Level::Sse41 => return half_row_sse41(top, bottom, out),
        Level::Sse2 => return half_row_sse2(top, bottom, out),
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = level;
    #[cfg(target_arch = "aarch64")]
    half_row_neon(top, bottom, out);
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    half_row_plain(top, bottom, out)
}

/// # Safety
/// `src` must hold `2 * h` rows of `2 * w` pixels, `src_stride` bytes apart;
/// `dst` must have room for `h` rows of `w` pixels, `dst_stride` bytes apart;
/// they must not overlap, and the CPU must support `level`.
pub unsafe fn half_rgb8(level: Level, src: *const u8, src_stride: isize, dst: *mut u8, dst_stride: isize,
                        w: usize, h: usize) {
    for y in 0..h as isize {
        let top = std::slice::from_raw_parts(src.offset(2 * y * src_stride), w * 6);
        let bottom = std::slice::from_raw_parts(src.offset((2 * y + 1) * src_stride), w * 6);
        let out = std::slice::from_raw_parts_mut(dst.offset(y * dst_stride), w * 3);
        half_row(level, top, bottom, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu;

    fn noise(n: usize, seed: u32) -> Vec<u8> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                (s >> 24) as u8
            })
            .collect()
    }

    /// Every level against the definition, for widths on both sides of each
    /// loop's stopping point, with row strides wider than a row and guard
    /// bytes after every output row that must stay untouched.
    #[test]
    fn half_matches_the_definition_at_every_cpu_level() {
        for level in cpu::available() {
            for h in [1usize, 2, 3, 9] {
                for w in (1usize..=40).chain([63, 64, 65, 257]) {
                    for pad in [0usize, 5] {
                        let s_stride = w * 6 + pad;
                        let d_stride = w * 3 + pad;
                        let src = noise(s_stride * h * 2, (w * 31 + h) as u32);
                        let mut out = vec![0xA5u8; d_stride * h];
                        unsafe {
                            half_rgb8(level, src.as_ptr(), s_stride as isize, out.as_mut_ptr(), d_stride as isize, w, h)
                        };
                        for y in 0..h {
                            for x in 0..w {
                                for c in 0..3 {
                                    let at = |yy: usize, xx: usize| src[yy * s_stride + xx * 3 + c] as u32;
                                    let want =
                                        (at(2 * y, 2 * x) + at(2 * y, 2 * x + 1) + at(2 * y + 1, 2 * x) + at(2 * y + 1, 2 * x + 1) + 2) >> 2;
                                    assert_eq!(out[y * d_stride + x * 3 + c] as u32, want, "{level:?} {w}x{h} at {x},{y},{c}");
                                }
                            }
                            assert!(out[y * d_stride + w * 3..(y + 1) * d_stride].iter().all(|&v| v == 0xA5),
                                    "{level:?} {w}x{h}: wrote past the end of row {y}");
                        }
                    }
                }
            }
        }
    }

    /// The extremes of the arithmetic: all 255 must stay 255, and rounding
    /// goes up at exactly one half.
    #[test]
    fn half_rounds_like_the_definition() {
        for level in cpu::available() {
            let w = 23;
            for (a, b, want) in [(255u8, 255u8, 255u8), (0, 0, 0), (1, 0, 1), (0, 1, 1), (255, 254, 255), (3, 0, 2)] {
                let top = vec![a; w * 6];
                let bottom = vec![b; w * 6];
                let mut src = top.clone();
                src.extend_from_slice(&bottom);
                let mut out = vec![0u8; w * 3];
                unsafe { half_rgb8(level, src.as_ptr(), (w * 6) as isize, out.as_mut_ptr(), (w * 3) as isize, w, 1) };
                assert!(out.iter().all(|&v| v == want), "{level:?}: mean of {a},{a},{b},{b}");
            }
        }
    }
}
