/*
 * Added by Deep Field Viewer (dfv_engine) to its vendored copy of zune-jpeg
 * 0.5.15; same licences as the rest of this crate (MIT, Apache-2.0 or Zlib).
 */

//! libjpeg's "slow-but-accurate" integer IDCT (`jpeg_idct_islow`, jidctint.c),
//! bit for bit, so that pixels match what libjpeg-turbo (libvips, Pillow)
//! gives within the rounding of upsampling. zune's own IDCT (after stb_image)
//! differs from it by 1 in about 0.4 % of samples, which after colour
//! conversion reaches 3 levels.
//!
//! - Input: a dequantised block in natural order (row-major), as zune passes
//!   it. It is only read, so the caller's contract (the block is all zero
//!   outside the coefficients it wrote) still holds on return.
//! - Output: 8 rows of 8 samples, `stride` apart, level-shifted by 128 and
//!   clamped to 0..=255, as libjpeg-turbo's SIMD versions clamp (they are bit
//!   exact with jidctint.c for every in-range result).
//! - Arithmetic is 32-bit and wraps, like `JLONG` on Windows.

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

#[inline(always)]
fn descale(x: i32, n: u32) -> i32 {
    x.wrapping_add(1 << (n - 1)) >> n
}

/// One 1-D pass over 8 inputs, each a lane array (`v[k][lane]`), giving
/// the 8 outputs before descaling, in libjpeg's order. Written lane by lane
/// so that the compiler can do the lanes at once (see `idct_islow_avx2`).
#[inline(always)]
fn pass<const N: usize>(v: &[[i32; N]; 8]) -> [[i32; N]; 8] {
    let mut out = [[0i32; N]; 8];
    for l in 0..N {
        // Even part.
        let (z2, z3) = (v[2][l], v[6][l]);
        let z1 = z2.wrapping_add(z3).wrapping_mul(FIX_0_541196100);
        let tmp2 = z1.wrapping_add(z3.wrapping_mul(-FIX_1_847759065));
        let tmp3 = z1.wrapping_add(z2.wrapping_mul(FIX_0_765366865));
        let (z2, z3) = (v[0][l], v[4][l]);
        let tmp0 = z2.wrapping_add(z3).wrapping_shl(CONST_BITS);
        let tmp1 = z2.wrapping_sub(z3).wrapping_shl(CONST_BITS);
        let tmp10 = tmp0.wrapping_add(tmp3);
        let tmp13 = tmp0.wrapping_sub(tmp3);
        let tmp11 = tmp1.wrapping_add(tmp2);
        let tmp12 = tmp1.wrapping_sub(tmp2);
        // Odd part.
        let (mut t0, mut t1, mut t2, mut t3) = (v[7][l], v[5][l], v[3][l], v[1][l]);
        let mut z1 = t0.wrapping_add(t3);
        let mut z2 = t1.wrapping_add(t2);
        let mut z3 = t0.wrapping_add(t2);
        let mut z4 = t1.wrapping_add(t3);
        let z5 = z3.wrapping_add(z4).wrapping_mul(FIX_1_175875602);
        t0 = t0.wrapping_mul(FIX_0_298631336);
        t1 = t1.wrapping_mul(FIX_2_053119869);
        t2 = t2.wrapping_mul(FIX_3_072711026);
        t3 = t3.wrapping_mul(FIX_1_501321110);
        z1 = z1.wrapping_mul(-FIX_0_899976223);
        z2 = z2.wrapping_mul(-FIX_2_562915447);
        z3 = z3.wrapping_mul(-FIX_1_961570560);
        z4 = z4.wrapping_mul(-FIX_0_390180644);
        z3 = z3.wrapping_add(z5);
        z4 = z4.wrapping_add(z5);
        t0 = t0.wrapping_add(z1).wrapping_add(z3);
        t1 = t1.wrapping_add(z2).wrapping_add(z4);
        t2 = t2.wrapping_add(z2).wrapping_add(z3);
        t3 = t3.wrapping_add(z1).wrapping_add(z4);
        out[0][l] = tmp10.wrapping_add(t3);
        out[1][l] = tmp11.wrapping_add(t2);
        out[2][l] = tmp12.wrapping_add(t1);
        out[3][l] = tmp13.wrapping_add(t0);
        out[4][l] = tmp13.wrapping_sub(t0);
        out[5][l] = tmp12.wrapping_sub(t1);
        out[6][l] = tmp11.wrapping_sub(t2);
        out[7][l] = tmp10.wrapping_sub(t3);
    }
    out
}

