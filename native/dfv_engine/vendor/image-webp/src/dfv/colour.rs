//! DFV CHANGE (new file, P6-N3b): a row's fancy upsampling and its colours, 32 pixels at a
//! time with SSSE3 or AVX2 (as the processor has it; with neither, `lossy/yuv.rs`) or NEON:
//! that file's pixels. After libwebp's src/dsp/yuv_sse2.c and yuv_neon.c.
//!
//! A pixel's U is (9a + 3b + 3c + d + 8) >> 4 of the nearest four. With t = 3 * (nearer row)
//! + (the other row) that is (3 * t[i] + t[i - 1] + 8) >> 4 for pixel 2i, and with t[i + 1]
//! for the one after it; beyond the ends of a row its last t goes on.

#![allow(unsafe_code)]

#[cfg(target_arch = "aarch64")]
use std::arch::aarch64::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

/// U and V of the nearer row and of the other one, from the one before the 16 that 32 pixels
/// lie on to the one after them.
type Chroma<'a> = [&'a [u8; 18]; 4];

/// 32 pixels of `N` bytes. A fourth byte becomes 255.
type Block<const N: usize> = unsafe fn(&[u8; 32], Chroma, &mut [u8]);

#[cfg(target_arch = "x86_64")]
pub(super) fn block<const N: usize>() -> Option<Block<N>> {
    let held = super::HELD.load(std::sync::atomic::Ordering::Relaxed);
    if held >= 3 && is_x86_feature_detected!("avx2") {
        Some(avx2::<N>)
    } else if held >= 2 && is_x86_feature_detected!("ssse3") {
        Some(ssse3::<N>)
    } else {
        None
    }
}

