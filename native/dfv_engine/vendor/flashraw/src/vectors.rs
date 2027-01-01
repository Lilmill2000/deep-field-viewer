//! DFV CHANGE (new file, P6-R5z): the vectors that the slowest loops of a develop are written in
//! (`ahd::rows`, `lens::usual`): AVX2 and SSE2 on x86-64, NEON on aarch64, plain arrays elsewhere.
//! One IEEE operation a lane each, so all give the same bits. A closure inside a function compiled
//! for AVX2 is itself not: the loops have none.

/// `N` lanes of `f32`, and as many of whole numbers, in which a comparison is -1 or 0.
///
/// # Safety
/// Every method: the CPU has the type's instructions; the pointers have `N` values.
pub(crate) trait Lanes: Copy {
    const N: usize;
    type Whole: Copy;
    unsafe fn splat(v: f32) -> Self;
    unsafe fn load(p: *const f32) -> Self;
    unsafe fn store(self, p: *mut f32);
    unsafe fn add(self, o: Self) -> Self;
    unsafe fn sub(self, o: Self) -> Self;
    unsafe fn mul(self, o: Self) -> Self;
    unsafe fn div(self, o: Self) -> Self;
    unsafe fn min(self, o: Self) -> Self;
    unsafe fn max(self, o: Self) -> Self;
    unsafe fn sqrt(self) -> Self;
    unsafe fn abs(self) -> Self;
    unsafe fn le(self, o: Self) -> Self::Whole;
    unsafe fn lt(self, o: Self) -> Self::Whole;
    /// Without its fraction (of what fits).
    unsafe fn cut(self) -> Self::Whole;
    /// `yes` where `at` is -1, `no` where it is 0.
    unsafe fn pick(at: Self::Whole, yes: Self, no: Self) -> Self;
    unsafe fn whole(p: *const i32) -> Self::Whole;
    unsafe fn put(v: Self::Whole, p: *mut i32);
    unsafe fn both(a: Self::Whole, b: Self::Whole) -> Self::Whole;
    unsafe fn plus(a: Self::Whole, b: Self::Whole) -> Self::Whole;
    unsafe fn float(v: Self::Whole) -> Self;
    unsafe fn same(a: Self::Whole, b: Self::Whole) -> Self::Whole;
    unsafe fn spread(v: i32) -> Self::Whole;
    unsafe fn first(v: Self::Whole) -> i32;
    /// Bit `i`: whether lane `i` of a comparison holds.
    unsafe fn bits(v: Self::Whole) -> u32;
}

/// The portable form.
#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[derive(Clone, Copy)]
pub(crate) struct Plain([f32; 4]);

#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
macro_rules! each {
    (|$i:ident| $e:expr) => {
        [{ let $i = 0usize; $e }, { let $i = 1usize; $e }, { let $i = 2usize; $e }, { let $i = 3usize; $e }]
    };
}

