//! What an encoder does with every pixel (colour, the half-size colours, the
//! forward DCT and quantisation), eight numbers of 16 bits at a time or more.
//!
//! The numbers are those of the plain loops in `dct.rs`, bit for bit: the
//! transform is written once (`pass`, over what `Lanes` can do) in the form of
//! libjpeg-turbo's own SIMD code, products of two numbers added in pairs in 32
//! bits. That nothing overflows 16 bits in between follows from the samples'
//! eight: a sum down a column is -32768 to 32512 at most.

use super::dct::{convert_row, shrink_row, Quant};
use super::dct::{
    FIX_0_298631336, FIX_0_390180644, FIX_0_541196100, FIX_0_765366865, FIX_0_899976223, FIX_1_175875602, FIX_1_501321110, FIX_1_847759065,
    FIX_1_961570560, FIX_2_053119869, FIX_2_562915447, FIX_3_072711026,
};
use crate::cpu::Level;

/// The steps for one kind of processor.
pub struct Steps {
    /// `dct::convert_row`.
    pub convert: unsafe fn(rgb: &[u8], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]),
    /// `dct::shrink_row`.
    pub shrink: unsafe fn(a: &[u8], b: Option<&[u8]>, out: &mut [u8]),
    /// `n` blocks side by side, the first at `p` (rows `stride` apart): their
    /// quantised coefficients in natural order, and for each block which of
    /// them aren't zero, as bits: bit i for coefficient i, or on Arm bit 63 - k
    /// for the one that is k in zigzag order (as `entropy.rs` wants it).
    pub blocks: unsafe fn(p: *const u8, stride: usize, n: usize, q: &Quant, out: *mut [i16; 64], used: *mut u64),
}

/// The steps for `level`, which the CPU must have.
pub fn steps(level: Level) -> &'static Steps {
    #[cfg(target_arch = "x86_64")]
    return match level {
        Level::Avx2 => &Steps { convert: x86::convert_avx2, shrink: x86::shrink_avx2, blocks: x86::blocks_avx2 },
        Level::Sse41 => &Steps { convert: x86::convert_sse41, shrink: x86::shrink_sse41, blocks: x86::blocks_sse41 },
        Level::Sse2 => &Steps { convert: plain_convert, shrink: x86::shrink_sse2, blocks: x86::blocks_sse2 },
    };
    #[cfg(not(target_arch = "x86_64"))]
    let _ = level;
    #[cfg(target_arch = "aarch64")]
    return &Steps { convert: arm::convert, shrink: arm::shrink, blocks: arm::blocks };
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    &PLAIN
}

/// The definition of them all.
#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
pub static PLAIN: Steps = Steps { convert: plain_convert, shrink: plain_shrink, blocks: plain_blocks };

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
unsafe fn plain_convert(rgb: &[u8], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
    convert_row(rgb, y, cb, cr)
}

#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
unsafe fn plain_shrink(a: &[u8], b: Option<&[u8]>, out: &mut [u8]) {
    shrink_row(a, b, out)
}

#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
unsafe fn plain_blocks(p: *const u8, stride: usize, n: usize, q: &Quant, out: *mut [i16; 64], used: *mut u64) {
    for i in 0..n {
        let coef = &mut *out.add(i);
        super::dct::block(p.add(i * 8), stride, q, coef);
        *used.add(i) = coef.iter().enumerate().fold(0, |m, (k, v)| m | (((*v != 0) as u64) << k));
    }
}

/// Eight numbers of 16 bits of each of the `AT_ONCE` blocks that are worked on
/// side by side.
///
/// Everything here is `unsafe` for one reason: the CPU must have the
/// instructions. What else a function needs is said on it.
#[cfg(not(target_arch = "aarch64"))]
trait Lanes: Copy {
    const AT_ONCE: usize;
    /// As many numbers of 32 bits.
    type Wide: Copy;

    /// The eight samples at `a`, and for a second block those at `b`, less 128.
    unsafe fn samples(a: *const u8, b: *const u8) -> Self;
    unsafe fn add(self, o: Self) -> Self;
    unsafe fn sub(self, o: Self) -> Self;
    unsafe fn times4(self) -> Self;
    /// `(self + 2) >> 2`.
    unsafe fn fourth(self) -> Self;
    /// `self * c + o * d`.
    unsafe fn products(self, o: Self, c: i32, d: i32) -> Self::Wide;
    unsafe fn plus(a: Self::Wide, b: Self::Wide) -> Self::Wide;
    /// `(w + (1 << (S - 1))) >> S`.
    unsafe fn narrow<const S: i32>(w: Self::Wide) -> Self;
    unsafe fn transposed(rows: [Self; 8]) -> [Self; 8];
    /// Row `row` of a block, quantised.
    unsafe fn quantised(self, q: &Quant, row: usize) -> Self;
    /// The rows of each block to `out`, and which aren't zero to `used`
    /// (`AT_ONCE` of either must be writable).
    unsafe fn store(rows: &[Self; 8], out: *mut [i16; 64], used: *mut u64);
}

/// One pass of the transform (`dct::dct_pass`). `S`: 11 for the first, along
/// the rows, 15 for the second.
#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
unsafe fn pass<L: Lanes, const S: i32>(d: [L; 8]) -> [L; 8] {
    let (tmp0, tmp7) = (d[0].add(d[7]), d[0].sub(d[7]));
    let (tmp1, tmp6) = (d[1].add(d[6]), d[1].sub(d[6]));
    let (tmp2, tmp5) = (d[2].add(d[5]), d[2].sub(d[5]));
    let (tmp3, tmp4) = (d[3].add(d[4]), d[3].sub(d[4]));

    let (tmp10, tmp13) = (tmp0.add(tmp3), tmp0.sub(tmp3));
    let (tmp11, tmp12) = (tmp1.add(tmp2), tmp1.sub(tmp2));
    let (o0, o4) = (tmp10.add(tmp11), tmp10.sub(tmp11));
    let (o0, o4) = if S == 11 { (o0.times4(), o4.times4()) } else { (o0.fourth(), o4.fourth()) };
    let o2 = L::narrow::<S>(tmp13.products(tmp12, FIX_0_541196100 + FIX_0_765366865, FIX_0_541196100));
    let o6 = L::narrow::<S>(tmp13.products(tmp12, FIX_0_541196100, FIX_0_541196100 - FIX_1_847759065));

    let (z3, z4) = (tmp4.add(tmp6), tmp5.add(tmp7));
    let w3 = z3.products(z4, FIX_1_175875602 - FIX_1_961570560, FIX_1_175875602);
    let w4 = z3.products(z4, FIX_1_175875602, FIX_1_175875602 - FIX_0_390180644);
    let o7 = L::narrow::<S>(L::plus(tmp4.products(tmp7, FIX_0_298631336 - FIX_0_899976223, -FIX_0_899976223), w3));
    let o5 = L::narrow::<S>(L::plus(tmp5.products(tmp6, FIX_2_053119869 - FIX_2_562915447, -FIX_2_562915447), w4));
    let o3 = L::narrow::<S>(L::plus(tmp5.products(tmp6, -FIX_2_562915447, FIX_3_072711026 - FIX_2_562915447), w3));
    let o1 = L::narrow::<S>(L::plus(tmp4.products(tmp7, -FIX_0_899976223, FIX_1_501321110 - FIX_0_899976223), w4));
    [o0, o1, o2, o3, o4, o5, o6, o7]
}

