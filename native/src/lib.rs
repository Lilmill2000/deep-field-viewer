//! dfv_core.dll: the inner loops of Deep Field Viewer that are worth doing
//! natively. Called from imaging.py through ctypes, which releases Python's
//! lock for the length of each call, so many bands are worked on at once.
//! The app runs without this DLL, only slower (see imaging._half).

/// Half-size copy of an 8-bit RGB image: each output pixel is the rounded mean
/// of a 2x2 block, `(a + b + c + d + 2) >> 2`.
///
/// # Safety
/// `src` must hold `2 * out_h` rows of `2 * out_w` pixels, `src_stride` bytes
/// apart; `dst` must have room for `out_h` rows of `out_w` pixels,
/// `dst_stride` bytes apart. The two must not overlap.
#[no_mangle]
pub unsafe extern "C" fn dfv_half_rgb8(
    src: *const u8,
    src_stride: isize,
    dst: *mut u8,
    dst_stride: isize,
    out_w: i32,
    out_h: i32,
) {
    if src.is_null() || dst.is_null() || out_w <= 0 || out_h <= 0 {
        return;
    }
    let w = out_w as usize;
    for y in 0..out_h as isize {
        let top = std::slice::from_raw_parts(src.offset(2 * y * src_stride), w * 6);
        let bottom = std::slice::from_raw_parts(src.offset((2 * y + 1) * src_stride), w * 6);
        let out = std::slice::from_raw_parts_mut(dst.offset(y * dst_stride), w * 3);
        half_row(top, bottom, out);
    }
}

#[inline]
fn half_row(top: &[u8], bottom: &[u8], out: &mut [u8]) {
    for ((o, t), b) in out.chunks_exact_mut(3).zip(top.chunks_exact(6)).zip(bottom.chunks_exact(6)) {
        o[0] = ((t[0] as u16 + t[3] as u16 + b[0] as u16 + b[3] as u16 + 2) >> 2) as u8;
        o[1] = ((t[1] as u16 + t[4] as u16 + b[1] as u16 + b[4] as u16 + 2) >> 2) as u8;
        o[2] = ((t[2] as u16 + t[5] as u16 + b[2] as u16 + b[5] as u16 + 2) >> 2) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_matches_the_definition() {
        for (w, h) in [(1usize, 1usize), (2, 3), (5, 2), (17, 9), (64, 4)] {
            let src: Vec<u8> = (0..w * 2 * h * 2 * 3).map(|i| (i * 37 % 251) as u8).collect();
            let mut out = vec![0u8; w * h * 3];
            unsafe { dfv_half_rgb8(src.as_ptr(), (w * 6) as isize, out.as_mut_ptr(), (w * 3) as isize, w as i32, h as i32) };
            for y in 0..h {
                for x in 0..w {
                    for c in 0..3 {
                        let at = |yy: usize, xx: usize| src[(yy * w * 2 + xx) * 3 + c] as u32;
                        let want = (at(2 * y, 2 * x) + at(2 * y, 2 * x + 1) + at(2 * y + 1, 2 * x) + at(2 * y + 1, 2 * x + 1) + 2) >> 2;
                        assert_eq!(out[(y * w + x) * 3 + c] as u32, want);
                    }
                }
            }
        }
    }
}