#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[rustfmt::skip]
#[allow(clippy::missing_safety_doc)]
impl Lanes for Plain {
    const N: usize = 4;
    type Whole = [i32; 4];
    #[inline(always)]
    unsafe fn splat(v: f32) -> Self { Plain([v; 4]) }
    #[inline(always)]
    unsafe fn load(p: *const f32) -> Self { Plain(unsafe { p.cast::<[f32; 4]>().read_unaligned() }) }
    #[inline(always)]
    unsafe fn store(self, p: *mut f32) { unsafe { p.cast::<[f32; 4]>().write_unaligned(self.0) } }
    #[inline(always)]
    unsafe fn add(self, o: Self) -> Self { Plain(each!(|i| self.0[i] + o.0[i])) }
    #[inline(always)]
    unsafe fn sub(self, o: Self) -> Self { Plain(each!(|i| self.0[i] - o.0[i])) }
    #[inline(always)]
    unsafe fn mul(self, o: Self) -> Self { Plain(each!(|i| self.0[i] * o.0[i])) }
    #[inline(always)]
    unsafe fn div(self, o: Self) -> Self { Plain(each!(|i| self.0[i] / o.0[i])) }
    #[inline(always)]
    unsafe fn min(self, o: Self) -> Self { Plain(each!(|i| if self.0[i] < o.0[i] { self.0[i] } else { o.0[i] })) }
    #[inline(always)]
    unsafe fn max(self, o: Self) -> Self { Plain(each!(|i| if self.0[i] > o.0[i] { self.0[i] } else { o.0[i] })) }
    #[inline(always)]
    unsafe fn sqrt(self) -> Self { Plain(each!(|i| self.0[i].sqrt())) }
    #[inline(always)]
    unsafe fn abs(self) -> Self { Plain(each!(|i| self.0[i].abs())) }
    #[inline(always)]
    unsafe fn le(self, o: Self) -> [i32; 4] { each!(|i| -i32::from(self.0[i] <= o.0[i])) }
    #[inline(always)]
    unsafe fn pick(at: [i32; 4], yes: Self, no: Self) -> Self { Plain(each!(|i| if at[i] != 0 { yes.0[i] } else { no.0[i] })) }
    #[inline(always)]
    unsafe fn whole(p: *const i32) -> [i32; 4] { unsafe { p.cast::<[i32; 4]>().read_unaligned() } }
    #[inline(always)]
    unsafe fn put(v: [i32; 4], p: *mut i32) { unsafe { p.cast::<[i32; 4]>().write_unaligned(v) } }
    #[inline(always)]
    unsafe fn both(a: [i32; 4], b: [i32; 4]) -> [i32; 4] { each!(|i| a[i] & b[i]) }
    #[inline(always)]
    unsafe fn plus(a: [i32; 4], b: [i32; 4]) -> [i32; 4] { each!(|i| a[i] + b[i]) }
    #[inline(always)]
    unsafe fn float(v: [i32; 4]) -> Self { Plain(each!(|i| v[i] as f32)) }
    #[inline(always)]
    unsafe fn lt(self, o: Self) -> [i32; 4] { each!(|i| -i32::from(self.0[i] < o.0[i])) }
    #[inline(always)]
    unsafe fn cut(self) -> [i32; 4] { each!(|i| self.0[i] as i32) }
    #[inline(always)]
    unsafe fn same(a: [i32; 4], b: [i32; 4]) -> [i32; 4] { each!(|i| -i32::from(a[i] == b[i])) }
    #[inline(always)]
    unsafe fn spread(v: i32) -> [i32; 4] { [v; 4] }
    #[inline(always)]
    unsafe fn first(v: [i32; 4]) -> i32 { v[0] }
    #[inline(always)]
    unsafe fn bits(v: [i32; 4]) -> u32 { (v[0] & 1 | v[1] & 2 | v[2] & 4 | v[3] & 8) as u32 }
}

#[cfg(target_arch = "x86_64")]
pub(crate) use x86::{Sse2, Wide};

#[cfg(target_arch = "x86_64")]
#[rustfmt::skip]
#[allow(clippy::missing_safety_doc)]
mod x86 {
    use super::Lanes;
    use std::arch::x86_64::*;

    /// Four lanes, which every x86-64 has.
    #[derive(Clone, Copy)]
    pub(crate) struct Sse2(__m128);