/// The blocks at `a` and, if `L` has two at once, `b`.
///
/// (A function, as everything here that AVX2 is used in, and no closure: one of a
/// function that is compiled for any CPU is so itself, until it is inlined.)
///
/// # Safety
/// As `blocks`.
#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
unsafe fn some<L: Lanes>(a: *const u8, b: *const u8, stride: usize, q: &Quant, out: *mut [i16; 64], used: *mut u64) {
    let mut rows = [L::samples(a, b); 8];
    for (r, row) in rows.iter_mut().enumerate().skip(1) {
        *row = L::samples(a.add(r * stride), b.add(r * stride));
    }
    let first = pass::<L, 11>(L::transposed(rows));
    let mut second = pass::<L, 15>(L::transposed(first));
    for (r, row) in second.iter_mut().enumerate() {
        *row = row.quantised(q, r);
    }
    L::store(&second, out, used);
}

/// `Steps::blocks` for `L`.
///
/// # Safety
/// Eight rows of `8 * n` bytes, `stride` apart, must be readable from `p`, `n`
/// of either writable at `out` and `used`, and the CPU must have what `L` uses.
#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
unsafe fn blocks<L: Lanes>(p: *const u8, stride: usize, n: usize, q: &Quant, out: *mut [i16; 64], used: *mut u64) {
    let mut i = 0;
    while i + L::AT_ONCE <= n {
        let a = p.add(i * 8);
        some::<L>(a, if L::AT_ONCE == 2 { a.add(8) } else { a }, stride, q, out.add(i), used.add(i));
        i += L::AT_ONCE;
    }
    if i < n {
        // (The last of an odd number, with itself.)
        let (mut two, mut of) = ([[0i16; 64]; 2], [0u64; 2]);
        let a = p.add(i * 8);
        some::<L>(a, a, stride, q, two.as_mut_ptr(), of.as_mut_ptr());
        *out.add(i) = two[0];
        *used.add(i) = of[0];
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use super::*;
    use std::arch::x86_64::*;

    /// Two numbers of 16 bits in one of 32, the first the low one.
    #[inline(always)]
    fn two(c: i32, d: i32) -> i32 {
        (c & 0xFFFF) | (d << 16)
    }

    impl Lanes for __m128i {
        const AT_ONCE: usize = 1;
        type Wide = [__m128i; 2];

        #[inline(always)]
        unsafe fn samples(a: *const u8, _b: *const u8) -> Self {
            let wide = _mm_unpacklo_epi8(_mm_loadl_epi64(a as *const __m128i), _mm_setzero_si128());
            _mm_sub_epi16(wide, _mm_set1_epi16(128))
        }
        #[inline(always)]
        unsafe fn add(self, o: Self) -> Self {
            _mm_add_epi16(self, o)
        }
        #[inline(always)]
        unsafe fn sub(self, o: Self) -> Self {
            _mm_sub_epi16(self, o)
        }
        #[inline(always)]
        unsafe fn times4(self) -> Self {
            _mm_slli_epi16::<2>(self)
        }
        #[inline(always)]
        unsafe fn fourth(self) -> Self {
            _mm_srai_epi16::<2>(_mm_add_epi16(self, _mm_set1_epi16(2)))
        }
        #[inline(always)]
        unsafe fn products(self, o: Self, c: i32, d: i32) -> Self::Wide {
            let by = _mm_set1_epi32(two(c, d));
            [_mm_madd_epi16(_mm_unpacklo_epi16(self, o), by), _mm_madd_epi16(_mm_unpackhi_epi16(self, o), by)]
        }
        #[inline(always)]
        unsafe fn plus(a: Self::Wide, b: Self::Wide) -> Self::Wide {
            [_mm_add_epi32(a[0], b[0]), _mm_add_epi32(a[1], b[1])]
        }
        #[inline(always)]
        unsafe fn narrow<const S: i32>(w: Self::Wide) -> Self {
            let half = _mm_set1_epi32(1 << (S - 1));
            _mm_packs_epi32(_mm_srai_epi32::<S>(_mm_add_epi32(w[0], half)), _mm_srai_epi32::<S>(_mm_add_epi32(w[1], half)))
        }
        #[inline(always)]
        unsafe fn transposed(r: [Self; 8]) -> [Self; 8] {
            let pair = |a, b| (_mm_unpacklo_epi16(a, b), _mm_unpackhi_epi16(a, b));
            let ((a0, a1), (a2, a3)) = (pair(r[0], r[1]), pair(r[2], r[3]));
            let ((a4, a5), (a6, a7)) = (pair(r[4], r[5]), pair(r[6], r[7]));
            let pair = |a, b| (_mm_unpacklo_epi32(a, b), _mm_unpackhi_epi32(a, b));
            let ((b0, b1), (b2, b3)) = (pair(a0, a2), pair(a1, a3));
            let ((b4, b5), (b6, b7)) = (pair(a4, a6), pair(a5, a7));
            let pair = |a, b| (_mm_unpacklo_epi64(a, b), _mm_unpackhi_epi64(a, b));
            let ((c0, c1), (c2, c3)) = (pair(b0, b4), pair(b1, b5));
            let ((c4, c5), (c6, c7)) = (pair(b2, b6), pair(b3, b7));
            [c0, c1, c2, c3, c4, c5, c6, c7]
        }
        #[inline(always)]
        unsafe fn quantised(self, q: &Quant, row: usize) -> Self {
            let of = |t: &[u16; 64]| _mm_loadu_si128(t[row * 8..row * 8 + 8].as_ptr() as *const __m128i);
            let sign = _mm_srai_epi16::<15>(self);
            let size = _mm_sub_epi16(_mm_xor_si128(self, sign), sign);
            let n = _mm_mulhi_epu16(_mm_mulhi_epu16(_mm_add_epi16(size, of(&q.half)), of(&q.mult)), of(&q.scale));
            _mm_sub_epi16(_mm_xor_si128(n, sign), sign)
        }
        #[inline(always)]
        unsafe fn store(rows: &[Self; 8], out: *mut [i16; 64], used: *mut u64) {
            let (to, mut bits) = (out as *mut __m128i, 0u64);
            for i in 0..4 {
                let (a, b) = (rows[2 * i], rows[2 * i + 1]);
                _mm_storeu_si128(to.add(2 * i), a);
                _mm_storeu_si128(to.add(2 * i + 1), b);
                let zero = _mm_movemask_epi8(_mm_cmpeq_epi8(_mm_packs_epi16(a, b), _mm_setzero_si128()));
                bits |= ((!zero as u32 & 0xFFFF) as u64) << (16 * i);
            }
            *used = bits;
        }
    }

    /// `__m128i` with what came after SSE2: a sign taken off and put back in one step
    /// each, and samples made wide as they are loaded.
    #[derive(Clone, Copy)]
    #[repr(transparent)]
    struct Later(__m128i);

    impl Lanes for Later {
        const AT_ONCE: usize = 1;
        type Wide = [__m128i; 2];

        #[inline(always)]
        unsafe fn samples(a: *const u8, _b: *const u8) -> Self {
            Later(_mm_sub_epi16(_mm_cvtepu8_epi16(_mm_loadl_epi64(a as *const __m128i)), _mm_set1_epi16(128)))
        }
        #[inline(always)]
        unsafe fn add(self, o: Self) -> Self {
            Later(self.0.add(o.0))
        }
        #[inline(always)]
        unsafe fn sub(self, o: Self) -> Self {
            Later(self.0.sub(o.0))
        }
        #[inline(always)]
        unsafe fn times4(self) -> Self {
            Later(self.0.times4())
        }
        #[inline(always)]
        unsafe fn fourth(self) -> Self {
            Later(self.0.fourth())
        }
        #[inline(always)]
        unsafe fn products(self, o: Self, c: i32, d: i32) -> Self::Wide {
            self.0.products(o.0, c, d)
        }
        #[inline(always)]
        unsafe fn plus(a: Self::Wide, b: Self::Wide) -> Self::Wide {
            <__m128i as Lanes>::plus(a, b)
        }
        #[inline(always)]
        unsafe fn narrow<const S: i32>(w: Self::Wide) -> Self {
            Later(<__m128i as Lanes>::narrow::<S>(w))
        }
        #[inline(always)]
        unsafe fn transposed(r: [Self; 8]) -> [Self; 8] {
            let [a, b, c, d, e, f, g, h] = <__m128i as Lanes>::transposed([r[0].0, r[1].0, r[2].0, r[3].0, r[4].0, r[5].0, r[6].0, r[7].0]);
            [Later(a), Later(b), Later(c), Later(d), Later(e), Later(f), Later(g), Later(h)]
        }
        #[inline(always)]
        unsafe fn quantised(self, q: &Quant, row: usize) -> Self {
            let sum = _mm_add_epi16(_mm_abs_epi16(self.0), once(&q.half, row));
            let n = _mm_mulhi_epu16(_mm_mulhi_epu16(sum, once(&q.mult, row)), once(&q.scale, row));
            Later(_mm_sign_epi16(n, self.0))
        }
        #[inline(always)]
        unsafe fn store(rows: &[Self; 8], out: *mut [i16; 64], used: *mut u64) {
            <__m128i as Lanes>::store(&*(rows as *const [Later; 8]).cast(), out, used)
        }
    }

    /// Row `row` of a table.
    #[inline(always)]
    unsafe fn once(table: &[u16; 64], row: usize) -> __m128i {
        _mm_loadu_si128(table[row * 8..row * 8 + 8].as_ptr() as *const __m128i)
    }

    /// Row `row` of a table, for either block.
    #[inline(always)]
    unsafe fn twice(table: &[u16; 64], row: usize) -> __m256i {
        _mm256_broadcastsi128_si256(once(table, row))
    }

    impl Lanes for __m256i {
        const AT_ONCE: usize = 2;
        type Wide = [__m256i; 2];

        #[inline(always)]
        unsafe fn samples(a: *const u8, b: *const u8) -> Self {
            let both = _mm_unpacklo_epi64(_mm_loadl_epi64(a as *const __m128i), _mm_loadl_epi64(b as *const __m128i));
            _mm256_sub_epi16(_mm256_cvtepu8_epi16(both), _mm256_set1_epi16(128))
        }
        #[inline(always)]
        unsafe fn add(self, o: Self) -> Self {
            _mm256_add_epi16(self, o)
        }
        #[inline(always)]
        unsafe fn sub(self, o: Self) -> Self {
            _mm256_sub_epi16(self, o)
        }
        #[inline(always)]
        unsafe fn times4(self) -> Self {
            _mm256_slli_epi16::<2>(self)
        }
        #[inline(always)]
        unsafe fn fourth(self) -> Self {
            _mm256_srai_epi16::<2>(_mm256_add_epi16(self, _mm256_set1_epi16(2)))
        }
        #[inline(always)]
        unsafe fn products(self, o: Self, c: i32, d: i32) -> Self::Wide {
            let by = _mm256_set1_epi32(two(c, d));
            [_mm256_madd_epi16(_mm256_unpacklo_epi16(self, o), by), _mm256_madd_epi16(_mm256_unpackhi_epi16(self, o), by)]
        }
        #[inline(always)]
        unsafe fn plus(a: Self::Wide, b: Self::Wide) -> Self::Wide {
            [_mm256_add_epi32(a[0], b[0]), _mm256_add_epi32(a[1], b[1])]
        }
        #[inline(always)]
        unsafe fn narrow<const S: i32>(w: Self::Wide) -> Self {
            let half = _mm256_set1_epi32(1 << (S - 1));
            _mm256_packs_epi32(_mm256_srai_epi32::<S>(_mm256_add_epi32(w[0], half)), _mm256_srai_epi32::<S>(_mm256_add_epi32(w[1], half)))
        }
        #[inline(always)]
        unsafe fn transposed(r: [Self; 8]) -> [Self; 8] {
            // (Each half of the registers by itself, as every step here.)
            macro_rules! pair {
                ($low:ident, $high:ident, $a:expr, $b:expr) => {
                    ($low($a, $b), $high($a, $b))
                };
            }
            let ((a0, a1), (a2, a3)) = (pair!(_mm256_unpacklo_epi16, _mm256_unpackhi_epi16, r[0], r[1]), pair!(_mm256_unpacklo_epi16, _mm256_unpackhi_epi16, r[2], r[3]));
            let ((a4, a5), (a6, a7)) = (pair!(_mm256_unpacklo_epi16, _mm256_unpackhi_epi16, r[4], r[5]), pair!(_mm256_unpacklo_epi16, _mm256_unpackhi_epi16, r[6], r[7]));
            let ((b0, b1), (b2, b3)) = (pair!(_mm256_unpacklo_epi32, _mm256_unpackhi_epi32, a0, a2), pair!(_mm256_unpacklo_epi32, _mm256_unpackhi_epi32, a1, a3));
            let ((b4, b5), (b6, b7)) = (pair!(_mm256_unpacklo_epi32, _mm256_unpackhi_epi32, a4, a6), pair!(_mm256_unpacklo_epi32, _mm256_unpackhi_epi32, a5, a7));
            let ((c0, c1), (c2, c3)) = (pair!(_mm256_unpacklo_epi64, _mm256_unpackhi_epi64, b0, b4), pair!(_mm256_unpacklo_epi64, _mm256_unpackhi_epi64, b1, b5));
            let ((c4, c5), (c6, c7)) = (pair!(_mm256_unpacklo_epi64, _mm256_unpackhi_epi64, b2, b6), pair!(_mm256_unpacklo_epi64, _mm256_unpackhi_epi64, b3, b7));
            [c0, c1, c2, c3, c4, c5, c6, c7]
        }
        #[inline(always)]
        unsafe fn quantised(self, q: &Quant, row: usize) -> Self {
            let sum = _mm256_add_epi16(_mm256_abs_epi16(self), twice(&q.half, row));
            let n = _mm256_mulhi_epu16(_mm256_mulhi_epu16(sum, twice(&q.mult, row)), twice(&q.scale, row));
            _mm256_sign_epi16(n, self)
        }
        #[inline(always)]
        unsafe fn store(rows: &[Self; 8], out: *mut [i16; 64], used: *mut u64) {
            let (one, other) = (out as *mut __m256i, out.add(1) as *mut __m256i);
            let mut bits = [0u64; 2];
            for i in 0..4 {
                let (a, b) = (rows[2 * i], rows[2 * i + 1]);
                _mm256_storeu_si256(one.add(i), _mm256_permute2x128_si256::<0x20>(a, b));
                _mm256_storeu_si256(other.add(i), _mm256_permute2x128_si256::<0x31>(a, b));
                let zero = _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_packs_epi16(a, b), _mm256_setzero_si256()));
                let some = !zero as u32 as u64;
                bits[0] |= (some & 0xFFFF) << (16 * i);
                bits[1] |= (some >> 16) << (16 * i);
            }
            *used = bits[0];
            *used.add(1) = bits[1];
        }
    }

    pub unsafe fn blocks_sse2(p: *const u8, stride: usize, n: usize, q: &Quant, out: *mut [i16; 64], used: *mut u64) {
        blocks::<__m128i>(p, stride, n, q, out, used)
    }

    #[target_feature(enable = "sse4.1,ssse3")]
    pub unsafe fn blocks_sse41(p: *const u8, stride: usize, n: usize, q: &Quant, out: *mut [i16; 64], used: *mut u64) {
        blocks::<Later>(p, stride, n, q, out, used)
    }

    #[target_feature(enable = "avx2")]
    pub unsafe fn blocks_avx2(p: *const u8, stride: usize, n: usize, q: &Quant, out: *mut [i16; 64], used: *mut u64) {
        blocks::<__m256i>(p, stride, n, q, out, used)
    }

    // Four pixels of three bytes as pairs of 16 bits: red and green, blue and green.
    const RG: [i8; 16] = [0, -1, 1, -1, 3, -1, 4, -1, 6, -1, 7, -1, 9, -1, 10, -1];
    const BG: [i8; 16] = [2, -1, 1, -1, 5, -1, 4, -1, 8, -1, 7, -1, 11, -1, 10, -1];
    // Green's 38470 for Y is more than 16 bits hold with a sign: it is shared
    // out. The 32768 of the other two is one too much, and -32768 isn't: what
    // is taken away from their middle is added up.
    const Y_RG: (i32, i32) = (19595, 38470 - 16384);
    const Y_BG: (i32, i32) = (7471, 16384);
    const CB_RG: (i32, i32) = (11059, 21709);
    const CB_BG: (i32, i32) = (-32768, 0);
    const CR_RG: (i32, i32) = (-32768, 27439);
    const CR_BG: (i32, i32) = (5329, 0);
    const MIDDLE: i32 = (128 << 16) + 32767;

    /// The pixels from `x` on by way of a buffer that `step` may read and write
    /// 16 pixels of, and a little more.
    #[inline(always)]
    unsafe fn rest(rgb: &[u8], (y, cb, cr): (&mut [u8], &mut [u8], &mut [u8]), mut x: usize, step: impl Fn(*const u8, *mut u8, *mut u8, *mut u8)) {
        let n = rgb.len() / 3;
        while x < n {
            let some = (n - x).min(16);
            let (mut from, mut to) = ([0u8; 64], [[0u8; 16]; 3]);
            from[..some * 3].copy_from_slice(&rgb[x * 3..(x + some) * 3]);
            let [a, b, c] = &mut to;
            step(from.as_ptr(), a.as_mut_ptr(), b.as_mut_ptr(), c.as_mut_ptr());
            for (to, from) in [(&mut *y, &to[0]), (&mut *cb, &to[1]), (&mut *cr, &to[2])] {
                to[x..x + some].copy_from_slice(&from[..some]);
            }
            x += some;
        }
    }

    /// Sixteen pixels a step (52 bytes are read), with AVX2.
    #[target_feature(enable = "avx2")]
    pub unsafe fn convert_avx2(rgb: &[u8], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
        let n = rgb.len() / 3;
        assert!(y.len() >= n && cb.len() >= n && cr.len() >= n);
        let all = |t: &[i8; 16]| _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr() as *const __m128i));
        let (rg, bg) = (all(&RG), all(&BG));
        let by = |c: (i32, i32)| _mm256_set1_epi32(two(c.0, c.1));
        let (y_rg, y_bg, cb_rg, cb_bg, cr_rg, cr_bg) = (by(Y_RG), by(Y_BG), by(CB_RG), by(CB_BG), by(CR_RG), by(CR_BG));
        let (half, middle) = (_mm256_set1_epi32(32768), _mm256_set1_epi32(MIDDLE));
        let bytes = |a: __m256i, b: __m256i| {
            // (Pixels 0 to 7 in the low halves of `a` and `b`, 8 to 15 in the high ones.)
            let words = _mm256_packs_epi32(_mm256_srai_epi32::<16>(a), _mm256_srai_epi32::<16>(b));
            _mm_packus_epi16(_mm256_castsi256_si128(words), _mm256_extracti128_si256::<1>(words))
        };
        let step = |p: *const u8, y: *mut u8, cb: *mut u8, cr: *mut u8| {
            let load = |at: usize| {
                let low = _mm256_castsi128_si256(_mm_loadu_si128(p.add(at) as *const __m128i));
                _mm256_inserti128_si256::<1>(low, _mm_loadu_si128(p.add(at + 24) as *const __m128i))
            };
            let made = |px: __m256i| {
                let (rg, bg) = (_mm256_shuffle_epi8(px, rg), _mm256_shuffle_epi8(px, bg));
                let sum = |a, b| _mm256_add_epi32(_mm256_madd_epi16(rg, a), _mm256_madd_epi16(bg, b));
                (_mm256_add_epi32(sum(y_rg, y_bg), half), _mm256_sub_epi32(middle, sum(cb_rg, cb_bg)), _mm256_sub_epi32(middle, sum(cr_rg, cr_bg)))
            };
            let (a, b) = (made(load(0)), made(load(12)));
            _mm_storeu_si128(y as *mut __m128i, bytes(a.0, b.0));
            _mm_storeu_si128(cb as *mut __m128i, bytes(a.1, b.1));
            _mm_storeu_si128(cr as *mut __m128i, bytes(a.2, b.2));
        };
        let mut x = 0;
        while x + 18 <= n {
            step(rgb.as_ptr().add(x * 3), y.as_mut_ptr().add(x), cb.as_mut_ptr().add(x), cr.as_mut_ptr().add(x));
            x += 16;
        }
        rest(rgb, (y, cb, cr), x, step);
    }

    /// The same with SSSE3, four times four pixels.
    #[target_feature(enable = "sse4.1,ssse3")]
    pub unsafe fn convert_sse41(rgb: &[u8], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
        let n = rgb.len() / 3;
        assert!(y.len() >= n && cb.len() >= n && cr.len() >= n);
        let (rg, bg) = (_mm_loadu_si128(RG.as_ptr() as *const __m128i), _mm_loadu_si128(BG.as_ptr() as *const __m128i));
        let by = |c: (i32, i32)| _mm_set1_epi32(two(c.0, c.1));
        let (y_rg, y_bg, cb_rg, cb_bg, cr_rg, cr_bg) = (by(Y_RG), by(Y_BG), by(CB_RG), by(CB_BG), by(CR_RG), by(CR_BG));
        let (half, middle) = (_mm_set1_epi32(32768), _mm_set1_epi32(MIDDLE));
        let words = |a: __m128i, b: __m128i| _mm_packs_epi32(_mm_srai_epi32::<16>(a), _mm_srai_epi32::<16>(b));
        let step = |p: *const u8, y: *mut u8, cb: *mut u8, cr: *mut u8| {
            let made = |at: usize| {
                let px = _mm_loadu_si128(p.add(at) as *const __m128i);
                let (rg, bg) = (_mm_shuffle_epi8(px, rg), _mm_shuffle_epi8(px, bg));
                let sum = |a, b| _mm_add_epi32(_mm_madd_epi16(rg, a), _mm_madd_epi16(bg, b));
                (_mm_add_epi32(sum(y_rg, y_bg), half), _mm_sub_epi32(middle, sum(cb_rg, cb_bg)), _mm_sub_epi32(middle, sum(cr_rg, cr_bg)))
            };
            let (a, b, c, d) = (made(0), made(12), made(24), made(36));
            _mm_storeu_si128(y as *mut __m128i, _mm_packus_epi16(words(a.0, b.0), words(c.0, d.0)));
            _mm_storeu_si128(cb as *mut __m128i, _mm_packus_epi16(words(a.1, b.1), words(c.1, d.1)));
            _mm_storeu_si128(cr as *mut __m128i, _mm_packus_epi16(words(a.2, b.2), words(c.2, d.2)));
        };
        let mut x = 0;
        while x + 18 <= n {
            step(rgb.as_ptr().add(x * 3), y.as_mut_ptr().add(x), cb.as_mut_ptr().add(x), cr.as_mut_ptr().add(x));
            x += 16;
        }
        rest(rgb, (y, cb, cr), x, step);
    }

    /// Sixteen samples a step, with AVX2.
    #[target_feature(enable = "avx2")]
    pub unsafe fn shrink_avx2(a: &[u8], b: Option<&[u8]>, out: &mut [u8]) {
        let n = out.len();
        assert!(a.len() >= 2 * n && b.is_none_or(|b| b.len() >= 2 * n));
        let ones = _mm256_set1_epi8(1);
        let sums = |r: &[u8], x: usize| _mm256_maddubs_epi16(_mm256_loadu_si256(r.as_ptr().add(2 * x) as *const __m256i), ones);
        let mut x = 0;
        while x + 16 <= n {
            let mean = match b {
                Some(b) => _mm256_srli_epi16::<2>(_mm256_add_epi16(_mm256_add_epi16(sums(a, x), sums(b, x)), _mm256_set1_epi32(0x0002_0001))),
                None => _mm256_srli_epi16::<1>(_mm256_add_epi16(sums(a, x), _mm256_set1_epi32(0x0001_0000))),
            };
            let bytes = _mm_packus_epi16(_mm256_castsi256_si128(mean), _mm256_extracti128_si256::<1>(mean));
            _mm_storeu_si128(out.as_mut_ptr().add(x) as *mut __m128i, bytes);
            x += 16;
        }
        shrink_row(&a[2 * x..], b.map(|b| &b[2 * x..]), &mut out[x..]);
    }

    /// The same with SSSE3, two times eight.
    #[target_feature(enable = "sse4.1,ssse3")]
    pub unsafe fn shrink_sse41(a: &[u8], b: Option<&[u8]>, out: &mut [u8]) {
        let n = out.len();
        assert!(a.len() >= 2 * n && b.is_none_or(|b| b.len() >= 2 * n));
        let ones = _mm_set1_epi8(1);
        let sums = |r: &[u8], x: usize| _mm_maddubs_epi16(_mm_loadu_si128(r.as_ptr().add(2 * x) as *const __m128i), ones);
        let mean = |x: usize| match b {
            Some(b) => _mm_srli_epi16::<2>(_mm_add_epi16(_mm_add_epi16(sums(a, x), sums(b, x)), _mm_set1_epi32(0x0002_0001))),
            None => _mm_srli_epi16::<1>(_mm_add_epi16(sums(a, x), _mm_set1_epi32(0x0001_0000))),
        };
        let mut x = 0;
        while x + 16 <= n {
            _mm_storeu_si128(out.as_mut_ptr().add(x) as *mut __m128i, _mm_packus_epi16(mean(x), mean(x + 8)));
            x += 16;
        }
        shrink_row(&a[2 * x..], b.map(|b| &b[2 * x..]), &mut out[x..]);
    }

    /// Eight samples a step, on any x86-64.
    pub unsafe fn shrink_sse2(a: &[u8], b: Option<&[u8]>, out: &mut [u8]) {
        let n = out.len();
        assert!(a.len() >= 2 * n && b.is_none_or(|b| b.len() >= 2 * n));
        let sums = |r: &[u8], x: usize| {
            let v = _mm_loadu_si128(r.as_ptr().add(2 * x) as *const __m128i);
            _mm_add_epi16(_mm_and_si128(v, _mm_set1_epi16(255)), _mm_srli_epi16::<8>(v))
        };
        let mut x = 0;
        while x + 8 <= n {
            let mean = match b {
                Some(b) => _mm_srli_epi16::<2>(_mm_add_epi16(_mm_add_epi16(sums(a, x), sums(b, x)), _mm_set1_epi32(0x0002_0001))),
                None => _mm_srli_epi16::<1>(_mm_add_epi16(sums(a, x), _mm_set1_epi32(0x0001_0000))),
            };
            _mm_storel_epi64(out.as_mut_ptr().add(x) as *mut __m128i, _mm_packus_epi16(mean, mean));
            x += 8;
        }
        shrink_row(&a[2 * x..], b.map(|b| &b[2 * x..]), &mut out[x..]);
    }
}

