//! The passes of `int8.rs` with NEON: the same sums. A weight is multiplied into four samples
//! by one instruction, which adds them up too, so there are no pairs to be made; that two
//! weights lie in an i32, the first the lower, is two lanes of a register here.

use super::Tiled;
use std::arch::aarch64::*;

/// `columns_avx2`: 32 samples at a time, then 16.
#[inline(always)]
pub(super) unsafe fn columns(rows: &[(*const u8, *const u8)], pw: &[i32], out: *mut i16, wide: usize) -> usize {
    let mut x = 0;
    while x + 32 <= wide {
        some::<2, 4>(rows, pw, x, out);
        x += 32;
    }
    if x + 16 <= wide {
        some::<1, 2>(rows, pw, x, out);
        x += 16;
    }
    x
}

/// The sums of `N` times 16 samples from the column `x` on, by halves of these (`M` is `2 * N`).
#[inline(always)]
unsafe fn some<const N: usize, const M: usize>(rows: &[(*const u8, *const u8)], pw: &[i32], x: usize, out: *mut i16) {
    let mut sums = [[vdupq_n_s32(0); 2]; M];
    for (&(pa, pb), w) in rows.iter().zip(pw) {
        let w = vreinterpret_s16_s32(vld1_dup_s32(w));
        for n in 0..N {
            let (a, b) = (vld1q_u8(pa.add(x + 16 * n)), vld1q_u8(pb.add(x + 16 * n)));
            let low = |v| vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(v)));
            let high = |v| vreinterpretq_s16_u16(vmovl_high_u8(v));
            for (s, (a, b)) in sums[2 * n..].iter_mut().zip([(low(a), low(b)), (high(a), high(b))]) {
                s[0] = vmlal_lane_s16::<1>(vmlal_lane_s16::<0>(s[0], vget_low_s16(a), w), vget_low_s16(b), w);
                s[1] = vmlal_high_lane_s16::<1>(vmlal_high_lane_s16::<0>(s[1], a, w), b, w);
            }
        }
    }
    for (n, s) in sums.iter().enumerate() {
        vst1q_s16(out.add(x + 8 * n), vqrshrn_high_n_s32::<8>(vqrshrn_n_s32::<8>(s[0]), s[1]));
    }
}

/// Outputs `span` of row `y`, whole eights of `IntWindows::halves`, as `along` makes them. Each
/// colour has two planes here, one of the samples that a window's first weight and every other
/// one is for, one of those between them: neighbours in either are neighbours of the output.
#[inline(always)]
pub(super) unsafe fn halved<const WIDE: bool>(with: &Tiled, c0: u32, y: u32, line: &[i16], planes: &mut [i16], span: (u32, u32)) {
    let (first, n_taps, pw) = with.across.of(span.0);
    let wide = (span.1 - span.0) as usize * 2 + n_taps as usize; // (source pixels)
    let room = planes.len() / 6;
    // (Read are whole sixteens of pixels but for the last, which may be eight; written as many.)
    assert!(room >= wide / 2 + 8 && line.len() >= ((first - c0) as usize + wide) * 3 + 24);
    let from = line.as_ptr().add((first - c0) as usize * 3);
    let to = planes.as_mut_ptr();
    let mut x = 0;
    while x + 8 < wide {
        let (a, b) = (vld3q_s16(from.add(3 * x)), vld3q_s16(from.add(3 * x + 24)));
        for (c, (a, b)) in [(a.0, b.0), (a.1, b.1), (a.2, b.2)].into_iter().enumerate() {
            vst1q_s16(to.add(2 * c * room + x / 2), vuzp1q_s16(a, b));
            vst1q_s16(to.add((2 * c + 1) * room + x / 2), vuzp2q_s16(a, b));
        }
        x += 16;
    }
    if x < wide {
        let a = vld3q_s16(from.add(3 * x));
        for (c, a) in [a.0, a.1, a.2].into_iter().enumerate() {
            vst1_s16(to.add(2 * c * room + x / 2), vget_low_s16(vuzp1q_s16(a, a)));
            vst1_s16(to.add((2 * c + 1) * room + x / 2), vget_low_s16(vuzp2q_s16(a, a)));
        }
    }
    let mut d = with.dst.row_ptr(y).add(span.0 as usize * 3) as *mut u8;
    for o in (0..(span.1 - span.0) as usize).step_by(8) {
        let eight = |c: usize| {
            let (even, odd) = (to.add(2 * c * room + o) as *const i16, to.add((2 * c + 1) * room + o) as *const i16);
            let mut s = [vdupq_n_s32(1 << 19); 2];
            for (k, w) in pw.iter().enumerate() {
                let w = vreinterpret_s16_s32(vld1_dup_s32(w));
                let (a, b) = (vld1q_s16(even.add(k)), vld1q_s16(odd.add(k)));
                s[0] = vmlal_lane_s16::<1>(vmlal_lane_s16::<0>(s[0], vget_low_s16(a), w), vget_low_s16(b), w);
                s[1] = vmlal_high_lane_s16::<1>(vmlal_high_lane_s16::<0>(s[1], a, w), b, w);
            }
            clipped(s)
        };
        vst3_u8(d, uint8x8x3_t(eight(0), eight(1), eight(2)));
        d = d.add(24);
    }
}

/// `s >> 20`, held within 0 to 255: by 16 in taking the upper halves, then by 4.
#[inline(always)]
unsafe fn clipped(s: [int32x4_t; 2]) -> uint8x8_t {
    vqshrun_n_s16::<4>(vuzp2q_s16(vreinterpretq_s16_s32(s[0]), vreinterpretq_s16_s32(s[1])))
}

/// Outputs `span` of the tile's row `y` from its sums in `line`, whose first is column `c0`'s: one
/// pixel's worth of taps per multiply-add, four lanes a pixel (the fourth is not a colour),
/// rounded and clipped once.
#[inline(always)]
pub(super) unsafe fn along(with: &Tiled, c0: u32, y: u32, line: &[i16], span: (u32, u32)) {
    let d = with.dst.row_ptr(y);
    for ox in span.0..span.1 {
        let (first, n_taps, pw) = with.across.of(ox);
        let mut p = line.as_ptr().add((first - c0) as usize * 3);
        let mut s = [vdupq_n_s32(1 << 19), vdupq_n_s32(0)];
        // Four taps a step, two to a sum, so that none waits for the one before.
        let mut w = pw.as_ptr() as *const i16;
        let mut left = n_taps;
        while left >= 4 {
            let by = vld1_s16(w);
            s[0] = vmlal_lane_s16::<0>(s[0], vld1_s16(p), by);
            s[1] = vmlal_lane_s16::<1>(s[1], vld1_s16(p.add(3)), by);
            s[0] = vmlal_lane_s16::<2>(s[0], vld1_s16(p.add(6)), by);
            s[1] = vmlal_lane_s16::<3>(s[1], vld1_s16(p.add(9)), by);
            (p, w, left) = (p.add(12), w.add(4), left - 4);
        }
        while left > 0 {
            s[0] = vmlal_s16(s[0], vld1_s16(p), vld1_dup_s16(w));
            (p, w, left) = (p.add(3), w.add(1), left - 1);
        }
        let sum = vaddq_s32(s[0], s[1]);
        let px = vget_lane_u32::<0>(vreinterpret_u32_u8(clipped([sum, sum])));
        let o = d.add(ox as usize * 3);
        (o as *mut u16).write_unaligned(px as u16);
        *o.add(2) = (px >> 16) as u8;
    }
}