    // SAFETY (every method): as the trait says.
    impl Lanes for Sse2 {
        const N: usize = 4;
        type Whole = __m128i;
        #[inline(always)]
        unsafe fn splat(v: f32) -> Self { unsafe { Sse2(_mm_set1_ps(v)) } }
        #[inline(always)]
        unsafe fn load(p: *const f32) -> Self { unsafe { Sse2(_mm_loadu_ps(p)) } }
        #[inline(always)]
        unsafe fn store(self, p: *mut f32) { unsafe { _mm_storeu_ps(p, self.0) } }
        #[inline(always)]
        unsafe fn add(self, o: Self) -> Self { unsafe { Sse2(_mm_add_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn sub(self, o: Self) -> Self { unsafe { Sse2(_mm_sub_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn mul(self, o: Self) -> Self { unsafe { Sse2(_mm_mul_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn div(self, o: Self) -> Self { unsafe { Sse2(_mm_div_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn min(self, o: Self) -> Self { unsafe { Sse2(_mm_min_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn max(self, o: Self) -> Self { unsafe { Sse2(_mm_max_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn sqrt(self) -> Self { unsafe { Sse2(_mm_sqrt_ps(self.0)) } }
        #[inline(always)]
        unsafe fn abs(self) -> Self { unsafe { Sse2(_mm_andnot_ps(_mm_set1_ps(-0.0), self.0)) } }
        #[inline(always)]
        unsafe fn le(self, o: Self) -> __m128i { unsafe { _mm_castps_si128(_mm_cmple_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn pick(at: __m128i, yes: Self, no: Self) -> Self {
            unsafe {
                let at = _mm_castsi128_ps(at);
                Sse2(_mm_or_ps(_mm_and_ps(at, yes.0), _mm_andnot_ps(at, no.0)))
            }
        }
        #[inline(always)]
        unsafe fn whole(p: *const i32) -> __m128i { unsafe { _mm_loadu_si128(p.cast()) } }
        #[inline(always)]
        unsafe fn put(v: __m128i, p: *mut i32) { unsafe { _mm_storeu_si128(p.cast(), v) } }
        #[inline(always)]
        unsafe fn both(a: __m128i, b: __m128i) -> __m128i { unsafe { _mm_and_si128(a, b) } }
        #[inline(always)]
        unsafe fn plus(a: __m128i, b: __m128i) -> __m128i { unsafe { _mm_add_epi32(a, b) } }
        #[inline(always)]
        unsafe fn float(v: __m128i) -> Self { unsafe { Sse2(_mm_cvtepi32_ps(v)) } }
        #[inline(always)]
        unsafe fn lt(self, o: Self) -> __m128i { unsafe { _mm_castps_si128(_mm_cmplt_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn cut(self) -> __m128i { unsafe { _mm_cvttps_epi32(self.0) } }
        #[inline(always)]
        unsafe fn same(a: __m128i, b: __m128i) -> __m128i { unsafe { _mm_cmpeq_epi32(a, b) } }
        #[inline(always)]
        unsafe fn spread(v: i32) -> __m128i { unsafe { _mm_set1_epi32(v) } }
        #[inline(always)]
        unsafe fn first(v: __m128i) -> i32 { unsafe { _mm_cvtsi128_si32(v) } }
        #[inline(always)]
        unsafe fn bits(v: __m128i) -> u32 { unsafe { _mm_movemask_ps(_mm_castsi128_ps(v)) as u32 } }
    }

    /// Eight lanes, on a CPU with AVX2: only used inside functions compiled for it.
    #[derive(Clone, Copy)]
    pub(crate) struct Wide(__m256);

    // SAFETY (every method): as the trait says.
    impl Lanes for Wide {
        const N: usize = 8;
        type Whole = __m256i;
        #[inline(always)]
        unsafe fn splat(v: f32) -> Self { unsafe { Wide(_mm256_set1_ps(v)) } }
        #[inline(always)]
        unsafe fn load(p: *const f32) -> Self { unsafe { Wide(_mm256_loadu_ps(p)) } }
        #[inline(always)]
        unsafe fn store(self, p: *mut f32) { unsafe { _mm256_storeu_ps(p, self.0) } }
        #[inline(always)]
        unsafe fn add(self, o: Self) -> Self { unsafe { Wide(_mm256_add_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn sub(self, o: Self) -> Self { unsafe { Wide(_mm256_sub_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn mul(self, o: Self) -> Self { unsafe { Wide(_mm256_mul_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn div(self, o: Self) -> Self { unsafe { Wide(_mm256_div_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn min(self, o: Self) -> Self { unsafe { Wide(_mm256_min_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn max(self, o: Self) -> Self { unsafe { Wide(_mm256_max_ps(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn sqrt(self) -> Self { unsafe { Wide(_mm256_sqrt_ps(self.0)) } }
        #[inline(always)]
        unsafe fn abs(self) -> Self { unsafe { Wide(_mm256_andnot_ps(_mm256_set1_ps(-0.0), self.0)) } }
        #[inline(always)]
        unsafe fn le(self, o: Self) -> __m256i { unsafe { _mm256_castps_si256(_mm256_cmp_ps::<_CMP_LE_OQ>(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn pick(at: __m256i, yes: Self, no: Self) -> Self {
            unsafe { Wide(_mm256_blendv_ps(no.0, yes.0, _mm256_castsi256_ps(at))) }
        }
        #[inline(always)]
        unsafe fn whole(p: *const i32) -> __m256i { unsafe { _mm256_loadu_si256(p.cast()) } }
        #[inline(always)]
        unsafe fn put(v: __m256i, p: *mut i32) { unsafe { _mm256_storeu_si256(p.cast(), v) } }
        #[inline(always)]
        unsafe fn both(a: __m256i, b: __m256i) -> __m256i { unsafe { _mm256_and_si256(a, b) } }
        #[inline(always)]
        unsafe fn plus(a: __m256i, b: __m256i) -> __m256i { unsafe { _mm256_add_epi32(a, b) } }
        #[inline(always)]
        unsafe fn float(v: __m256i) -> Self { unsafe { Wide(_mm256_cvtepi32_ps(v)) } }
        #[inline(always)]
        unsafe fn lt(self, o: Self) -> __m256i { unsafe { _mm256_castps_si256(_mm256_cmp_ps::<_CMP_LT_OQ>(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn cut(self) -> __m256i { unsafe { _mm256_cvttps_epi32(self.0) } }
        #[inline(always)]
        unsafe fn same(a: __m256i, b: __m256i) -> __m256i { unsafe { _mm256_cmpeq_epi32(a, b) } }
        #[inline(always)]
        unsafe fn spread(v: i32) -> __m256i { unsafe { _mm256_set1_epi32(v) } }
        #[inline(always)]
        unsafe fn first(v: __m256i) -> i32 { unsafe { _mm256_extract_epi32::<0>(v) } }
        #[inline(always)]
        unsafe fn bits(v: __m256i) -> u32 { unsafe { _mm256_movemask_ps(_mm256_castsi256_ps(v)) as u32 } }
    }
}

#[cfg(target_arch = "aarch64")]
pub(crate) use arm::Neon;

#[cfg(target_arch = "aarch64")]
#[rustfmt::skip]
#[allow(clippy::missing_safety_doc)]
mod arm {
    use super::Lanes;
    use std::arch::aarch64::*;

    /// Four lanes, which every aarch64 has.
    #[derive(Clone, Copy)]
    pub(crate) struct Neon(float32x4_t);

    // SAFETY (every method): as the trait says.
    impl Lanes for Neon {
        const N: usize = 4;
        type Whole = int32x4_t;
        #[inline(always)]
        unsafe fn splat(v: f32) -> Self { unsafe { Neon(vdupq_n_f32(v)) } }
        #[inline(always)]
        unsafe fn load(p: *const f32) -> Self { unsafe { Neon(vld1q_f32(p)) } }
        #[inline(always)]
        unsafe fn store(self, p: *mut f32) { unsafe { vst1q_f32(p, self.0) } }
        #[inline(always)]
        unsafe fn add(self, o: Self) -> Self { unsafe { Neon(vaddq_f32(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn sub(self, o: Self) -> Self { unsafe { Neon(vsubq_f32(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn mul(self, o: Self) -> Self { unsafe { Neon(vmulq_f32(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn div(self, o: Self) -> Self { unsafe { Neon(vdivq_f32(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn min(self, o: Self) -> Self { unsafe { Neon(vminq_f32(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn max(self, o: Self) -> Self { unsafe { Neon(vmaxq_f32(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn sqrt(self) -> Self { unsafe { Neon(vsqrtq_f32(self.0)) } }
        #[inline(always)]
        unsafe fn abs(self) -> Self { unsafe { Neon(vabsq_f32(self.0)) } }
        #[inline(always)]
        unsafe fn le(self, o: Self) -> int32x4_t { unsafe { vreinterpretq_s32_u32(vcleq_f32(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn pick(at: int32x4_t, yes: Self, no: Self) -> Self {
            unsafe { Neon(vbslq_f32(vreinterpretq_u32_s32(at), yes.0, no.0)) }
        }
        #[inline(always)]
        unsafe fn whole(p: *const i32) -> int32x4_t { unsafe { vld1q_s32(p) } }
        #[inline(always)]
        unsafe fn put(v: int32x4_t, p: *mut i32) { unsafe { vst1q_s32(p, v) } }
        #[inline(always)]
        unsafe fn both(a: int32x4_t, b: int32x4_t) -> int32x4_t { unsafe { vandq_s32(a, b) } }
        #[inline(always)]
        unsafe fn plus(a: int32x4_t, b: int32x4_t) -> int32x4_t { unsafe { vaddq_s32(a, b) } }
        #[inline(always)]
        unsafe fn float(v: int32x4_t) -> Self { unsafe { Neon(vcvtq_f32_s32(v)) } }
        #[inline(always)]
        unsafe fn lt(self, o: Self) -> int32x4_t { unsafe { vreinterpretq_s32_u32(vcltq_f32(self.0, o.0)) } }
        #[inline(always)]
        unsafe fn cut(self) -> int32x4_t { unsafe { vcvtq_s32_f32(self.0) } }
        #[inline(always)]
        unsafe fn same(a: int32x4_t, b: int32x4_t) -> int32x4_t { unsafe { vreinterpretq_s32_u32(vceqq_s32(a, b)) } }
        #[inline(always)]
        unsafe fn spread(v: i32) -> int32x4_t { unsafe { vdupq_n_s32(v) } }
        #[inline(always)]
        unsafe fn first(v: int32x4_t) -> i32 { unsafe { vgetq_lane_s32::<0>(v) } }
        #[inline(always)]
        unsafe fn bits(v: int32x4_t) -> u32 {
            unsafe { vaddvq_s32(vandq_s32(v, vld1q_s32([1, 2, 4, 8].as_ptr()))) as u32 }
        }
    }
}
