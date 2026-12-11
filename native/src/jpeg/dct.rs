//! Colour conversion, the forward DCT and quantisation, with libjpeg's
//! arithmetic step for step (jccolor.c, jfdctint.c "islow", jcdctmgr.c), so
//! the coefficients are the ones libjpeg-turbo gets. A plain version, and one
//! for AVX2 that gives the same numbers.

pub const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Division by (q * 8) with rounding, as a multiply and a shift.
pub struct Quant {
    pub mult: [u32; 64],
    pub shift: [u32; 64],
    pub half: [u32; 64],
}

impl Quant {
    /// `zz`: 64 quantiser values in zigzag order, as a DQT segment stores them.
    pub fn new(zz: &[u8]) -> Quant {
        let mut q = Quant { mult: [0; 64], shift: [0; 64], half: [0; 64] };
        for i in 0..64 {
            // libjpeg's DCT leaves its output 8 times too big; the divisor takes that out.
            let d = (zz[i].max(1) as u32) * 8;
            let k = 16 + (31 - d.leading_zeros());
            let nat = ZIGZAG[i];
            // ceil(2^k / d): exact for every numerator below 2^15, and DCT output stays below that.
            q.mult[nat] = (((1u64 << k) + d as u64 - 1) / d as u64) as u32;
            q.shift[nat] = k;
            q.half[nat] = d / 2;
        }
        q
    }
}

type V = [i32; 8];

#[inline(always)]
fn add(a: V, b: V) -> V {
    let mut o = [0i32; 8];
    for i in 0..8 {
        o[i] = a[i].wrapping_add(b[i]);
    }
    o
}
#[inline(always)]
fn sub(a: V, b: V) -> V {
    let mut o = [0i32; 8];
    for i in 0..8 {
        o[i] = a[i].wrapping_sub(b[i]);
    }
    o
}
#[inline(always)]
fn mul(a: V, c: i32) -> V {
    let mut o = [0i32; 8];
    for i in 0..8 {
        o[i] = a[i].wrapping_mul(c);
    }
    o
}
#[inline(always)]
fn shl(a: V, n: u32) -> V {
    let mut o = [0i32; 8];
    for i in 0..8 {
        o[i] = a[i] << n;
    }
    o
}
#[inline(always)]
fn descale(a: V, n: u32) -> V {
    let mut o = [0i32; 8];
    for i in 0..8 {
        o[i] = a[i].wrapping_add(1 << (n - 1)) >> n;
    }
    o
}
#[inline(always)]
fn transpose(a: &[V; 8]) -> [V; 8] {
    let mut o = [[0i32; 8]; 8];
    for i in 0..8 {
        for j in 0..8 {
            o[i][j] = a[j][i];
        }
    }
    o
}

const CONST_BITS: u32 = 13;
const PASS1_BITS: u32 = 2;
const FIX_0_298631336: i32 = 2446;
const FIX_0_390180644: i32 = 3196;
const FIX_0_541196100: i32 = 4433;
const FIX_0_765366865: i32 = 6270;
const FIX_0_899976223: i32 = 7373;
const FIX_1_175875602: i32 = 9633;
const FIX_1_501321110: i32 = 12299;
const FIX_1_847759065: i32 = 15137;
const FIX_1_961570560: i32 = 16069;
const FIX_2_053119869: i32 = 16819;
const FIX_2_562915447: i32 = 20995;
const FIX_3_072711026: i32 = 25172;