/// NEON, which every 64-bit Arm has.
///
/// It has steps of its own rather than being one more kind of `Lanes`, as it multiplies,
/// adds up, rounds and halves the width of numbers in fewer of them (P6-R5n).
#[cfg(target_arch = "aarch64")]
mod arm {
    use super::super::dct::ZIGZAG;
    use super::*;
    use std::arch::aarch64::*;

    /// The transform's constants, as `pass` has them, by lane.
    static BY: [i16; 16] = [
        (FIX_0_541196100 + FIX_0_765366865) as i16,
        FIX_0_541196100 as i16,
        (FIX_0_541196100 - FIX_1_847759065) as i16,
        0,
        (FIX_1_175875602 - FIX_1_961570560) as i16,
        FIX_1_175875602 as i16,
        (FIX_1_175875602 - FIX_0_390180644) as i16,
        0,
        (FIX_0_298631336 - FIX_0_899976223) as i16,
        -FIX_0_899976223 as i16,
        (FIX_2_053119869 - FIX_2_562915447) as i16,
        -FIX_2_562915447 as i16,
        (FIX_3_072711026 - FIX_2_562915447) as i16,
        (FIX_1_501321110 - FIX_0_899976223) as i16,
        0,
        0,
    ];

    /// The place in natural order of each coefficient, from the last in zigzag order to the first.
    static FROM_LAST: [u8; 64] = {
        let (mut t, mut k) = ([0; 64], 0);
        while k < 64 {
            t[63 - k] = ZIGZAG[k] as u8;
            k += 1;
        }
        t
    };

