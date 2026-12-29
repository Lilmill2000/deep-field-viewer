//! DFV CHANGE (new file, P6-N3b): 16 bytes or 8 numbers of 16 bits at once, by the
//! instructions that every x86-64 (SSE2) and every 64-bit Arm (NEON) has, under one name each.
//! What is made of them (`recon`, `edges`, `undo`) is written once.
//!
//! These functions are safe: the instructions take no pointer, and there is no processor
//! of these two kinds without them.

#![allow(unsafe_code)]

#[cfg(target_arch = "aarch64")]
use std::arch::aarch64::*;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

/// 16 bytes.
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86_64")]
pub(super) struct B(pub(super) __m128i);
/// 8 numbers of 16 bits.
#[derive(Clone, Copy)]
#[cfg(target_arch = "x86_64")]
pub(super) struct H(pub(super) __m128i);

#[derive(Clone, Copy)]
#[cfg(target_arch = "aarch64")]
pub(super) struct B(pub(super) uint8x16_t);
#[derive(Clone, Copy)]
#[cfg(target_arch = "aarch64")]
pub(super) struct H(pub(super) int16x8_t);

/// Functions with a body for each of the two.
macro_rules! both {
    ($($(#[$doc:meta])* fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty { $x86:expr; $arm:expr })*) => {$(
        $(#[$doc])*
        #[inline(always)]
        pub(super) fn $name($($arg: $ty),*) -> $ret {
            // SAFETY: SSE2 and NEON are there (above).
            #[cfg(target_arch = "x86_64")]
            unsafe { $x86 }
            #[cfg(target_arch = "aarch64")]
            unsafe { $arm }
        }
    )*};
}

impl B {
    both! {
        fn load(p: &[u8; 16]) -> B { B(_mm_loadu_si128(p.as_ptr().cast())); B(vld1q_u8(p.as_ptr())) }
        fn put(p: &mut [u8; 16], v: B) -> () { _mm_storeu_si128(p.as_mut_ptr().cast(), v.0); vst1q_u8(p.as_mut_ptr(), v.0) }
        /// The first 8 of `lo`, then of `hi`, each its lowest byte first.
        fn of(lo: u64, hi: u64) -> B { B(_mm_set_epi64x(hi as i64, lo as i64)); B(vreinterpretq_u8_u64(vcombine_u64(vcreate_u64(lo), vcreate_u64(hi)))) }
        fn low(v: B) -> u64 { _mm_cvtsi128_si64(v.0) as u64; vgetq_lane_u64::<0>(vreinterpretq_u64_u8(v.0)) }
        fn high(v: B) -> u64 { _mm_cvtsi128_si64(_mm_unpackhi_epi64(v.0, v.0)) as u64; vgetq_lane_u64::<1>(vreinterpretq_u64_u8(v.0)) }
        fn splat(v: u8) -> B { B(_mm_set1_epi8(v as i8)); B(vdupq_n_u8(v)) }
        fn and(a: B, b: B) -> B { B(_mm_and_si128(a.0, b.0)); B(vandq_u8(a.0, b.0)) }
        /// `a`, where `b` is 0.
        fn without(a: B, b: B) -> B { B(_mm_andnot_si128(b.0, a.0)); B(vbicq_u8(a.0, b.0)) }
        fn xor(a: B, b: B) -> B { B(_mm_xor_si128(a.0, b.0)); B(veorq_u8(a.0, b.0)) }
        fn max(a: B, b: B) -> B { B(_mm_max_epu8(a.0, b.0)); B(vmaxq_u8(a.0, b.0)) }
        /// |a - b|
        fn apart(a: B, b: B) -> B { B(_mm_or_si128(_mm_subs_epu8(a.0, b.0), _mm_subs_epu8(b.0, a.0))); B(vabdq_u8(a.0, b.0)) }
        /// 255 where a <= b.
        fn le(a: B, b: B) -> B { B(_mm_cmpeq_epi8(_mm_subs_epu8(a.0, b.0), _mm_setzero_si128())); B(vcleq_u8(a.0, b.0)) }
        /// a + b, 255 at most.
        fn plus(a: B, b: B) -> B { B(_mm_adds_epu8(a.0, b.0)); B(vqaddq_u8(a.0, b.0)) }
        fn half(a: B) -> B { B(_mm_and_si128(_mm_srli_epi16::<1>(a.0), _mm_set1_epi8(0x7f))); B(vshrq_n_u8::<1>(a.0)) }
        /// (a + b + 1) >> 1
        fn avg(a: B, b: B) -> B { B(_mm_avg_epu8(a.0, b.0)); B(vrhaddq_u8(a.0, b.0)) }
        fn add(a: B, b: B) -> B { B(_mm_add_epi8(a.0, b.0)); B(vaddq_u8(a.0, b.0)) }
        fn sub(a: B, b: B) -> B { B(_mm_sub_epi8(a.0, b.0)); B(vsubq_u8(a.0, b.0)) }
        fn splat32(v: u32) -> B { B(_mm_set1_epi32(v as i32)); B(vreinterpretq_u8_u32(vdupq_n_u32(v))) }
        /// How far the first 4 are apart in all, as one number of 32 bits. (The next 4 are 0.)
        fn apart4(a: B, b: B) -> B { B(_mm_sad_epu8(a.0, b.0)); B(vreinterpretq_u8_u32(vpaddlq_u16(vpaddlq_u8(vabdq_u8(a.0, b.0))))) }
        /// Of numbers of 32 bits, below 2^31: all bits where a > b.
        fn gt32(a: B, b: B) -> B { B(_mm_cmpgt_epi32(a.0, b.0)); B(vreinterpretq_u8_u32(vcgtq_u32(vreinterpretq_u32_u8(a.0), vreinterpretq_u32_u8(b.0)))) }
        /// Numbers of 32 bits, times 65,536; numbers of 16 bits, times 256.
        fn up16(a: B) -> B { B(_mm_slli_epi32::<16>(a.0)); B(vreinterpretq_u8_u32(vshlq_n_u32::<16>(vreinterpretq_u32_u8(a.0)))) }
        fn up8(a: B) -> B { B(_mm_slli_epi16::<8>(a.0)); B(vreinterpretq_u8_u16(vshlq_n_u16::<8>(vreinterpretq_u16_u8(a.0)))) }
        /// Of signed bytes: a + b, held to -128..=127.
        fn adds(a: B, b: B) -> B { B(_mm_adds_epi8(a.0, b.0)); B(vreinterpretq_u8_s8(vqaddq_s8(vreinterpretq_s8_u8(a.0), vreinterpretq_s8_u8(b.0)))) }
        /// a - b, as `adds`.
        fn subs(a: B, b: B) -> B { B(_mm_subs_epi8(a.0, b.0)); B(vreinterpretq_u8_s8(vqsubq_s8(vreinterpretq_s8_u8(a.0), vreinterpretq_s8_u8(b.0)))) }
        /// Of signed bytes: a >> 3.
        fn eighth(a: B) -> B {
            {
                let (l, h) = (_mm_unpacklo_epi8(a.0, a.0), _mm_unpackhi_epi8(a.0, a.0));
                B(_mm_packs_epi16(_mm_srai_epi16::<11>(l), _mm_srai_epi16::<11>(h)))
            };
            B(vreinterpretq_u8_s8(vshrq_n_s8::<3>(vreinterpretq_s8_u8(a.0))))
        }
        /// Signed bytes as numbers of 16 bits: the first 8.
        fn wide_lo(a: B) -> H { H(_mm_srai_epi16::<8>(_mm_unpacklo_epi8(a.0, a.0))); H(vmovl_s8(vget_low_s8(vreinterpretq_s8_u8(a.0)))) }
        /// The last 8.
        fn wide_hi(a: B) -> H { H(_mm_srai_epi16::<8>(_mm_unpackhi_epi8(a.0, a.0))); H(vmovl_high_s8(vreinterpretq_s8_u8(a.0))) }
        /// Bytes as they are (0 to 255): the first 8.
        fn up_lo(a: B) -> H { H(_mm_unpacklo_epi8(a.0, _mm_setzero_si128())); H(vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(a.0)))) }
        fn up_hi(a: B) -> H { H(_mm_unpackhi_epi8(a.0, _mm_setzero_si128())); H(vreinterpretq_s16_u16(vmovl_high_u8(a.0))) }
        /// The first halves of a and b, by turns: bytes, then pairs, fours, eights.
        fn lo8(a: B, b: B) -> B { B(_mm_unpacklo_epi8(a.0, b.0)); B(vzip1q_u8(a.0, b.0)) }
        fn hi8(a: B, b: B) -> B { B(_mm_unpackhi_epi8(a.0, b.0)); B(vzip2q_u8(a.0, b.0)) }
        fn lo16(a: B, b: B) -> B { B(_mm_unpacklo_epi16(a.0, b.0)); B(vreinterpretq_u8_u16(vzip1q_u16(vreinterpretq_u16_u8(a.0), vreinterpretq_u16_u8(b.0)))) }
        fn hi16(a: B, b: B) -> B { B(_mm_unpackhi_epi16(a.0, b.0)); B(vreinterpretq_u8_u16(vzip2q_u16(vreinterpretq_u16_u8(a.0), vreinterpretq_u16_u8(b.0)))) }
        fn lo32(a: B, b: B) -> B { B(_mm_unpacklo_epi32(a.0, b.0)); B(vreinterpretq_u8_u32(vzip1q_u32(vreinterpretq_u32_u8(a.0), vreinterpretq_u32_u8(b.0)))) }
        fn hi32(a: B, b: B) -> B { B(_mm_unpackhi_epi32(a.0, b.0)); B(vreinterpretq_u8_u32(vzip2q_u32(vreinterpretq_u32_u8(a.0), vreinterpretq_u32_u8(b.0)))) }
        fn lo64(a: B, b: B) -> B { B(_mm_unpacklo_epi64(a.0, b.0)); B(vreinterpretq_u8_u64(vzip1q_u64(vreinterpretq_u64_u8(a.0), vreinterpretq_u64_u8(b.0)))) }
        fn hi64(a: B, b: B) -> B { B(_mm_unpackhi_epi64(a.0, b.0)); B(vreinterpretq_u8_u64(vzip2q_u64(vreinterpretq_u64_u8(a.0), vreinterpretq_u64_u8(b.0)))) }
    }

    /// The same bits as numbers.
    #[inline(always)]
    pub(super) fn numbers(a: B) -> H {
        #[cfg(target_arch = "x86_64")]
        return H(a.0);
        #[cfg(target_arch = "aarch64")]
        // SAFETY: NEON is there (above).
        return H(unsafe { vreinterpretq_s16_u8(a.0) });
    }

    /// 255 where a > b.
    #[inline(always)]
    pub(super) fn gt(a: B, b: B) -> B {
        B::xor(B::le(a, b), B::splat(255))
    }
}