/// One pass of the 1-D transform over d[0..8], each a vector of 8 independent lanes.
#[inline(always)]
fn dct_pass(d: &[V; 8], first: bool) -> [V; 8] {
    let tmp0 = add(d[0], d[7]);
    let tmp7 = sub(d[0], d[7]);
    let tmp1 = add(d[1], d[6]);
    let tmp6 = sub(d[1], d[6]);
    let tmp2 = add(d[2], d[5]);
    let tmp5 = sub(d[2], d[5]);
    let tmp3 = add(d[3], d[4]);
    let tmp4 = sub(d[3], d[4]);

    let tmp10 = add(tmp0, tmp3);
    let tmp13 = sub(tmp0, tmp3);
    let tmp11 = add(tmp1, tmp2);
    let tmp12 = sub(tmp1, tmp2);

    let odd = if first { CONST_BITS - PASS1_BITS } else { CONST_BITS + PASS1_BITS };
    let mut o = [[0i32; 8]; 8];
    if first {
        o[0] = shl(add(tmp10, tmp11), PASS1_BITS);
        o[4] = shl(sub(tmp10, tmp11), PASS1_BITS);
    } else {
        o[0] = descale(add(tmp10, tmp11), PASS1_BITS);
        o[4] = descale(sub(tmp10, tmp11), PASS1_BITS);
    }
    let z1 = mul(add(tmp12, tmp13), FIX_0_541196100);
    o[2] = descale(add(z1, mul(tmp13, FIX_0_765366865)), odd);
    o[6] = descale(add(z1, mul(tmp12, -FIX_1_847759065)), odd);

    let z1 = add(tmp4, tmp7);
    let z2 = add(tmp5, tmp6);
    let z3 = add(tmp4, tmp6);
    let z4 = add(tmp5, tmp7);
    let z5 = mul(add(z3, z4), FIX_1_175875602);

    let tmp4 = mul(tmp4, FIX_0_298631336);
    let tmp5 = mul(tmp5, FIX_2_053119869);
    let tmp6 = mul(tmp6, FIX_3_072711026);
    let tmp7 = mul(tmp7, FIX_1_501321110);
    let z1 = mul(z1, -FIX_0_899976223);
    let z2 = mul(z2, -FIX_2_562915447);
    let z3 = add(mul(z3, -FIX_1_961570560), z5);
    let z4 = add(mul(z4, -FIX_0_390180644), z5);

    o[7] = descale(add(add(tmp4, z1), z3), odd);
    o[5] = descale(add(add(tmp5, z2), z4), odd);
    o[3] = descale(add(add(tmp6, z2), z3), odd);
    o[1] = descale(add(add(tmp7, z1), z4), odd);
    o
}

/// Level shift, DCT and quantise the 8x8 block at `p` (rows `stride` apart).
/// Coefficients come out in natural (row, column) order.
///
/// # Safety
/// Eight rows of eight bytes, `stride` apart, must be readable from `p`.
#[inline(always)]
pub unsafe fn block(p: *const u8, stride: usize, q: &Quant, out: &mut [i16; 64]) {
    let mut rows = [[0i32; 8]; 8];
    for r in 0..8 {
        let line = std::slice::from_raw_parts(p.add(r * stride), 8);
        for c in 0..8 {
            rows[r][c] = line[c] as i32 - 128;
        }
    }
    // Pass 1 works along each row: lane r of vector c is sample (r, c).
    let cols = transpose(&rows);
    let pass1 = dct_pass(&cols, true);
    // Pass 2 works down each column: lane c of vector r is pass-1 output (r, c).
    let back = transpose(&pass1);
    let pass2 = dct_pass(&back, false);
    for r in 0..8 {
        for c in 0..8 {
            let i = r * 8 + c;
            let x = pass2[r][c];
            let n = (x.unsigned_abs() + q.half[i]).wrapping_mul(q.mult[i]) >> q.shift[i];
            let n = n as i32;
            out[i] = (if x < 0 { -n } else { n }) as i16;
        }
    }
}

/// libjpeg's RGB -> YCbCr (jccolor.c), 16-bit fixed point.
#[inline(always)]
pub fn convert_row(rgb: &[u8], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
    for (((p, y), cb), cr) in rgb.chunks_exact(3).zip(y.iter_mut()).zip(cb.iter_mut()).zip(cr.iter_mut()) {
        let (r, g, b) = (p[0] as i32, p[1] as i32, p[2] as i32);
        *y = ((19595 * r + 38470 * g + 7471 * b + 32768) >> 16) as u8;
        *cb = ((-11059 * r - 21709 * g + 32768 * b + (128 << 16) + 32767) >> 16) as u8;
        *cr = ((32768 * r - 27439 * g - 5329 * b + (128 << 16) + 32767) >> 16) as u8;
    }
}