    /// The sum of two products, by lanes of the constants: the lower and the upper four.
    macro_rules! two {
        ($mull:ident, $mull_high:ident, $mlal:ident, $mlal_high:ident, $a:expr, $k:ident $i:literal, $b:expr, $l:ident $j:literal) => {
            [
                $mlal::<$j>($mull::<$i>(vget_low_s16($a), $k), vget_low_s16($b), $l),
                $mlal_high::<$j>($mull_high::<$i>($a, $k), $b, $l),
            ]
        };
    }
    macro_rules! sum {
        ($($t:tt)*) => { two!(vmull_laneq_s16, vmull_high_laneq_s16, vmlal_laneq_s16, vmlal_high_laneq_s16, $($t)*) };
    }
    /// (Twice it: then the upper half of a number is what a shift by 15 leaves.)
    macro_rules! twice {
        ($($t:tt)*) => { two!(vqdmull_laneq_s16, vqdmull_high_laneq_s16, vqdmlal_laneq_s16, vqdmlal_high_laneq_s16, $($t)*) };
    }

    #[inline(always)]
    unsafe fn narrow<const S: i32>(w: [int32x4_t; 2]) -> int16x8_t {
        vrshrn_high_n_s32::<S>(vrshrn_n_s32::<S>(w[0]), w[1])
    }