impl H {
    /// The same bits as bytes.
    #[inline(always)]
    pub(super) fn bytes(a: H) -> B {
        #[cfg(target_arch = "x86_64")]
        return B(a.0);
        #[cfg(target_arch = "aarch64")]
        // SAFETY: NEON is there (above).
        return B(unsafe { vreinterpretq_u8_s16(a.0) });
    }

    both! {
        fn load(p: &[i16; 8]) -> H { H(_mm_loadu_si128(p.as_ptr().cast())); H(vld1q_s16(p.as_ptr())) }
        /// The first 4 of `lo`, then of `hi`, each its lowest 16 bits first.
        fn of(lo: u64, hi: u64) -> H { H(_mm_set_epi64x(hi as i64, lo as i64)); H(vreinterpretq_s16_u64(vcombine_u64(vcreate_u64(lo), vcreate_u64(hi)))) }
        fn splat(v: i16) -> H { H(_mm_set1_epi16(v)); H(vdupq_n_s16(v)) }
        fn add(a: H, b: H) -> H { H(_mm_add_epi16(a.0, b.0)); H(vaddq_s16(a.0, b.0)) }
        fn sub(a: H, b: H) -> H { H(_mm_sub_epi16(a.0, b.0)); H(vsubq_s16(a.0, b.0)) }
        /// a >> 7, and by 3.
        fn shr7(a: H) -> H { H(_mm_srai_epi16::<7>(a.0)); H(vshrq_n_s16::<7>(a.0)) }
        fn shr3(a: H) -> H { H(_mm_srai_epi16::<3>(a.0)); H(vshrq_n_s16::<3>(a.0)) }
        /// a * 9 (what fits).
        fn nine(a: H) -> H { H(_mm_add_epi16(_mm_slli_epi16::<3>(a.0), a.0)); H(vaddq_s16(vshlq_n_s16::<3>(a.0), a.0)) }
        /// `super::mul1`: a + (a * 20091 >> 16).
        fn mul1(a: H) -> H { H(_mm_add_epi16(_mm_mulhi_epi16(a.0, _mm_set1_epi16(20091)), a.0)); H(vsraq_n_s16::<1>(a.0, vqdmulhq_n_s16(a.0, 20091))) }
        /// `super::mul2`: a * 35468 >> 16.
        fn mul2(a: H) -> H { H(_mm_add_epi16(_mm_mulhi_epi16(a.0, _mm_set1_epi16((35468i32 - 65536) as i16)), a.0)); H(vqdmulhq_n_s16(a.0, 17734)) }
        /// a * b >> 16, of a b of -16,384 to 16,383.
        fn mulhi(a: H, b: H) -> H { H(_mm_mulhi_epi16(a.0, b.0)); H(vshrq_n_s16::<1>(vqdmulhq_s16(a.0, b.0))) }
        /// Two as signed bytes, held to those.
        fn pack(a: H, b: H) -> B { B(_mm_packs_epi16(a.0, b.0)); B(vreinterpretq_u8_s8(vqmovn_high_s16(vqmovn_s16(a.0), b.0))) }
        /// Two as bytes, held to 0..=255.
        fn packu(a: H, b: H) -> B { B(_mm_packus_epi16(a.0, b.0)); B(vqmovun_high_s16(vqmovun_s16(a.0), b.0)) }
        fn lo16(a: H, b: H) -> H { H(_mm_unpacklo_epi16(a.0, b.0)); H(vzip1q_s16(a.0, b.0)) }
        fn hi16(a: H, b: H) -> H { H(_mm_unpackhi_epi16(a.0, b.0)); H(vzip2q_s16(a.0, b.0)) }
        fn lo32(a: H, b: H) -> H { H(_mm_unpacklo_epi32(a.0, b.0)); H(vreinterpretq_s16_s32(vzip1q_s32(vreinterpretq_s32_s16(a.0), vreinterpretq_s32_s16(b.0)))) }
        fn hi32(a: H, b: H) -> H { H(_mm_unpackhi_epi32(a.0, b.0)); H(vreinterpretq_s16_s32(vzip2q_s32(vreinterpretq_s32_s16(a.0), vreinterpretq_s32_s16(b.0)))) }
        fn lo64(a: H, b: H) -> H { H(_mm_unpacklo_epi64(a.0, b.0)); H(vreinterpretq_s16_s64(vzip1q_s64(vreinterpretq_s64_s16(a.0), vreinterpretq_s64_s16(b.0)))) }
        fn hi64(a: H, b: H) -> H { H(_mm_unpackhi_epi64(a.0, b.0)); H(vreinterpretq_s16_s64(vzip2q_s64(vreinterpretq_s64_s16(a.0), vreinterpretq_s64_s16(b.0)))) }
    }
}