/// The same arithmetic with AVX2 (every step gives the same numbers).
///
/// Everything in here is `unsafe` for one reason: the CPU must have AVX2.
/// What else a function needs is said on it.
#[cfg(target_arch = "x86_64")]
pub mod fast {
    use super::*;
    use std::arch::x86_64::*;

    type M = __m256i;

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn mulc(a: M, c: i32) -> M {
        _mm256_mullo_epi32(a, _mm256_set1_epi32(c))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn descale(a: M, n: i32) -> M {
        _mm256_sra_epi32(_mm256_add_epi32(a, _mm256_set1_epi32(1 << (n - 1))), _mm_cvtsi32_si128(n))
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn transpose(r: &[M; 8]) -> [M; 8] {
        let t0 = _mm256_unpacklo_epi32(r[0], r[1]);
        let t1 = _mm256_unpackhi_epi32(r[0], r[1]);
        let t2 = _mm256_unpacklo_epi32(r[2], r[3]);
        let t3 = _mm256_unpackhi_epi32(r[2], r[3]);
        let t4 = _mm256_unpacklo_epi32(r[4], r[5]);
        let t5 = _mm256_unpackhi_epi32(r[4], r[5]);
        let t6 = _mm256_unpacklo_epi32(r[6], r[7]);
        let t7 = _mm256_unpackhi_epi32(r[6], r[7]);
        let u0 = _mm256_unpacklo_epi64(t0, t2);
        let u1 = _mm256_unpackhi_epi64(t0, t2);
        let u2 = _mm256_unpacklo_epi64(t1, t3);
        let u3 = _mm256_unpackhi_epi64(t1, t3);
        let u4 = _mm256_unpacklo_epi64(t4, t6);
        let u5 = _mm256_unpackhi_epi64(t4, t6);
        let u6 = _mm256_unpacklo_epi64(t5, t7);
        let u7 = _mm256_unpackhi_epi64(t5, t7);
        [
            _mm256_permute2x128_si256(u0, u4, 0x20),
            _mm256_permute2x128_si256(u1, u5, 0x20),
            _mm256_permute2x128_si256(u2, u6, 0x20),
            _mm256_permute2x128_si256(u3, u7, 0x20),
            _mm256_permute2x128_si256(u0, u4, 0x31),
            _mm256_permute2x128_si256(u1, u5, 0x31),
            _mm256_permute2x128_si256(u2, u6, 0x31),
            _mm256_permute2x128_si256(u3, u7, 0x31),
        ]
    }

    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn pass(d: &[M; 8], first: bool) -> [M; 8] {
        let tmp0 = _mm256_add_epi32(d[0], d[7]);
        let tmp7 = _mm256_sub_epi32(d[0], d[7]);
        let tmp1 = _mm256_add_epi32(d[1], d[6]);
        let tmp6 = _mm256_sub_epi32(d[1], d[6]);
        let tmp2 = _mm256_add_epi32(d[2], d[5]);
        let tmp5 = _mm256_sub_epi32(d[2], d[5]);
        let tmp3 = _mm256_add_epi32(d[3], d[4]);
        let tmp4 = _mm256_sub_epi32(d[3], d[4]);

        let tmp10 = _mm256_add_epi32(tmp0, tmp3);
        let tmp13 = _mm256_sub_epi32(tmp0, tmp3);
        let tmp11 = _mm256_add_epi32(tmp1, tmp2);
        let tmp12 = _mm256_sub_epi32(tmp1, tmp2);

        let odd = if first { CONST_BITS - PASS1_BITS } else { CONST_BITS + PASS1_BITS } as i32;
        let (o0, o4) = if first {
            let n = _mm_cvtsi32_si128(PASS1_BITS as i32);
            (_mm256_sll_epi32(_mm256_add_epi32(tmp10, tmp11), n), _mm256_sll_epi32(_mm256_sub_epi32(tmp10, tmp11), n))
        } else {
            (descale(_mm256_add_epi32(tmp10, tmp11), PASS1_BITS as i32), descale(_mm256_sub_epi32(tmp10, tmp11), PASS1_BITS as i32))
        };
        let z1 = mulc(_mm256_add_epi32(tmp12, tmp13), FIX_0_541196100);
        let o2 = descale(_mm256_add_epi32(z1, mulc(tmp13, FIX_0_765366865)), odd);
        let o6 = descale(_mm256_add_epi32(z1, mulc(tmp12, -FIX_1_847759065)), odd);

        let z1 = _mm256_add_epi32(tmp4, tmp7);
        let z2 = _mm256_add_epi32(tmp5, tmp6);
        let z3 = _mm256_add_epi32(tmp4, tmp6);
        let z4 = _mm256_add_epi32(tmp5, tmp7);
        let z5 = mulc(_mm256_add_epi32(z3, z4), FIX_1_175875602);

        let tmp4 = mulc(tmp4, FIX_0_298631336);
        let tmp5 = mulc(tmp5, FIX_2_053119869);
        let tmp6 = mulc(tmp6, FIX_3_072711026);
        let tmp7 = mulc(tmp7, FIX_1_501321110);
        let z1 = mulc(z1, -FIX_0_899976223);
        let z2 = mulc(z2, -FIX_2_562915447);
        let z3 = _mm256_add_epi32(mulc(z3, -FIX_1_961570560), z5);
        let z4 = _mm256_add_epi32(mulc(z4, -FIX_0_390180644), z5);

        let o7 = descale(_mm256_add_epi32(_mm256_add_epi32(tmp4, z1), z3), odd);
        let o5 = descale(_mm256_add_epi32(_mm256_add_epi32(tmp5, z2), z4), odd);
        let o3 = descale(_mm256_add_epi32(_mm256_add_epi32(tmp6, z2), z3), odd);
        let o1 = descale(_mm256_add_epi32(_mm256_add_epi32(tmp7, z1), z4), odd);
        [o0, o1, o2, o3, o4, o5, o6, o7]
    }

    /// Row `row` (0..8) of the block, quantised: the tables hold 64 entries,
    /// and eight are read from `row * 8`.
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn quantise(x: M, q: &Quant, row: usize) -> M {
        let half = _mm256_loadu_si256(q.half.as_ptr().add(row * 8) as *const M);
        let mult = _mm256_loadu_si256(q.mult.as_ptr().add(row * 8) as *const M);
        let shift = _mm256_loadu_si256(q.shift.as_ptr().add(row * 8) as *const M);
        let n = _mm256_srlv_epi32(_mm256_mullo_epi32(_mm256_add_epi32(_mm256_abs_epi32(x), half), mult), shift);
        _mm256_sign_epi32(n, x)
    }

    /// `super::block` with AVX2.
    ///
    /// # Safety
    /// As `super::block`, and the CPU must have AVX2. (Each of the four
    /// stores writes 16 of `out`'s 64 values.)
    #[target_feature(enable = "avx2")]
    #[inline]
    pub unsafe fn block(p: *const u8, stride: usize, q: &Quant, out: &mut [i16; 64]) {
        let centre = _mm256_set1_epi32(128);
        let mut rows = [_mm256_setzero_si256(); 8];
        for r in 0..8 {
            let line = _mm_loadl_epi64(p.add(r * stride) as *const __m128i);
            rows[r] = _mm256_sub_epi32(_mm256_cvtepu8_epi32(line), centre);
        }
        let pass1 = pass(&transpose(&rows), true);
        let pass2 = pass(&transpose(&pass1), false);
        for r in (0..8).step_by(2) {
            let pair = _mm256_packs_epi32(quantise(pass2[r], q, r), quantise(pass2[r + 1], q, r + 1));
            let pair = _mm256_permute4x64_epi64(pair, 0b11_01_10_00);
            _mm256_storeu_si256(out.as_mut_ptr().add(r * 8) as *mut M, pair);
        }
    }

    /// The low byte of each of the eight lanes to `to[..8]`.
    #[target_feature(enable = "avx2")]
    #[inline]
    unsafe fn store8(to: *mut u8, v: M) {
        let words = _mm256_packus_epi32(v, v);
        let bytes = _mm256_packus_epi16(words, words);
        let both = _mm_unpacklo_epi32(_mm256_castsi256_si128(bytes), _mm256_extracti128_si256(bytes, 1));
        _mm_storel_epi64(to as *mut __m128i, both);
    }

    /// `super::convert_row` with AVX2, eight pixels at a time.
    ///
    /// # Safety
    /// The CPU must have AVX2. (The slices are checked: a step is only taken
    /// when all 24 bytes of its eight pixels, and eight bytes of each plane,
    /// lie inside them.)
    #[target_feature(enable = "avx2")]
    #[inline]
    pub unsafe fn convert_row(rgb: &[u8], y: &mut [u8], cb: &mut [u8], cr: &mut [u8]) {
        let n = (rgb.len() / 3).min(y.len()).min(cb.len()).min(cr.len());
        let z = -128i8;
        let r_lo = _mm_setr_epi8(0, 3, 6, 9, 12, 15, z, z, z, z, z, z, z, z, z, z);
        let r_hi = _mm_setr_epi8(z, z, z, z, z, z, 10, 13, z, z, z, z, z, z, z, z);
        let g_lo = _mm_setr_epi8(1, 4, 7, 10, 13, z, z, z, z, z, z, z, z, z, z, z);
        let g_hi = _mm_setr_epi8(z, z, z, z, z, 8, 11, 14, z, z, z, z, z, z, z, z);
        let b_lo = _mm_setr_epi8(2, 5, 8, 11, 14, z, z, z, z, z, z, z, z, z, z, z);
        let b_hi = _mm_setr_epi8(z, z, z, z, z, 9, 12, 15, z, z, z, z, z, z, z, z);
        let round = _mm256_set1_epi32(32768);
        let chroma = _mm256_set1_epi32((128 << 16) + 32767);
        let mut x = 0;
        while x + 8 <= n {
            // 24 bytes from `p`, as two overlapping loads of 16.
            let p = rgb.as_ptr().add(x * 3);
            let lo = _mm_loadu_si128(p as *const __m128i);
            let hi = _mm_loadu_si128(p.add(8) as *const __m128i);
            let r = _mm256_cvtepu8_epi32(_mm_or_si128(_mm_shuffle_epi8(lo, r_lo), _mm_shuffle_epi8(hi, r_hi)));
            let g = _mm256_cvtepu8_epi32(_mm_or_si128(_mm_shuffle_epi8(lo, g_lo), _mm_shuffle_epi8(hi, g_hi)));
            let b = _mm256_cvtepu8_epi32(_mm_or_si128(_mm_shuffle_epi8(lo, b_lo), _mm_shuffle_epi8(hi, b_hi)));
            let yy = _mm256_add_epi32(_mm256_add_epi32(mulc(r, 19595), mulc(g, 38470)), _mm256_add_epi32(mulc(b, 7471), round));
            let bb = _mm256_add_epi32(
                _mm256_sub_epi32(_mm256_slli_epi32(b, 15), _mm256_add_epi32(mulc(r, 11059), mulc(g, 21709))),
                chroma,
            );
            let rr = _mm256_add_epi32(
                _mm256_sub_epi32(_mm256_slli_epi32(r, 15), _mm256_add_epi32(mulc(g, 27439), mulc(b, 5329))),
                chroma,
            );
            store8(y.as_mut_ptr().add(x), _mm256_srai_epi32(yy, 16));
            store8(cb.as_mut_ptr().add(x), _mm256_srai_epi32(bb, 16));
            store8(cr.as_mut_ptr().add(x), _mm256_srai_epi32(rr, 16));
            x += 8;
        }
        super::convert_row(&rgb[x * 3..], &mut y[x..n], &mut cb[x..n], &mut cr[x..n]);
    }
}