    /// The eight rows of eight samples at `p`: sums and differences of their columns 0 and 7,
    /// 1 and 6, 2 and 5, 3 and 4.
    #[inline(always)]
    unsafe fn ends(p: *const u8, stride: usize) -> ([int16x8_t; 4], [int16x8_t; 4]) {
        let row = |r: usize| vcombine_u8(vld1_u8(p.add(r * stride)), vld1_u8(p.add((r + 4) * stride)));
        let (a, b, c, d) = (row(0), row(1), row(2), row(3));
        let wide = |v| vreinterpretq_u16_u8(v);
        let (even, even2, odd, odd2) = (wide(vtrn1q_u8(a, b)), wide(vtrn1q_u8(c, d)), wide(vtrn2q_u8(a, b)), wide(vtrn2q_u8(c, d)));
        let wide = |v| vreinterpretq_u32_u16(v);
        // (Columns 0 and 4, 1 and 5, 2 and 6, 3 and 7, by halves.)
        let (c0, c1) = (wide(vtrn1q_u16(even, even2)), wide(vtrn1q_u16(odd, odd2)));
        let (c2, c3) = (wide(vtrn2q_u16(even, even2)), wide(vtrn2q_u16(odd, odd2)));
        let bytes = |v| vreinterpretq_u8_u32(v);
        let (c01, c23, c54, c76) = (bytes(vuzp1q_u32(c0, c1)), bytes(vuzp1q_u32(c2, c3)), bytes(vuzp2q_u32(c1, c0)), bytes(vuzp2q_u32(c3, c2)));
        let low = |v| vget_low_u8(v);
        let signed = |v| vreinterpretq_s16_u16(v);
        (
            [
                signed(vaddl_u8(low(c01), low(c76))),
                signed(vaddl_high_u8(c01, c76)),
                signed(vaddl_u8(low(c23), low(c54))),
                signed(vaddl_high_u8(c23, c54)),
            ],
            [
                signed(vsubl_u8(low(c01), low(c76))),
                signed(vsubl_high_u8(c01, c76)),
                signed(vsubl_u8(low(c23), low(c54))),
                signed(vsubl_high_u8(c23, c54)),
            ],
        )
    }

