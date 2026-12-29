//! What the loops of unfilter.rs do in every step, with NEON.

use std::arch::aarch64::*;

/// Eight bytes at `p`, one to a 16-bit lane.
///
/// # Safety
/// `p[..8]` must be readable.
#[inline(always)]
pub unsafe fn lanes(p: *const u8) -> uint16x8_t {
    vmovl_u8(vld1_u8(p))
}

/// Lanes that are all zero.
///
/// # Safety
/// None is needed, here and below: every 64-bit Arm has NEON.
#[inline(always)]
pub unsafe fn zeros() -> uint16x8_t {
    vdupq_n_u16(0)
}

/// The eight lanes, none above 255, as bytes to `p`.
///
/// # Safety
/// `p[..8]` must be writable.
#[inline(always)]
pub unsafe fn store(p: *mut u8, d: uint16x8_t) {
    vst1_u8(p, vmovn_u16(d))
}

/// Added in 8 bits: the high halves stay zero.
#[inline(always)]
unsafe fn add(a: uint16x8_t, b: uint16x8_t) -> uint16x8_t {
    vreinterpretq_u16_u8(vaddq_u8(vreinterpretq_u8_u16(a), vreinterpretq_u8_u16(b)))
}

/// One pixel of Average: x + ((a + b) >> 1), in 8 bits.
///
/// # Safety
/// See `zeros`.
#[inline(always)]
pub unsafe fn avg_step(a: uint16x8_t, b: uint16x8_t, x: uint16x8_t) -> uint16x8_t {
    add(x, vhaddq_u16(a, b))
}

/// One pixel of Paeth, as `paeth_step` of unfilter.rs has it (and `paeth_part`
/// explains it). (`_BLEND`: there are blends, as always here.)
///
/// # Safety
/// See `zeros`.
#[inline(always)]
pub unsafe fn paeth_step<const _BLEND: bool>(a: uint16x8_t, b: uint16x8_t, c: uint16x8_t, x: uint16x8_t) -> uint16x8_t {
    let signed = |v| vreinterpretq_s16_u16(v);
    let k = vsubq_s16(signed(vmulq_n_u16(c, 3)), signed(b));
    let t = vsubq_s16(k, signed(b));
    let lo = vminq_s16(signed(b), t);
    let hi = vmaxq_s16(signed(b), t);
    let s = vcgtq_u16(c, b); // b < c, as a mask: -1
    let q = vshrq_n_s16::<1>(vsubq_s16(vsubq_s16(k, vdupq_n_s16(1)), signed(s)));
    let (xb, xc) = (add(x, b), add(x, c));
    let above = vbslq_u16(s, xc, xb); // for a > q
    let below = vbslq_u16(s, xb, xc);
    // from here on everything waits for a
    let inside = vandq_u16(vcgtq_s16(signed(a), lo), vcgtq_s16(hi, signed(a)));
    let bc = vbslq_u16(vcgtq_s16(signed(a), q), above, below);
    vbslq_u16(inside, bc, add(x, a))
}
