/*
 * Added by Deep Field Viewer (dfv_engine) to its vendored copy of zune-jpeg
 * 0.5.15; same licences as the rest of this crate (MIT, Apache-2.0 or Zlib).
 */

//! YCbCr to RGB exactly as libjpeg's `ycc_rgb_convert` (jdcolor.c) does it:
//! 16-bit fixed-point tables, rounded once, then clamped. zune's own
//! conversion uses 14 bits and differs from it by 1 now and then.

use core::convert::TryInto;

const SCALEBITS: u32 = 16;
const ONE_HALF: i32 = 1 << (SCALEBITS - 1);

/// `FIX(x)`: `(x * 65536 + 0.5)` truncated.
const FIX_1_40200: i32 = 91881;
const FIX_1_77200: i32 = 116130;
const FIX_0_71414: i32 = 46802;
const FIX_0_34414: i32 = 22554;

/// One pixel: (y, cb, cr) in 0..=255 to (r, g, b).
#[inline(always)]
pub fn ycc_to_rgb(y: i32, cb: i32, cr: i32) -> [u8; 3] {
    let (cb, cr) = (cb - 128, cr - 128);
    let r = y + ((FIX_1_40200 * cr + ONE_HALF) >> SCALEBITS);
    let g = y + ((-FIX_0_34414 * cb + ONE_HALF - FIX_0_71414 * cr) >> SCALEBITS);
    let b = y + ((FIX_1_77200 * cb + ONE_HALF) >> SCALEBITS);
    [r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8]
}

/// 16 pixels, lane by lane (so that the compiler can do the lanes at once).
#[inline(always)]
fn convert16(y: &[i16; 16], cb: &[i16; 16], cr: &[i16; 16], out: &mut [u8; 48]) {
    let mut r = [0i32; 16];
    let mut g = [0i32; 16];
    let mut b = [0i32; 16];
    for i in 0..16 {
        let (yy, cbb, crr) = (i32::from(y[i]), i32::from(cb[i]) - 128, i32::from(cr[i]) - 128);
        r[i] = (yy + ((FIX_1_40200 * crr + ONE_HALF) >> SCALEBITS)).clamp(0, 255);
        g[i] = (yy + ((-FIX_0_34414 * cbb + ONE_HALF - FIX_0_71414 * crr) >> SCALEBITS)).clamp(0, 255);
        b[i] = (yy + ((FIX_1_77200 * cbb + ONE_HALF) >> SCALEBITS)).clamp(0, 255);
    }
    for i in 0..16 {
        out[3 * i] = r[i] as u8;
        out[3 * i + 1] = g[i] as u8;
        out[3 * i + 2] = b[i] as u8;
    }
}

fn slot<'a>(output: &'a mut [u8], pos: &usize) -> &'a mut [u8; 48] {
    let (_, output_position) = output.split_at_mut(*pos);
    output_position
        .get_mut(0..48)
        .expect("Slice to small cannot write")
        .try_into()
        .unwrap()
}

/// zune's 16-pixel colour-conversion slot, RGB out (48 bytes at `*pos`).
pub fn ycbcr_to_rgb_libjpeg(
    y: &[i16; 16], cb: &[i16; 16], cr: &[i16; 16], output: &mut [u8], pos: &mut usize
) {
    convert16(y, cb, cr, slot(output, pos));
    *pos += 48;
}

/// The same, compiled for AVX2 (same arithmetic, same results).
///
/// # Safety
/// The CPU must have AVX2.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
pub unsafe fn ycbcr_to_rgb_libjpeg_avx2(
    y: &[i16; 16], cb: &[i16; 16], cr: &[i16; 16], output: &mut [u8], pos: &mut usize
) {
    convert16(y, cb, cr, slot(output, pos));
    *pos += 48;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixteen_at_once_as_one_by_one() {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as i16
        };
        for _ in 0..500 {
            let y: [i16; 16] = core::array::from_fn(|_| next());
            let cb: [i16; 16] = core::array::from_fn(|_| next());
            let cr: [i16; 16] = core::array::from_fn(|_| next());
            let mut a = [0u8; 48];
            let mut pos = 0;
            ycbcr_to_rgb_libjpeg(&y, &cb, &cr, &mut a, &mut pos);
            assert_eq!(pos, 48);
            for i in 0..16 {
                let want = ycc_to_rgb(i32::from(y[i]), i32::from(cb[i]), i32::from(cr[i]));
                assert_eq!(a[3 * i..3 * i + 3], want);
            }
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if std::is_x86_feature_detected!("avx2") {
                let mut b = [0u8; 48];
                let mut pos = 0;
                unsafe { ycbcr_to_rgb_libjpeg_avx2(&y, &cb, &cr, &mut b, &mut pos) };
                assert_eq!(a, b);
            }
        }
    }

    #[test]
    fn libjpeg_table_values() {
        // Grey stays grey; the extremes clamp.
        assert_eq!(ycc_to_rgb(100, 128, 128), [100, 100, 100]);
        // G: 255 + ((-22554*127 + 32768 - 46802*127) >> 16) = 255 - 134.
        assert_eq!(ycc_to_rgb(255, 255, 255), [255, 121, 255]);
        assert_eq!(ycc_to_rgb(0, 0, 0), [0, 135, 0]);
        // Cr_r_tab[255] = (91881*127 + 32768) >> 16 = 178.
        assert_eq!(ycc_to_rgb(0, 128, 255)[0], 178);
        // Cb_b_tab[0] = (116130*-128 + 32768) >> 16 = -227 (floor).
        assert_eq!(ycc_to_rgb(250, 0, 128)[2], 23);
    }
}