    #[inline(always)]
    unsafe fn transposed(r: [int16x8_t; 8]) -> [int16x8_t; 8] {
        let pair = |a, b| (vreinterpretq_s32_s16(vtrn1q_s16(a, b)), vreinterpretq_s32_s16(vtrn2q_s16(a, b)));
        let ((a0, a1), (a2, a3)) = (pair(r[0], r[1]), pair(r[2], r[3]));
        let ((a4, a5), (a6, a7)) = (pair(r[4], r[5]), pair(r[6], r[7]));
        let pair = |a, b| (vreinterpretq_s64_s32(vtrn1q_s32(a, b)), vreinterpretq_s64_s32(vtrn2q_s32(a, b)));
        let ((b0, b2), (b1, b3)) = (pair(a0, a2), pair(a1, a3));
        let ((b4, b6), (b5, b7)) = (pair(a4, a6), pair(a5, a7));
        let pair = |a, b| (vreinterpretq_s16_s64(vtrn1q_s64(a, b)), vreinterpretq_s16_s64(vtrn2q_s64(a, b)));
        let ((c0, c4), (c1, c5)) = (pair(b0, b4), pair(b1, b5));
        let ((c2, c6), (c3, c7)) = (pair(b2, b6), pair(b3, b7));
        [c0, c1, c2, c3, c4, c5, c6, c7]
    }