/// The IDCT itself: both passes on all 8 lanes at once.
#[inline(always)]
fn islow(in_vector: &[i32; 64], out_vector: &mut [i16], stride: usize) {
    // Pass 1: columns. Row k of the block is input k, the 8 columns its lanes;
    // results are scaled up by 2**PASS1_BITS.
    let rows: [[i32; 8]; 8] = core::array::from_fn(|k| in_vector[8 * k..8 * k + 8].try_into().unwrap());
    let mut ws = pass(&rows);
    for r in ws.iter_mut() {
        for x in r.iter_mut() {
            *x = descale(*x, CONST_BITS - PASS1_BITS);
        }
    }
    // ws[k][col] is row k, column col. Pass 2: rows, so column c is input c
    // and the 8 rows are the lanes.
    let cols: [[i32; 8]; 8] = core::array::from_fn(|c| core::array::from_fn(|r| ws[r][c]));
    let out = pass(&cols);
    // out[k][row]: row `row`, column k; descaled by 2**(PASS1_BITS + 3) more,
    // level-shifted, clamped.
    for row in 0..8 {
        let o = &mut out_vector[row * stride..row * stride + 8];
        for k in 0..8 {
            let x = descale(out[k][row], CONST_BITS + PASS1_BITS + 3).wrapping_add(128);
            o[k] = x.clamp(0, 255) as i16;
        }
    }
}

/// `jpeg_idct_islow` on a dequantised block (see the module notes).
pub fn idct_islow(in_vector: &mut [i32; 64], out_vector: &mut [i16], stride: usize) {
    islow(in_vector, out_vector, stride);
}

/// The same, compiled for AVX2 (the lanes become vector registers; the
/// arithmetic, and so every result, is the same).
///
/// # Safety
/// The CPU must have AVX2.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
pub unsafe fn idct_islow_avx2(in_vector: &mut [i32; 64], out_vector: &mut [i16], stride: usize) {
    islow(in_vector, out_vector, stride);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A straightforward double-precision IDCT, for a sanity bound.
    fn float_idct(block: &[i32; 64]) -> [f64; 64] {
        let mut out = [0.0; 64];
        for y in 0..8 {
            for x in 0..8 {
                let mut s = 0.0;
                for v in 0..8 {
                    for u in 0..8 {
                        let cu = if u == 0 { core::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
                        let cv = if v == 0 { core::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
                        s += cu * cv * block[8 * v + u] as f64
                            * (((2 * x + 1) as f64 * u as f64 * core::f64::consts::PI) / 16.0).cos()
                            * (((2 * y + 1) as f64 * v as f64 * core::f64::consts::PI) / 16.0).cos();
                    }
                }
                out[8 * y + x] = s / 4.0 + 128.0;
            }
        }
        out
    }

    #[test]
    fn dc_only_matches_zunes_exact_shortcut() {
        for dc in [-1024, -100, -9, -4, -3, 0, 3, 4, 5, 100, 1016, 1023] {
            let mut b = [0i32; 64];
            b[0] = dc;
            let mut out = [0i16; 64];
            idct_islow(&mut b, &mut out, 8);
            let want = (((dc + 4) >> 3) + 128).clamp(0, 255) as i16;
            assert!(out.iter().all(|&o| o == want), "dc {dc}");
            assert_eq!(b[0], dc, "the input is left as it was");
        }
    }

    #[test]
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fn avx2_build_gives_the_same_samples() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let mut seed = 99u32;
        for _ in 0..2000 {
            let mut b = [0i32; 64];
            for c in b.iter_mut() {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *c = ((seed >> 8) % 4001) as i32 - 2000;
            }
            let (mut x, mut y) = ([0i16; 64], [0i16; 64]);
            idct_islow(&mut b, &mut x, 8);
            unsafe { idct_islow_avx2(&mut b, &mut y, 8) };
            assert_eq!(x, y);
        }
    }

    #[test]
    fn close_to_the_exact_transform() {
        let mut seed = 12345u32;
        for _ in 0..500 {
            let mut b = [0i32; 64];
            for c in b.iter_mut().take(20) {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                *c = ((seed >> 16) % 200) as i32 - 100;
            }
            let f = float_idct(&b);
            let mut out = [0i16; 64];
            idct_islow(&mut b.clone(), &mut out, 8);
            for i in 0..64 {
                let want = f[i].round().clamp(0.0, 255.0);
                assert!((out[i] as f64 - want).abs() <= 1.0, "{} vs {}", out[i], f[i]);
            }
        }
    }
}