#[cfg(target_arch = "aarch64")]
pub(super) fn block<const N: usize>() -> Option<Block<N>> {
    Some(neon::<N>)
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(super) fn block<const N: usize>() -> Option<Block<N>> {
    None
}

/// A row, whose chroma is `[u, v, u of the other row, v of it]`, each at least half its length.
pub(super) fn row<const N: usize>(f: Block<N>, y: &[u8], chroma: [&[u8]; 4], out: &mut [u8]) {
    let cw = y.len().div_ceil(2);
    let chroma = chroma.map(|c| &c[..cw]);
    for (k, (y, out)) in y.chunks(32).zip(out.chunks_mut(32 * N)).enumerate() {
        let at = 16 * k;
        if let (true, Ok(y)) = (at > 0 && at + 17 <= cw, y.try_into()) {
            assert!(out.len() == 32 * N);
            // SAFETY: `block` found what it is made of; `out` holds 32 pixels.
            unsafe { f(y, chroma.map(|c| c[at - 1..at + 17].try_into().unwrap()), out) };
            continue;
        }
        // At the ends: the same on a copy.
        let mut luma = [0; 32];
        luma[..y.len()].copy_from_slice(y);
        let ends = chroma.map(|c| {
            let mut to = [0; 18];
            to.iter_mut().enumerate().for_each(|(i, to)| *to = c[(at + i).saturating_sub(1).min(cw - 1)]);
            to
        });
        let mut pixels = [0; 128];
        // SAFETY: as above.
        unsafe { f(&luma, ends.each_ref(), &mut pixels) };
        out.copy_from_slice(&pixels[..out.len()]);
    }
}

/// Where byte `b` of 16 pixels comes from in its colour's bytes, which are those of the
/// pixels 0, 2, 4, .. and then of 1, 3, 5, ..; 0x80: it isn't of colour `c`.
#[cfg(target_arch = "x86_64")]
const fn places<const N: usize>() -> [[[u8; 16]; 3]; 4] {
    let mut m = [[[0x80; 16]; 3]; 4];
    let mut b = 0;
    while b < 16 * N {
        let (p, c) = (b / N, b % N);
        if c < 3 {
            m[b / 16][c][b % 16] = (p / 2 + 8 * (p % 2)) as u8;
        }
        b += 1;
    }
    m
}

/// `yuv_to_r` and so on, `$one` pixels at once.
#[cfg(target_arch = "x86_64")]
macro_rules! x86 {
    ($name:ident, $feature:literal, $one:literal, $V:ident, $load:ident, $wide:expr, $lanes:expr, $put:expr, $add:ident, $sub:ident, $and:ident,
     $or:ident, $set:ident, $set32:ident, $slli:ident, $srai:ident, $srli:ident, $mulhi:ident, $adds:ident, $subs:ident, $packus:ident, $shuffle:ident) => {
        #[target_feature(enable = $feature)]
        unsafe fn $name<const N: usize>(y: &[u8; 32], [u, v, u2, v2]: Chroma, out: &mut [u8]) {
            debug_assert!(out.len() >= 32 * N);
            // SAFETY: every place lies inside of the arrays, and of `out`'s 32 pixels.
            unsafe {
                for part in 0..32 / $one {
                    let from = part * $one / 2;
                    // U or V of the pixels 0, 2, .. and of 1, 3, .., times 256.
                    let up = |a: &[u8; 18], b: &[u8; 18]| -> [$V; 2] {
                        let wide = |c: &[u8; 18], k: usize| -> $V { $wide(c.as_ptr().add(from + k).cast()) };
                        let t = |k: usize| {
                            let a = wide(a, k);
                            $add($add($add(a, a), a), wide(b, k))
                        };
                        let near = t(1);
                        let near = $add($add($add(near, near), near), $set(8));
                        [t(0), t(2)].map(|far| $slli::<4>($and($add(near, far), $set(!15))))
                    };
                    let (u, v) = (up(u, u2), up(v, v2));
                    let y = $load(y.as_ptr().add(part * $one).cast());
                    let y = [$slli::<8>(y), $and(y, $set(!0xff))];
                    let rgb = [0, 1].map(|k| {
                        let y = $mulhi(y[k], $set(19077));
                        let r = $sub($add(y, $mulhi(v[k], $set(26149))), $set(14234));
                        let g = $sub($add(y, $set(8708)), $add($mulhi(u[k], $set(6419)), $mulhi(v[k], $set(13320))));
                        // (Beyond what a signed number holds.)
                        let b = $subs($adds(y, $mulhi(u[k], $set(33050u16 as i16))), $set(17685));
                        [$srai::<6>(r), $srai::<6>(g), $srli::<6>(b)]
                    });
                    let [r, g, b] = [0, 1, 2].map(|c| $packus(rgb[0][c], rgb[1][c]));
                    for n in 0..N {
                        let [mr, mg, mb] = const { &places::<N>() }[n].map(|m| $lanes(_mm_loadu_si128(m.as_ptr().cast())));
                        let mut x = $or($or($shuffle(r, mr), $shuffle(g, mg)), $shuffle(b, mb));
                        if N == 4 {
                            x = $or(x, $set32(0xff00_0000u32 as i32));
                        }
                        $put(out.as_mut_ptr().add(part * $one * N + 16 * n), x, 16 * N);
                    }
                }
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
x86!(
    ssse3, "ssse3", 16, __m128i, _mm_loadu_si128,
    |p| _mm_unpacklo_epi8(_mm_loadl_epi64(p), _mm_setzero_si128()),
    |m| m,
    |to: *mut u8, x, _| _mm_storeu_si128(to.cast(), x),
    _mm_add_epi16, _mm_sub_epi16, _mm_and_si128, _mm_or_si128, _mm_set1_epi16, _mm_set1_epi32, _mm_slli_epi16, _mm_srai_epi16, _mm_srli_epi16,
    _mm_mulhi_epu16, _mm_adds_epu16, _mm_subs_epu16, _mm_packus_epi16, _mm_shuffle_epi8
);

#[cfg(target_arch = "x86_64")]
x86!(
    avx2, "avx2", 32, __m256i, _mm256_loadu_si256,
    |p| _mm256_cvtepu8_epi16(_mm_loadu_si128(p)),
    |m| _mm256_broadcastsi128_si256(m),
    // (The first half of a vector is of the first 16 pixels, the second one of the others.)
    |to: *mut u8, x, half| {
        _mm_storeu_si128(to.cast(), _mm256_castsi256_si128(x));
        _mm_storeu_si128(to.add(half).cast(), _mm256_extracti128_si256::<1>(x))
    },
    _mm256_add_epi16, _mm256_sub_epi16, _mm256_and_si256, _mm256_or_si256, _mm256_set1_epi16, _mm256_set1_epi32, _mm256_slli_epi16,
    _mm256_srai_epi16, _mm256_srli_epi16, _mm256_mulhi_epu16, _mm256_adds_epu16, _mm256_subs_epu16, _mm256_packus_epi16, _mm256_shuffle_epi8
);

#[cfg(target_arch = "aarch64")]
unsafe fn neon<const N: usize>(y: &[u8; 32], [u, v, u2, v2]: Chroma, out: &mut [u8]) {
    debug_assert!(out.len() >= 32 * N);
    // SAFETY: every aarch64 has NEON; every place lies inside of the arrays, and of `out`'s 32 pixels.
    unsafe {
        for part in 0..2 {
            let from = part * 8;
            // U or V of the pixels 0, 2, .. and of 1, 3, .., times 128.
            let up = |a: &[u8; 18], b: &[u8; 18]| {
                let t = |k: usize| vmlal_u8(vmovl_u8(vld1_u8(b.as_ptr().add(from + k))), vld1_u8(a.as_ptr().add(from + k)), vdup_n_u8(3));
                let near = vmulq_n_u16(t(1), 3);
                [t(0), t(2)].map(|far| vreinterpretq_s16_u16(vshlq_n_u16::<7>(vrshrq_n_u16::<4>(vaddq_u16(near, far)))))
            };
            let (u, v) = (up(u, u2), up(v, v2));
            let y = vld2_u8(y.as_ptr().add(part * 16));
            let y = [y.0, y.1].map(|y| vreinterpretq_s16_u16(vshll_n_u8::<7>(y)));
            // (`vqdmulhq` doubles what it multiplies: so 128 times. 33050 is 32768 and 282.)
            let rgb = [0, 1].map(|k| {
                let y = vqdmulhq_n_s16(y[k], 19077);
                let r = vsubq_s16(vaddq_s16(y, vqdmulhq_n_s16(v[k], 26149)), vdupq_n_s16(14234));
                let g = vsubq_s16(vaddq_s16(y, vdupq_n_s16(8708)), vaddq_s16(vqdmulhq_n_s16(u[k], 6419), vqdmulhq_n_s16(v[k], 13320)));
                let b = vaddq_s16(vsubq_s16(y, vdupq_n_s16(17685)), vqdmulhq_n_s16(u[k], 282));
                [r, g, vqaddq_s16(b, u[k])].map(|c| vqshrun_n_s16::<6>(c))
            });
            let [r, g, b] = [0, 1, 2].map(|c| {
                let z = vzip_u8(rgb[0][c], rgb[1][c]);
                vcombine_u8(z.0, z.1)
            });
            let to = out.as_mut_ptr().add(part * 16 * N);
            if N == 3 {
                vst3q_u8(to, uint8x16x3_t(r, g, b));
            } else {
                vst4q_u8(to, uint8x16x4_t(r, g, b, vdupq_n_u8(255)));
            }
        }
    }
}

/// The first three of every four bytes, for as many pixels as both hold.
pub fn drop_fourth(from: &[u8], to: &mut [u8]) {
    let n = (from.len() / 4).min(to.len() / 3);
    let mut done = 0;
    #[cfg(target_arch = "x86_64")]
    if super::HELD.load(std::sync::atomic::Ordering::Relaxed) >= 2 && is_x86_feature_detected!("ssse3") {
        #[target_feature(enable = "ssse3")]
        unsafe fn four(from: *const u8, to: *mut u8, n: usize) -> usize {
            // SAFETY: 16 bytes at each pixel are inside of what the caller gives, up to n - 5.
            unsafe {
                let m = _mm_setr_epi8(0, 1, 2, 4, 5, 6, 8, 9, 10, 12, 13, 14, -1, -1, -1, -1);
                let mut k = 0;
                while k + 6 <= n {
                    _mm_storeu_si128(to.add(3 * k).cast(), _mm_shuffle_epi8(_mm_loadu_si128(from.add(4 * k).cast()), m));
                    k += 4;
                }
                k
            }
        }
        // SAFETY: the processor has it; both hold n pixels.
        done = unsafe { four(from.as_ptr(), to.as_mut_ptr(), n) };
    }
    #[cfg(target_arch = "aarch64")]
    while done + 16 <= n {
        // SAFETY: every aarch64 has NEON; both hold n pixels.
        unsafe {
            let p = vld4q_u8(from.as_ptr().add(4 * done));
            vst3q_u8(to.as_mut_ptr().add(3 * done), uint8x16x3_t(p.0, p.1, p.2));
        }
        done += 16;
    }
    for (to, from) in to[3 * done..3 * n].chunks_exact_mut(3).zip(from[4 * done..].chunks_exact(4)) {
        to.copy_from_slice(&from[..3]);
    }
}