    /// `Steps::blocks`: `pass` twice.
    pub unsafe fn blocks(p: *const u8, stride: usize, n: usize, q: &Quant, out: *mut [i16; 64], used: *mut u64) {
        // (By a road the compiler can't see through: it would make a register of each.)
        let by = std::ptr::addr_of!(BY).read_volatile();
        let (k, l) = (vld1q_s16(by.as_ptr()), vld1q_s16(by.as_ptr().add(8)));
        let order = vld1q_u8_x4(FROM_LAST.as_ptr());
        let bit = vreinterpretq_u8_u64(vdupq_n_u64(0x8040_2010_0804_0201));
        for i in 0..n {
            // The first pass. (The samples are 128 less in it, which only the sum of all shows.)
            let ([tmp0, tmp1, tmp2, tmp3], [tmp7, tmp6, tmp5, tmp4]) = ends(p.add(i * 8), stride);
            let (tmp10, tmp13) = (vaddq_s16(tmp0, tmp3), vsubq_s16(tmp0, tmp3));
            let (tmp11, tmp12) = (vaddq_s16(tmp1, tmp2), vsubq_s16(tmp1, tmp2));
            let (z3, z4) = (vaddq_s16(tmp4, tmp6), vaddq_s16(tmp5, tmp7));
            let w3 = sum!(z3, k 4, z4, k 5);
            let w4 = sum!(z3, k 5, z4, k 6);
            macro_rules! odd {
                ($w:ident, $a:expr, $i:literal, $b:expr, $j:literal) => {
                    narrow::<11>([
                        vmlal_laneq_s16::<$j>(vmlal_laneq_s16::<$i>($w[0], vget_low_s16($a), l), vget_low_s16($b), l),
                        vmlal_high_laneq_s16::<$j>(vmlal_high_laneq_s16::<$i>($w[1], $a, l), $b, l),
                    ])
                };
            }
            let d = transposed([
                vshlq_n_s16::<2>(vsubq_s16(vaddq_s16(tmp10, tmp11), vdupq_n_s16(1024))),
                odd!(w4, tmp4, 1, tmp7, 5),
                narrow::<11>(sum!(tmp13, k 0, tmp12, k 1)),
                odd!(w3, tmp5, 3, tmp6, 4),
                vshlq_n_s16::<2>(vsubq_s16(tmp10, tmp11)),
                odd!(w4, tmp5, 2, tmp6, 3),
                narrow::<11>(sum!(tmp13, k 1, tmp12, k 2)),
                odd!(w3, tmp4, 0, tmp7, 1),
            ]);
            // The second, and each row quantised.
            let (tmp0, tmp7) = (vaddq_s16(d[0], d[7]), vsubq_s16(d[0], d[7]));
            let (tmp1, tmp6) = (vaddq_s16(d[1], d[6]), vsubq_s16(d[1], d[6]));
            let (tmp2, tmp5) = (vaddq_s16(d[2], d[5]), vsubq_s16(d[2], d[5]));
            let (tmp3, tmp4) = (vaddq_s16(d[3], d[4]), vsubq_s16(d[3], d[4]));
            let (tmp10, tmp13) = (vaddq_s16(tmp0, tmp3), vsubq_s16(tmp0, tmp3));
            let (tmp11, tmp12) = (vaddq_s16(tmp1, tmp2), vsubq_s16(tmp1, tmp2));
            let (z3, z4) = (vaddq_s16(tmp4, tmp6), vaddq_s16(tmp5, tmp7));
            let w3 = twice!(z3, k 4, z4, k 5);
            let w4 = twice!(z3, k 5, z4, k 6);
            macro_rules! odd {
                ($w:ident, $a:expr, $i:literal, $b:expr, $j:literal) => {{
                    let w = twice!($a, l $i, $b, l $j);
                    vraddhn_high_s32(vraddhn_s32($w[0], w[0]), $w[1], w[1])
                }};
            }
            let to = out.add(i) as *mut i16;
            // Row `r`, quantised, to `out`. (What is divided is under 2^14; `Quant::mult15`.)
            macro_rules! row {
                ($r:literal, $x:expr) => {{
                    let x = $x;
                    let of = |t: &[i16; 64]| vld1q_s16(t[$r * 8..$r * 8 + 8].as_ptr());
                    let n = vshlq_s16(vqdmulhq_s16(vaddq_s16(vabsq_s16(x), of(&q.half15)), of(&q.mult15)), of(&q.shift15));
                    let sign = vshrq_n_s16::<15>(x);
                    let v = vsubq_s16(veorq_s16(n, sign), sign);
                    vst1q_s16(to.add($r * 8), v);
                    v
                }};
            }
            let c0 = row!(0, vrshrq_n_s16::<2>(vaddq_s16(tmp10, tmp11)));
            let c1 = row!(1, odd!(w4, tmp4, 1, tmp7, 5));
            let c2 = row!(2, narrow::<15>(sum!(tmp13, k 0, tmp12, k 1)));
            let c3 = row!(3, odd!(w3, tmp5, 3, tmp6, 4));
            let c4 = row!(4, vrshrq_n_s16::<2>(vsubq_s16(tmp10, tmp11)));
            let c5 = row!(5, odd!(w4, tmp5, 2, tmp6, 3));
            let c6 = row!(6, narrow::<15>(sum!(tmp13, k 1, tmp12, k 2)));
            let c7 = row!(7, odd!(w3, tmp4, 0, tmp7, 1));
            // Which aren't zero: a byte each, put in order, then a bit each, added side by side.
            let bytes = |a, b| vreinterpretq_u8_s8(vqmovn_high_s16(vqmovn_s16(a), b));
            let all = uint8x16x4_t(bytes(c0, c1), bytes(c2, c3), bytes(c4, c5), bytes(c6, c7));
            let some = |of: uint8x16_t| {
                let v = vqtbl4q_u8(all, of);
                vandq_u8(vtstq_u8(v, v), bit)
            };
            let sums = vpaddq_u8(vpaddq_u8(some(order.0), some(order.1)), vpaddq_u8(some(order.2), some(order.3)));
            *used.add(i) = vgetq_lane_u64::<0>(vreinterpretq_u64_u8(vpaddq_u8(sums, sums)));
        }
    }

