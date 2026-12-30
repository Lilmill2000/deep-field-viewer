//! Colour conversion, the forward DCT and quantisation, with libjpeg's
//! arithmetic step for step (jccolor.c, jfdctint.c "islow", jcdctmgr.c), so
//! the coefficients are the ones libjpeg-turbo gets. These are the plain loops,
//! which say what comes out; `lanes.rs` has the ones that are used.

pub const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Division by (q * 8) with rounding, in numbers of 16 bits: with `half`
/// added, the high halves of two products after each other.
#[repr(align(16))]
pub struct Quant {
    pub half: [u16; 64],
    pub mult: [u16; 64],
    pub scale: [u16; 64],
    /// The same in fewer steps, for Arm: `half`, and `n * mult15 >> 15 << shift15`.
    #[cfg(any(test, target_arch = "aarch64"))]
    pub half15: [i16; 64],
    #[cfg(any(test, target_arch = "aarch64"))]
    pub mult15: [i16; 64],
    #[cfg(any(test, target_arch = "aarch64"))]
    pub shift15: [i16; 64],
}

impl Quant {
    /// `zz`: 64 quantiser values in zigzag order, as a DQT segment stores them.
    pub fn new(zz: &[u8]) -> Quant {
        let mut q = Quant {
            half: [0; 64],
            mult: [0; 64],
            scale: [0; 64],
            #[cfg(any(test, target_arch = "aarch64"))]
            half15: [0; 64],
            #[cfg(any(test, target_arch = "aarch64"))]
            mult15: [0; 64],
            #[cfg(any(test, target_arch = "aarch64"))]
            shift15: [0; 64],
        };
        for i in 0..64 {
            // libjpeg's DCT leaves its output 8 times too big; the divisor takes that out.
            let d = (zz[i].max(1) as u32) * 8;
            let shift = 31 - d.leading_zeros();
            // ceil(2^(16 + shift) / d): exact for every numerator below 2^15, and DCT
            // output stays below that. (Of a power of two it is 2^16: half of that then.)
            let mult = (1u32 << (16 + shift)).div_ceil(d);
            let (mult, shift) = if mult > 0xFFFF { (mult / 2, shift - 1) } else { (mult, shift) };
            let nat = ZIGZAG[i];
            q.half[nat] = (d / 2) as u16;
            q.mult[nat] = mult as u16;
            q.scale[nat] = 1 << (16 - shift);
            #[cfg(any(test, target_arch = "aarch64"))]
            {
                // ceil(2^(15 + shift) / d): exact for every numerator below 2^14, and no output
                // with its half is over 8192 + 1020 and a few. (Of a power of two as above.)
                let shift = 31 - d.leading_zeros();
                let mult = (1u32 << (15 + shift)).div_ceil(d);
                let (mult, shift) = if mult > 0x7FFF { (mult / 2, shift - 1) } else { (mult, shift) };
                q.half15[nat] = (d / 2) as i16;
                q.mult15[nat] = mult as i16;
                q.shift15[nat] = -(shift as i16);
            }
        }
        q
    }
}

// jfdctint.c's constants, with 13 bits behind the point.
pub const FIX_0_298631336: i32 = 2446;
pub const FIX_0_390180644: i32 = 3196;
pub const FIX_0_541196100: i32 = 4433;
pub const FIX_0_765366865: i32 = 6270;
pub const FIX_0_899976223: i32 = 7373;
pub const FIX_1_175875602: i32 = 9633;
pub const FIX_1_501321110: i32 = 12299;
pub const FIX_1_847759065: i32 = 15137;
pub const FIX_1_961570560: i32 = 16069;
pub const FIX_2_053119869: i32 = 16819;
pub const FIX_2_562915447: i32 = 20995;
pub const FIX_3_072711026: i32 = 25172;

/// The transform as jfdctint.c has it. (The programs that are shipped use the one in
/// `lanes.rs`; its test holds it against this.)
#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
mod plain {
    use super::*;

    const CONST_BITS: u32 = 13;
    const PASS1_BITS: u32 = 2;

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
                let n = ((x.unsigned_abs() + q.half[i] as u32) * q.mult[i] as u32) >> 16;
                let n = ((n * q.scale[i] as u32) >> 16) as i32;
                out[i] = (if x < 0 { -n } else { n }) as i16;
            }
        }
    }
}
#[cfg(any(test, not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
pub use plain::block;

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

/// The colours at half the width, made of the row `a` or of `a` and the one
/// below it (jcsample.c, h2v1 and h2v2): the bias goes 0, 1 or 1, 2 from sample to sample.
#[inline(always)]
pub fn shrink_row(a: &[u8], b: Option<&[u8]>, out: &mut [u8]) {
    match b {
        Some(b) => {
            for (x, ((o, a), b)) in out.iter_mut().zip(a.chunks_exact(2)).zip(b.chunks_exact(2)).enumerate() {
                *o = ((a[0] as u32 + a[1] as u32 + b[0] as u32 + b[1] as u32 + 1 + (x as u32 & 1)) >> 2) as u8;
            }
        }
        None => {
            for (x, (o, a)) in out.iter_mut().zip(a.chunks_exact(2)).enumerate() {
                *o = ((a[0] as u32 + a[1] as u32 + (x as u32 & 1)) >> 1) as u8;
            }
        }
    }
}