    /// Sixteen pixels a step. (The three factors of each sum come to 65536 or 0, so it is one
    /// of red and blue, both less green.)
    pub unsafe fn convert(rgb: &[u8], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
        static BY: [i16; 4] = [19595, 7471, 11059, 5329];
        let n = rgb.len() / 3;
        assert!(y.len() >= n && cb.len() >= n && cr.len() >= n);
        let k = vld1_s16(std::ptr::addr_of!(BY).read_volatile().as_ptr());
        let middle = vdupq_n_s32((128 << 16) + 32767);
        let mut x = 0;
        while x + 16 <= n {
            let uint8x16x3_t(r, g, b) = vld3q_u8(rgb.as_ptr().add(x * 3));
            let half = |red: int16x8_t, blue: int16x8_t| {
                let (r, b) = (vget_low_s16(red), vget_low_s16(blue));
                let y = vrshrn_n_s32::<16>(vmlal_lane_s16::<1>(vmull_lane_s16::<0>(r, k), b, k));
                let y = vrshrn_high_n_s32::<16>(y, vmlal_high_lane_s16::<1>(vmull_high_lane_s16::<0>(red, k), blue, k));
                let cb = vaddhn_s32(vmlsl_lane_s16::<2>(vshll_n_s16::<15>(b), r, k), middle);
                let cb = vaddhn_high_s32(cb, vmlsl_high_lane_s16::<2>(vshll_high_n_s16::<15>(blue), red, k), middle);
                let cr = vaddhn_s32(vmlsl_lane_s16::<3>(vshll_n_s16::<15>(r), b, k), middle);
                let cr = vaddhn_high_s32(cr, vmlsl_high_lane_s16::<3>(vshll_high_n_s16::<15>(red), blue, k), middle);
                (vreinterpretq_u8_s16(y), vreinterpretq_u8_s16(cb), vreinterpretq_u8_s16(cr))
            };
            let less = |c: uint8x16_t| vreinterpretq_s16_u16(vsubl_u8(vget_low_u8(c), vget_low_u8(g)));
            let less_high = |c: uint8x16_t| vreinterpretq_s16_u16(vsubl_high_u8(c, g));
            let (low, high) = (half(less(r), less(b)), half(less_high(r), less_high(b)));
            // (The low byte of each: luma's is short of green's.)
            vst1q_u8(y.as_mut_ptr().add(x), vaddq_u8(vuzp1q_u8(low.0, high.0), g));
            vst1q_u8(cb.as_mut_ptr().add(x), vuzp1q_u8(low.1, high.1));
            vst1q_u8(cr.as_mut_ptr().add(x), vuzp1q_u8(low.2, high.2));
            x += 16;
        }
        convert_row(&rgb[x * 3..], &mut y[x..], &mut cb[x..], &mut cr[x..]);
    }

    /// Eight samples a step.
    pub unsafe fn shrink(a: &[u8], b: Option<&[u8]>, out: &mut [u8]) {
        let n = out.len();
        assert!(a.len() >= 2 * n && b.is_none_or(|b| b.len() >= 2 * n));
        let bias = |v: u32| vreinterpretq_u16_u32(vdupq_n_u32(v));
        let mut x = 0;
        while x + 8 <= n {
            let sums = vpaddlq_u8(vld1q_u8(a.as_ptr().add(2 * x)));
            let mean = match b {
                Some(b) => vshrn_n_u16::<2>(vaddq_u16(vpadalq_u8(sums, vld1q_u8(b.as_ptr().add(2 * x))), bias(0x0002_0001))),
                None => vshrn_n_u16::<1>(vaddq_u16(sums, bias(0x0001_0000))),
            };
            vst1_u8(out.as_mut_ptr().add(x), mean);
            x += 8;
        }
        shrink_row(&a[2 * x..], b.map(|b| &b[2 * x..]), &mut out[x..]);
    }
}
