/*
 * Added by Deep Field Viewer (dfv_engine) to its vendored copy of zune-jpeg
 * 0.5.15; same licences as the rest of this crate (MIT, Apache-2.0 or Zlib).
 */

//! DFV CHANGE (new module, PHASE6_DESIGN 3, P6-N3a): stage two's arithmetic for
//! dfv_engine's own JPEG decoders, a row at a time and in bytes: libjpeg's
//! `islow` IDCT, its "fancy" upsampling and its `ycc_rgb_convert`, bit for bit
//! those of [`crate::idct::islow`] and [`crate::color_convert::libjpeg`].
//!
//! One text for every instruction set of x86-64: [`Lanes`] has what differs, for
//! SSE2 (every one has it), SSE4.1 and SSSE3 (the same, with the steps that SSE2
//! has to go about: P6-R5x) and AVX2 (the same on two blocks at once, one in each
//! half of a register). 64-bit Arm has a text of its own (`neon`, P6-R5n), as its
//! instructions ask for another order of things. Elsewhere the plain code runs.
//!
//! **Why 16 bits give what 32 do.** The IDCT is a sum of input times constant,
//! rounded once in each pass. The products and sums are made in 32 bits here
//! too; the inputs of a pass are held in 16. So all is equal as long as no
//! dequantised coefficient and no result of the first pass is over 16383 (then
//! no sum of the 32-bit ones wraps either: 61213 * 16383 < 2^31). Both are
//! looked at for every block, and a block beyond them (no encoder makes one
//! from a picture) goes through the plain code, which wraps as libjpeg's.

use crate::idct::islow::idct_islow;

/// The largest number either pass takes in 16 bits.
const MOST: i32 = 16383;

#[repr(C, align(32))]
#[derive(Clone)]
struct Table([i16; 64]);

/// A quantisation table (natural order), as [`Rows::idct`] wants it.
#[derive(Clone)]
pub struct Steps {
    plain: [i32; 64],
    by: Table,
    /// The largest and smallest coefficient whose product is within [`MOST`].
    most: Table,
    least: Table,
    /// The largest coefficient of the first row, of the next three and of the last four
    /// whose product is within 8191 whichever step of those rows it meets.
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    room: [i32; 3]
}

impl Steps {
    #[must_use]
    pub fn new(qt: &[i32; 64]) -> Steps {
        let none = Table([0; 64]);
        let mut s = Steps {
            plain: *qt,
            by: none.clone(),
            most: none.clone(),
            least: none,
            #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
            room: [&qt[..8], &qt[8..32], &qt[32..]].map(|q| if q.contains(&0) { 0 } else { 8191 / q.iter().fold(1, |a, &q| a.max(q)) })
        };
        for (i, &q) in qt.iter().enumerate() {
            // (A step beyond 16 bits' room meets nothing but 0.)
            if (1..=MOST).contains(&q) {
                s.by.0[i] = q as i16;
                s.most.0[i] = (MOST / q) as i16;
                s.least.0[i] = -s.most.0[i];
            }
        }
        s
    }
}

/// Stage two's functions for the CPU this runs on (or, in the tests, for each
/// instruction set it has).
#[derive(Clone, Copy)]
pub struct Rows {
    idct: unsafe fn(&[i16], &Steps, &mut [u8], usize),
    h2v1: unsafe fn(&[u8], &mut [u8]),
    h2v2: unsafe fn(&[u8], &[u8], &mut [u8]),
    rgb: unsafe fn(&[u8], &[u8], &[u8], &mut [u8]),
    grey: unsafe fn(&[u8], &mut [u8]),
    pub name: &'static str
}

impl Rows {
    /// The best the CPU has, within the caps of `dfv_set_avx2` and `dfv_set_sse41`.
    #[must_use]
    pub fn new() -> Rows {
        #[cfg(target_arch = "x86_64")]
        if crate::dfv::dfv_use_avx2(&zune_core::options::DecoderOptions::new_fast()) {
            return x86::AVX2;
        }
        #[cfg(target_arch = "x86_64")]
        if crate::dfv::dfv_sse41_allowed() && x86::has_sse41() {
            return x86::SSE41;
        }
        #[cfg(target_arch = "x86_64")]
        return x86::SSE2;
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        return neon::NEON;
        #[cfg(not(any(target_arch = "x86_64", all(target_arch = "aarch64", target_endian = "little"))))]
        return PLAIN;
    }

    /// All this CPU can run, the plain code first (for the tests).
    #[must_use]
    pub fn all() -> alloc::vec::Vec<Rows> {
        #[allow(unused_mut)]
        let mut all = alloc::vec![PLAIN];
        #[cfg(target_arch = "x86_64")]
        {
            all.push(x86::SSE2);
            if x86::has_sse41() {
                all.push(x86::SSE41);
            }
            if zune_core::options::DecoderOptions::new_fast().use_avx2() {
                all.push(x86::AVX2);
            }
        }
        #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
        all.push(neon::NEON);
        all
    }

    /// `coefficients.len() / 64` blocks (as coded, natural order), dequantised,
    /// to 8 rows of 8 samples a block, `stride` apart.
    pub fn idct(&self, coefficients: &[i16], steps: &Steps, out: &mut [u8], stride: usize) {
        let blocks = coefficients.len() / 64;
        assert!(coefficients.len() % 64 == 0 && (blocks == 0 || stride >= blocks * 8 && out.len() >= stride * 7 + blocks * 8));
        // SAFETY: the instruction set is there (`new`, `all`), and the sizes are as asserted.
        unsafe { (self.idct)(coefficients, steps, out, stride) }
    }

    /// `h2v1_fancy_upsample` (jdsample.c) of a row of 3 samples or more; `out`
    /// is twice as long.
    pub fn h2v1(&self, row: &[u8], out: &mut [u8]) {
        assert!(row.len() >= 3 && out.len() == 2 * row.len());
        // SAFETY: as above.
        unsafe { (self.h2v1)(row, out) }
    }

    /// `h2v2_fancy_upsample` of one row to come, from the component's `near` and
    /// `far` row, of 3 samples or more; `out` is twice as long.
    pub fn h2v2(&self, near: &[u8], far: &[u8], out: &mut [u8]) {
        assert!(near.len() >= 3 && far.len() == near.len() && out.len() == 2 * near.len());
        // SAFETY: as above.
        unsafe { (self.h2v2)(near, far, out) }
    }

    /// `ycc_rgb_convert` of `out.len() / 3` pixels; each row is at least that long.
    pub fn rgb(&self, y: &[u8], cb: &[u8], cr: &[u8], out: &mut [u8]) {
        let w = out.len() / 3;
        assert!(out.len() % 3 == 0);
        // SAFETY: as above.
        unsafe { (self.rgb)(&y[..w], &cb[..w], &cr[..w], out) }
    }

    /// `out.len() / 3` pixels of grey: each sample three times.
    pub fn grey(&self, y: &[u8], out: &mut [u8]) {
        let w = out.len() / 3;
        assert!(out.len() % 3 == 0);
        // SAFETY: as above.
        unsafe { (self.grey)(&y[..w], out) }
    }
}

impl Default for Rows {
    fn default() -> Rows {
        Rows::new()
    }
}

/// Without any instruction set of its own.
const PLAIN: Rows = Rows { idct: idct_plain, h2v1: h2v1_plain, h2v2: h2v2_plain, rgb: rgb_plain, grey: grey_plain, name: "plain" };

/// A block with nothing but its DC (or not even that): the IDCT gives one value.
#[inline(always)]
fn flat(dc: i16, steps: &Steps) -> u8 {
    let dc = i32::from(dc).wrapping_mul(steps.plain[0]);
    (dc.wrapping_add(4 + 1024) >> 3).clamp(0, 255) as u8
}

fn idct_plain(coefficients: &[i16], steps: &Steps, out: &mut [u8], stride: usize) {
    for (i, block) in coefficients.chunks_exact(64).enumerate() {
        let mut px = [0i16; 64];
        if block[1..] == [0; 63] {
            px = [i16::from(flat(block[0], steps)); 64];
        } else {
            let mut c = [0; 64];
            for ((c, &b), &step) in c.iter_mut().zip(block).zip(&steps.plain) {
                *c = i32::from(b).wrapping_mul(step);
            }
            idct_islow(&mut c, &mut px, 8);
        }
        for (k, &p) in px.iter().enumerate() {
            out[i * 8 + k / 8 * stride + k % 8] = p as u8;
        }
    }
}

fn h2v1_plain(row: &[u8], out: &mut [u8]) {
    let n = row.len();
    let s = |i: usize| u16::from(row[i]);
    (out[0], out[1]) = (row[0], ((s(0) * 3 + s(1) + 2) >> 2) as u8);
    (out[2 * n - 2], out[2 * n - 1]) = (((s(n - 1) * 3 + s(n - 2) + 1) >> 2) as u8, row[n - 1]);
    for (px, i) in out[2..2 * n - 2].chunks_exact_mut(2).zip(1..) {
        px[0] = ((s(i) * 3 + s(i - 1) + 1) >> 2) as u8;
        px[1] = ((s(i) * 3 + s(i + 1) + 2) >> 2) as u8;
    }
}

fn h2v2_plain(near: &[u8], far: &[u8], out: &mut [u8]) {
    let n = near.len();
    let sum = |i: usize| u16::from(near[i]) * 3 + u16::from(far[i]);
    (out[0], out[1]) = (((sum(0) * 4 + 8) >> 4) as u8, ((sum(0) * 3 + sum(1) + 7) >> 4) as u8);
    (out[2 * n - 2], out[2 * n - 1]) = (((sum(n - 1) * 3 + sum(n - 2) + 8) >> 4) as u8, ((sum(n - 1) * 4 + 7) >> 4) as u8);
    for (px, i) in out[2..2 * n - 2].chunks_exact_mut(2).zip(1..) {
        px[0] = ((sum(i) * 3 + sum(i - 1) + 8) >> 4) as u8;
        px[1] = ((sum(i) * 3 + sum(i + 1) + 7) >> 4) as u8;
    }
}

fn grey_plain(y: &[u8], out: &mut [u8]) {
    for (px, &y) in out.chunks_exact_mut(3).zip(y) {
        px.fill(y);
    }
}

fn rgb_plain(y: &[u8], cb: &[u8], cr: &[u8], out: &mut [u8]) {
    for (((px, &y), &cb), &cr) in out.chunks_exact_mut(3).zip(y).zip(cb).zip(cr) {
        px.copy_from_slice(&crate::color_convert::libjpeg::ycc_to_rgb(i32::from(y), i32::from(cb), i32::from(cr)));
    }
}

/// What an instruction set has to give: `V` holds a row of 8 numbers of 16 bits of
/// each of [`Lanes::BLOCKS`] blocks, `P` two of them ready to be multiplied and
/// added in pairs, `W` 32-bit numbers for as many as `V` has.
///
/// # Safety
/// Of every function: the instruction set must be there, and what a pointer is
/// read or written through must be as long as is said.
#[allow(clippy::missing_safety_doc)]
trait Lanes {
    const BLOCKS: usize;
    type V: Copy;
    type P: Copy;
    type W: Copy;
    /// 8 numbers from `p` of every block, 64 apart.
    unsafe fn row(p: *const i16) -> Self::V;
    /// The same 8 numbers for every block.
    unsafe fn same(p: *const i16) -> Self::V;
    unsafe fn set(x: i16) -> Self::V;
    unsafe fn add(a: Self::V, b: Self::V) -> Self::V;
    unsafe fn sub(a: Self::V, b: Self::V) -> Self::V;
    unsafe fn mul(a: Self::V, b: Self::V) -> Self::V;
    unsafe fn or(a: Self::V, b: Self::V) -> Self::V;
    /// All bits of a number whose `a` is over its `b`.
    unsafe fn over(a: Self::V, b: Self::V) -> Self::V;
    /// Whether any number is below 0.
    unsafe fn any_negative(a: Self::V) -> bool;
    /// Whether every number but the first of each block is 0, in `rest` and in `first`.
    unsafe fn only_first(first: Self::V, rest: Self::V) -> bool;
    unsafe fn pair(a: Self::V, b: Self::V) -> Self::P;
    /// `a * x + b * y` of a pair.
    unsafe fn sum(p: Self::P, x: i16, y: i16) -> Self::W;
    unsafe fn add32(a: Self::W, b: Self::W) -> Self::W;
    unsafe fn sub32(a: Self::W, b: Self::W) -> Self::W;
    unsafe fn set32(x: i32) -> Self::W;
    /// Shifted right by 11, 16 or 18, to 16 bits, held at their ends.
    unsafe fn down<const BY: i32>(a: Self::W) -> Self::V;
    unsafe fn turn(rows: [Self::V; 8]) -> [Self::V; 8];
    /// Rows `a` and `b` plus 128, held within a byte's 0 to 255, to `p` and `p + stride`.
    unsafe fn store(a: Self::V, b: Self::V, p: *mut u8, stride: usize);
    /// `(a * x + 32768) >> 16`.
    unsafe fn part(a: Self::V, x: i16) -> Self::V;
    /// `BLOCKS * 16` samples, in two parts.
    unsafe fn wide(p: *const u8) -> [Self::V; 2];
    /// `BLOCKS * 8` samples, in order.
    unsafe fn samples(p: *const u8) -> Self::V;
    unsafe fn right<const BY: i32>(a: Self::V) -> Self::V;
    /// `a` and `b` (each 0 to 255) by turns, `BLOCKS * 16` bytes.
    unsafe fn turns(a: Self::V, b: Self::V, p: *mut u8);
    /// Those of red, green and blue, held within 0 to 255, `BLOCKS * 48` bytes.
    unsafe fn mix(r: [Self::V; 2], g: [Self::V; 2], b: [Self::V; 2], p: *mut u8);
}

/// One pass of `jpeg_idct_islow` over 8 rows, each lane a transform of its own.
/// (jidctint.c's steps, multiplied out: the same sums.) `round` is added to the
/// numbers before they are shifted down.
#[inline(always)]
unsafe fn pass<L: Lanes, const BY: i32>(x: [L::V; 8]) -> [L::V; 8] {
    let (p04, p26, p13, p57) = (L::pair(x[0], x[4]), L::pair(x[2], x[6]), L::pair(x[1], x[3]), L::pair(x[5], x[7]));
    let round = L::set32(1 << (BY - 1));
    let t0 = L::add32(L::sum(p04, 8192, 8192), round);
    let t1 = L::add32(L::sum(p04, 8192, -8192), round);
    let (t2, t3) = (L::sum(p26, 4433, -10704), L::sum(p26, 10703, 4433));
    let even = [L::add32(t0, t3), L::add32(t1, t2), L::sub32(t1, t2), L::sub32(t0, t3)];
    let odd = [
        L::add32(L::sum(p13, 11363, 9633), L::sum(p57, 6437, 2260)),
        L::add32(L::sum(p13, 9633, -2259), L::sum(p57, -11362, -6436)),
        L::add32(L::sum(p13, 6437, -11362), L::sum(p57, 2261, 9633)),
        L::add32(L::sum(p13, 2260, -6436), L::sum(p57, 9633, -11363))
    ];
    [
        L::down::<BY>(L::add32(even[0], odd[0])),
        L::down::<BY>(L::add32(even[1], odd[1])),
        L::down::<BY>(L::add32(even[2], odd[2])),
        L::down::<BY>(L::add32(even[3], odd[3])),
        L::down::<BY>(L::sub32(even[3], odd[3])),
        L::down::<BY>(L::sub32(even[2], odd[2])),
        L::down::<BY>(L::sub32(even[1], odd[1])),
        L::down::<BY>(L::sub32(even[0], odd[0]))
    ]
}

#[inline(always)]
unsafe fn idct_any<L: Lanes>(coefficients: &[i16], steps: &Steps, out: &mut [u8], stride: usize) {
    let blocks = coefficients.len() / 64;
    let mut at = 0;
    while at < blocks {
        if at + L::BLOCKS > blocks {
            // (An odd one at the end of a row.)
            idct_plain(&coefficients[at * 64..], steps, &mut out[at * 8..], stride);
            return;
        }
        let from = coefficients.as_ptr().add(at * 64);
        let to = out.as_mut_ptr().add(at * 8);
        // (No closures from here on: they would be without the instruction set.)
        let mut c = [L::set(0); 8];
        for i in 0..8 {
            c[i] = L::row(from.add(i * 8));
        }
        let rest = L::or(L::or(L::or(c[1], c[2]), L::or(c[3], c[4])), L::or(L::or(c[5], c[6]), c[7]));
        if L::only_first(c[0], rest) {
            for b in 0..L::BLOCKS {
                let px = flat(*from.add(b * 64), steps);
                for r in 0..8 {
                    core::ptr::write_bytes(to.add(b * 8 + r * stride), px, 8);
                }
            }
            at += L::BLOCKS;
            continue;
        }
        let mut wrong = L::set(0);
        for i in 0..8 {
            let over = L::over(c[i], L::same(steps.most.0.as_ptr().add(i * 8)));
            let under = L::over(L::same(steps.least.0.as_ptr().add(i * 8)), c[i]);
            wrong = L::or(wrong, L::or(over, under));
            c[i] = L::mul(c[i], L::same(steps.by.0.as_ptr().add(i * 8)));
        }
        let half = pass::<L, 11>(c);
        // (Over 16383 one way or the other: the sum is below 0.)
        let edge = L::set(MOST as i16 + 1);
        for h in half {
            wrong = L::or(wrong, L::add(h, edge));
        }
        if L::any_negative(wrong) {
            for b in at..at + L::BLOCKS {
                idct_plain(&coefficients[b * 64..b * 64 + 64], steps, &mut out[b * 8..], stride);
            }
        } else {
            let px = L::turn(pass::<L, 18>(L::turn(half)));
            for r in 0..4 {
                L::store(px[2 * r], px[2 * r + 1], to.add(2 * r * stride), stride);
            }
        }
        at += L::BLOCKS;
    }
}

/// `BLOCKS * 16` pixels. jdcolor.c's tables hold `(c * constant + 32768) >> 16`;
/// a constant of 16 bits and more is taken as whole times `c` and the rest.
#[inline(always)]
unsafe fn some_rgb<L: Lanes>(y: *const u8, cb: *const u8, cr: *const u8, out: *mut u8) {
    let (middle, y, cb, cr) = (L::set(128), L::wide(y), L::wide(cb), L::wide(cr));
    let (mut r, mut g, mut b) = (y, y, y);
    for i in 0..2 {
        let (cb, cr) = (L::sub(cb[i], middle), L::sub(cr[i], middle));
        r[i] = L::add(y[i], L::add(cr, L::part(cr, 26345)));
        b[i] = L::add(y[i], L::add(L::add(cb, cb), L::part(cb, -14942)));
        let both = L::add32(L::sum(L::pair(cb, cr), -22554, 18734), L::set32(32768));
        g[i] = L::add(y[i], L::sub(L::down::<16>(both), cr));
    }
    L::mix(r, g, b, out);
}

#[inline(always)]
unsafe fn rgb_any<L: Lanes>(y: &[u8], cb: &[u8], cr: &[u8], out: &mut [u8]) {
    let step = L::BLOCKS * 16;
    let w = y.len();
    let mut x = 0;
    while x + step <= w {
        some_rgb::<L>(y.as_ptr().add(x), cb.as_ptr().add(x), cr.as_ptr().add(x), out.as_mut_ptr().add(x * 3));
        x += step;
    }
    if x < w {
        let mut rows = [[0u8; 32]; 3];
        for (part, row) in rows.iter_mut().zip([y, cb, cr]) {
            part[..w - x].copy_from_slice(&row[x..]);
        }
        let mut px = [0u8; 96];
        some_rgb::<L>(rows[0].as_ptr(), rows[1].as_ptr(), rows[2].as_ptr(), px.as_mut_ptr());
        out[x * 3..].copy_from_slice(&px[..(w - x) * 3]);
    }
}

#[inline(always)]
unsafe fn grey_any<L: Lanes>(y: &[u8], out: &mut [u8]) {
    let (step, w) = (L::BLOCKS * 16, y.len());
    let mut x = 0;
    while x + step <= w {
        let v = L::wide(y.as_ptr().add(x));
        L::mix(v, v, v, out.as_mut_ptr().add(x * 3));
        x += step;
    }
    grey_plain(&y[x..], &mut out[x * 3..]);
}

/// All of a row but its ends, which the plain code gives, as all of a short one.
#[inline(always)]
unsafe fn h2v1_any<L: Lanes>(row: &[u8], out: &mut [u8]) {
    let (n, step) = (row.len(), L::BLOCKS * 8);
    if n < step + 2 {
        return h2v1_plain(row, out);
    }
    h2v1_plain(&row[..3], &mut out[..6]);
    h2v1_plain(&row[n - 3..], &mut out[2 * n - 6..]);
    let (one, two) = (L::set(1), L::set(2));
    let mut x = 1;
    loop {
        let p = row.as_ptr().add(x);
        let here = L::samples(p);
        let here = L::add(here, L::add(here, here));
        let a = L::right::<2>(L::add(L::add(here, one), L::samples(p.sub(1))));
        let b = L::right::<2>(L::add(L::add(here, two), L::samples(p.add(1))));
        L::turns(a, b, out.as_mut_ptr().add(2 * x));
        if x + step >= n - 1 {
            return;
        }
        x = (x + step).min(n - 1 - step);
    }
}

#[inline(always)]
unsafe fn sum_of<L: Lanes>(near: *const u8, far: *const u8) -> L::V {
    let near = L::samples(near);
    L::add(L::samples(far), L::add(near, L::add(near, near)))
}

#[inline(always)]
unsafe fn h2v2_any<L: Lanes>(near: &[u8], far: &[u8], out: &mut [u8]) {
    let (n, step) = (near.len(), L::BLOCKS * 8);
    if n < step + 2 {
        return h2v2_plain(near, far, out);
    }
    h2v2_plain(&near[..3], &far[..3], &mut out[..6]);
    h2v2_plain(&near[n - 3..], &far[n - 3..], &mut out[2 * n - 6..]);
    let (seven, eight) = (L::set(7), L::set(8));
    let mut x = 1;
    loop {
        let (p, q) = (near.as_ptr().add(x), far.as_ptr().add(x));
        let here = sum_of::<L>(p, q);
        let here = L::add(here, L::add(here, here));
        let a = L::right::<4>(L::add(L::add(here, eight), sum_of::<L>(p.sub(1), q.sub(1))));
        let b = L::right::<4>(L::add(L::add(here, seven), sum_of::<L>(p.add(1), q.add(1))));
        L::turns(a, b, out.as_mut_ptr().add(2 * x));
        if x + step >= n - 1 {
            return;
        }
        x = (x + step).min(n - 1 - step);
    }
}

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::x86_64::*;

    use super::{grey_any, h2v1_any, h2v2_any, idct_any, rgb_any, Lanes, Rows, Steps};

    pub const SSE2: Rows = Rows {
        idct: idct_any::<Sse2>,
        h2v1: h2v1_any::<Sse2>,
        h2v2: h2v2_any::<Sse2>,
        rgb: rgb_any::<Sse2>,
        grey: grey_any::<Sse2>,
        name: "SSE2"
    };
    pub const AVX2: Rows = Rows { idct: idct_avx2, h2v1: h2v1_avx2, h2v2: h2v2_avx2, rgb: rgb_avx2, grey: grey_avx2, name: "AVX2" };

    #[target_feature(enable = "avx2")]
    unsafe fn idct_avx2(coefficients: &[i16], steps: &Steps, out: &mut [u8], stride: usize) {
        idct_any::<Avx2>(coefficients, steps, out, stride);
    }

    #[target_feature(enable = "avx2")]
    unsafe fn h2v1_avx2(row: &[u8], out: &mut [u8]) {
        h2v1_any::<Avx2>(row, out);
    }

    #[target_feature(enable = "avx2")]
    unsafe fn h2v2_avx2(near: &[u8], far: &[u8], out: &mut [u8]) {
        h2v2_any::<Avx2>(near, far, out);
    }

    #[target_feature(enable = "avx2")]
    unsafe fn rgb_avx2(y: &[u8], cb: &[u8], cr: &[u8], out: &mut [u8]) {
        rgb_any::<Avx2>(y, cb, cr, out);
    }

    #[target_feature(enable = "avx2")]
    unsafe fn grey_avx2(y: &[u8], out: &mut [u8]) {
        grey_any::<Avx2>(y, out);
    }

    pub const SSE41: Rows = Rows { idct: idct_sse41, h2v1: h2v1_sse41, h2v2: h2v2_sse41, rgb: rgb_sse41, grey: grey_sse41, name: "SSE4.1" };

    /// Whether the CPU has what [`SSE41`] needs.
    pub fn has_sse41() -> bool {
        #[cfg(feature = "std")]
        {
            std::is_x86_feature_detected!("sse4.1") && std::is_x86_feature_detected!("ssse3")
        }
        #[cfg(not(feature = "std"))]
        {
            false
        }
    }

    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn idct_sse41(coefficients: &[i16], steps: &Steps, out: &mut [u8], stride: usize) {
        idct_any::<Sse41>(coefficients, steps, out, stride);
    }

    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn h2v1_sse41(row: &[u8], out: &mut [u8]) {
        h2v1_any::<Sse41>(row, out);
    }

    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn h2v2_sse41(near: &[u8], far: &[u8], out: &mut [u8]) {
        h2v2_any::<Sse41>(near, far, out);
    }

    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn rgb_sse41(y: &[u8], cb: &[u8], cr: &[u8], out: &mut [u8]) {
        rgb_any::<Sse41>(y, cb, cr, out);
    }

    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn grey_sse41(y: &[u8], out: &mut [u8]) {
        grey_any::<Sse41>(y, out);
    }

    /// Both turn 8 x 8 numbers of 16 bits about, and have the same steps by other names.
    macro_rules! turn {
        ($r:expr, $lo16:ident, $hi16:ident, $lo32:ident, $hi32:ident, $lo64:ident, $hi64:ident) => {{
            let r = $r;
            let a = [$lo16(r[0], r[1]), $hi16(r[0], r[1]), $lo16(r[2], r[3]), $hi16(r[2], r[3]),
                     $lo16(r[4], r[5]), $hi16(r[4], r[5]), $lo16(r[6], r[7]), $hi16(r[6], r[7])];
            let b = [$lo32(a[0], a[2]), $hi32(a[0], a[2]), $lo32(a[1], a[3]), $hi32(a[1], a[3]),
                     $lo32(a[4], a[6]), $hi32(a[4], a[6]), $lo32(a[5], a[7]), $hi32(a[5], a[7])];
            [$lo64(b[0], b[4]), $hi64(b[0], b[4]), $lo64(b[1], b[5]), $hi64(b[1], b[5]),
             $lo64(b[2], b[6]), $hi64(b[2], b[6]), $lo64(b[3], b[7]), $hi64(b[3], b[7])]
        }};
    }

    /// Two 16-bit numbers as `pmaddwd` takes them.
    #[inline(always)]
    fn both(x: i16, y: i16) -> i32 {
        (i32::from(y) << 16) | i32::from(x as u16)
    }

    struct Sse2;

    impl Lanes for Sse2 {
        const BLOCKS: usize = 1;
        type V = __m128i;
        type P = [__m128i; 2];
        type W = [__m128i; 2];

        #[inline(always)]
        unsafe fn row(p: *const i16) -> __m128i {
            _mm_loadu_si128(p.cast())
        }
        #[inline(always)]
        unsafe fn same(p: *const i16) -> __m128i {
            _mm_loadu_si128(p.cast())
        }
        #[inline(always)]
        unsafe fn set(x: i16) -> __m128i {
            _mm_set1_epi16(x)
        }
        #[inline(always)]
        unsafe fn add(a: __m128i, b: __m128i) -> __m128i {
            _mm_add_epi16(a, b)
        }
        #[inline(always)]
        unsafe fn sub(a: __m128i, b: __m128i) -> __m128i {
            _mm_sub_epi16(a, b)
        }
        #[inline(always)]
        unsafe fn mul(a: __m128i, b: __m128i) -> __m128i {
            _mm_mullo_epi16(a, b)
        }
        #[inline(always)]
        unsafe fn or(a: __m128i, b: __m128i) -> __m128i {
            _mm_or_si128(a, b)
        }
        #[inline(always)]
        unsafe fn over(a: __m128i, b: __m128i) -> __m128i {
            _mm_cmpgt_epi16(a, b)
        }
        #[inline(always)]
        unsafe fn any_negative(a: __m128i) -> bool {
            _mm_movemask_epi8(a) & 0xAAAA != 0
        }
        #[inline(always)]
        unsafe fn only_first(first: __m128i, rest: __m128i) -> bool {
            let all = _mm_or_si128(rest, _mm_srli_si128::<2>(first));
            _mm_movemask_epi8(_mm_cmpeq_epi8(all, _mm_setzero_si128())) == 0xFFFF
        }
        #[inline(always)]
        unsafe fn pair(a: __m128i, b: __m128i) -> [__m128i; 2] {
            [_mm_unpacklo_epi16(a, b), _mm_unpackhi_epi16(a, b)]
        }
        #[inline(always)]
        unsafe fn sum(p: [__m128i; 2], x: i16, y: i16) -> [__m128i; 2] {
            let by = _mm_set1_epi32(both(x, y));
            [_mm_madd_epi16(p[0], by), _mm_madd_epi16(p[1], by)]
        }
        #[inline(always)]
        unsafe fn add32(a: [__m128i; 2], b: [__m128i; 2]) -> [__m128i; 2] {
            [_mm_add_epi32(a[0], b[0]), _mm_add_epi32(a[1], b[1])]
        }
        #[inline(always)]
        unsafe fn sub32(a: [__m128i; 2], b: [__m128i; 2]) -> [__m128i; 2] {
            [_mm_sub_epi32(a[0], b[0]), _mm_sub_epi32(a[1], b[1])]
        }
        #[inline(always)]
        unsafe fn set32(x: i32) -> [__m128i; 2] {
            [_mm_set1_epi32(x); 2]
        }
        #[inline(always)]
        unsafe fn down<const BY: i32>(a: [__m128i; 2]) -> __m128i {
            _mm_packs_epi32(_mm_srai_epi32::<BY>(a[0]), _mm_srai_epi32::<BY>(a[1]))
        }
        #[inline(always)]
        unsafe fn turn(r: [__m128i; 8]) -> [__m128i; 8] {
            turn!(r, _mm_unpacklo_epi16, _mm_unpackhi_epi16, _mm_unpacklo_epi32, _mm_unpackhi_epi32, _mm_unpacklo_epi64, _mm_unpackhi_epi64)
        }
        #[inline(always)]
        unsafe fn store(a: __m128i, b: __m128i, p: *mut u8, stride: usize) {
            let px = _mm_xor_si128(_mm_packs_epi16(a, b), _mm_set1_epi8(-128));
            _mm_storel_epi64(p.cast(), px);
            _mm_storel_epi64(p.add(stride).cast(), _mm_srli_si128::<8>(px));
        }
        #[inline(always)]
        unsafe fn part(a: __m128i, x: i16) -> __m128i {
            let twice = _mm_mulhi_epi16(_mm_add_epi16(a, a), _mm_set1_epi16(x));
            _mm_srai_epi16::<1>(_mm_add_epi16(twice, _mm_set1_epi16(1)))
        }
        #[inline(always)]
        unsafe fn wide(p: *const u8) -> [__m128i; 2] {
            let (v, zero) = (_mm_loadu_si128(p.cast()), _mm_setzero_si128());
            [_mm_unpacklo_epi8(v, zero), _mm_unpackhi_epi8(v, zero)]
        }
        #[inline(always)]
        unsafe fn samples(p: *const u8) -> __m128i {
            _mm_unpacklo_epi8(_mm_loadl_epi64(p.cast()), _mm_setzero_si128())
        }
        #[inline(always)]
        unsafe fn right<const BY: i32>(a: __m128i) -> __m128i {
            _mm_srli_epi16::<BY>(a)
        }
        #[inline(always)]
        unsafe fn turns(a: __m128i, b: __m128i, p: *mut u8) {
            _mm_storeu_si128(p.cast(), _mm_or_si128(a, _mm_slli_epi16::<8>(b)))
        }
        #[inline(always)]
        unsafe fn mix(r: [__m128i; 2], g: [__m128i; 2], b: [__m128i; 2], p: *mut u8) {
            let (r, g, b) = (_mm_packus_epi16(r[0], r[1]), _mm_packus_epi16(g[0], g[1]), _mm_packus_epi16(b[0], b[1]));
            let (rg, b0) = ([_mm_unpacklo_epi8(r, g), _mm_unpackhi_epi8(r, g)], [_mm_unpacklo_epi8(b, _mm_setzero_si128()), _mm_unpackhi_epi8(b, _mm_setzero_si128())]);
            let mut last = [0u8; 8];
            for i in 0..4 {
                let four = if i % 2 == 0 { _mm_unpacklo_epi16(rg[i / 2], b0[i / 2]) } else { _mm_unpackhi_epi16(rg[i / 2], b0[i / 2]) };
                // Two pixels of 4 bytes, the last of them 0, to 6 bytes together.
                let two = _mm_or_si128(
                    _mm_and_si128(four, _mm_set1_epi64x(0xFF_FFFF)),
                    _mm_srli_epi64::<8>(_mm_and_si128(four, _mm_set1_epi64x(0x00FF_FFFF_0000_0000)))
                );
                let (low, high) = (_mm_cvtsi128_si64(two), _mm_cvtsi128_si64(_mm_unpackhi_epi64(two, two)));
                p.add(i * 12).cast::<i64>().write_unaligned(low);
                if i < 3 {
                    p.add(i * 12 + 6).cast::<i64>().write_unaligned(high);
                } else {
                    last = high.to_le_bytes();
                }
            }
            core::ptr::copy_nonoverlapping(last.as_ptr(), p.add(42), 6);
        }
    }

    /// As `Sse2`, but for what was to be had after it.
    struct Sse41;

    impl Lanes for Sse41 {
        const BLOCKS: usize = 1;
        type V = __m128i;
        type P = [__m128i; 2];
        type W = [__m128i; 2];

        #[inline(always)]
        unsafe fn row(p: *const i16) -> __m128i {
            Sse2::row(p)
        }
        #[inline(always)]
        unsafe fn same(p: *const i16) -> __m128i {
            Sse2::same(p)
        }
        #[inline(always)]
        unsafe fn set(x: i16) -> __m128i {
            Sse2::set(x)
        }
        #[inline(always)]
        unsafe fn add(a: __m128i, b: __m128i) -> __m128i {
            Sse2::add(a, b)
        }
        #[inline(always)]
        unsafe fn sub(a: __m128i, b: __m128i) -> __m128i {
            Sse2::sub(a, b)
        }
        #[inline(always)]
        unsafe fn mul(a: __m128i, b: __m128i) -> __m128i {
            Sse2::mul(a, b)
        }
        #[inline(always)]
        unsafe fn or(a: __m128i, b: __m128i) -> __m128i {
            Sse2::or(a, b)
        }
        #[inline(always)]
        unsafe fn over(a: __m128i, b: __m128i) -> __m128i {
            Sse2::over(a, b)
        }
        #[inline(always)]
        unsafe fn any_negative(a: __m128i) -> bool {
            Sse2::any_negative(a)
        }
        #[inline(always)]
        unsafe fn only_first(first: __m128i, rest: __m128i) -> bool {
            let all = _mm_or_si128(rest, _mm_srli_si128::<2>(first));
            _mm_testz_si128(all, all) != 0
        }
        #[inline(always)]
        unsafe fn pair(a: __m128i, b: __m128i) -> [__m128i; 2] {
            Sse2::pair(a, b)
        }
        #[inline(always)]
        unsafe fn sum(p: [__m128i; 2], x: i16, y: i16) -> [__m128i; 2] {
            Sse2::sum(p, x, y)
        }
        #[inline(always)]
        unsafe fn add32(a: [__m128i; 2], b: [__m128i; 2]) -> [__m128i; 2] {
            Sse2::add32(a, b)
        }
        #[inline(always)]
        unsafe fn sub32(a: [__m128i; 2], b: [__m128i; 2]) -> [__m128i; 2] {
            Sse2::sub32(a, b)
        }
        #[inline(always)]
        unsafe fn set32(x: i32) -> [__m128i; 2] {
            Sse2::set32(x)
        }
        #[inline(always)]
        unsafe fn down<const BY: i32>(a: [__m128i; 2]) -> __m128i {
            Sse2::down::<BY>(a)
        }
        #[inline(always)]
        unsafe fn turn(r: [__m128i; 8]) -> [__m128i; 8] {
            Sse2::turn(r)
        }
        #[inline(always)]
        unsafe fn store(a: __m128i, b: __m128i, p: *mut u8, stride: usize) {
            Sse2::store(a, b, p, stride)
        }
        #[inline(always)]
        unsafe fn part(a: __m128i, x: i16) -> __m128i {
            Sse2::part(a, x)
        }
        #[inline(always)]
        unsafe fn wide(p: *const u8) -> [__m128i; 2] {
            Sse2::wide(p)
        }
        #[inline(always)]
        unsafe fn samples(p: *const u8) -> __m128i {
            _mm_cvtepu8_epi16(_mm_loadl_epi64(p.cast()))
        }
        #[inline(always)]
        unsafe fn right<const BY: i32>(a: __m128i) -> __m128i {
            Sse2::right::<BY>(a)
        }
        #[inline(always)]
        unsafe fn turns(a: __m128i, b: __m128i, p: *mut u8) {
            Sse2::turns(a, b, p)
        }
        #[inline(always)]
        unsafe fn mix(r: [__m128i; 2], g: [__m128i; 2], b: [__m128i; 2], p: *mut u8) {
            let (r, g, b) = (_mm_packus_epi16(r[0], r[1]), _mm_packus_epi16(g[0], g[1]), _mm_packus_epi16(b[0], b[1]));
            // (As AVX2 does it, for half as many.)
            let r = _mm_shuffle_epi8(r, _mm_setr_epi8(0, 11, 6, 1, 12, 7, 2, 13, 8, 3, 14, 9, 4, 15, 10, 5));
            let g = _mm_shuffle_epi8(g, _mm_setr_epi8(5, 0, 11, 6, 1, 12, 7, 2, 13, 8, 3, 14, 9, 4, 15, 10));
            let b = _mm_shuffle_epi8(b, _mm_setr_epi8(10, 5, 0, 11, 6, 1, 12, 7, 2, 13, 8, 3, 14, 9, 4, 15));
            let one = _mm_setr_epi8(0, -1, 0, 0, -1, 0, 0, -1, 0, 0, -1, 0, 0, -1, 0, 0);
            let two = _mm_setr_epi8(0, 0, -1, 0, 0, -1, 0, 0, -1, 0, 0, -1, 0, 0, -1, 0);
            _mm_storeu_si128(p.cast(), _mm_blendv_epi8(_mm_blendv_epi8(r, g, one), b, two));
            _mm_storeu_si128(p.add(16).cast(), _mm_blendv_epi8(_mm_blendv_epi8(g, b, one), r, two));
            _mm_storeu_si128(p.add(32).cast(), _mm_blendv_epi8(_mm_blendv_epi8(b, r, one), g, two));
        }
    }

    struct Avx2;

    impl Lanes for Avx2 {
        const BLOCKS: usize = 2;
        type V = __m256i;
        type P = [__m256i; 2];
        type W = [__m256i; 2];

        #[inline(always)]
        unsafe fn row(p: *const i16) -> __m256i {
            _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(_mm_loadu_si128(p.cast())), _mm_loadu_si128(p.add(64).cast()))
        }
        #[inline(always)]
        unsafe fn same(p: *const i16) -> __m256i {
            _mm256_broadcastsi128_si256(_mm_loadu_si128(p.cast()))
        }
        #[inline(always)]
        unsafe fn set(x: i16) -> __m256i {
            _mm256_set1_epi16(x)
        }
        #[inline(always)]
        unsafe fn add(a: __m256i, b: __m256i) -> __m256i {
            _mm256_add_epi16(a, b)
        }
        #[inline(always)]
        unsafe fn sub(a: __m256i, b: __m256i) -> __m256i {
            _mm256_sub_epi16(a, b)
        }
        #[inline(always)]
        unsafe fn mul(a: __m256i, b: __m256i) -> __m256i {
            _mm256_mullo_epi16(a, b)
        }
        #[inline(always)]
        unsafe fn or(a: __m256i, b: __m256i) -> __m256i {
            _mm256_or_si256(a, b)
        }
        #[inline(always)]
        unsafe fn over(a: __m256i, b: __m256i) -> __m256i {
            _mm256_cmpgt_epi16(a, b)
        }
        #[inline(always)]
        unsafe fn any_negative(a: __m256i) -> bool {
            _mm256_movemask_epi8(a) as u32 & 0xAAAA_AAAA != 0
        }
        #[inline(always)]
        unsafe fn only_first(first: __m256i, rest: __m256i) -> bool {
            let all = _mm256_or_si256(rest, _mm256_srli_si256::<2>(first));
            _mm256_testz_si256(all, all) != 0
        }
        #[inline(always)]
        unsafe fn pair(a: __m256i, b: __m256i) -> [__m256i; 2] {
            [_mm256_unpacklo_epi16(a, b), _mm256_unpackhi_epi16(a, b)]
        }
        #[inline(always)]
        unsafe fn sum(p: [__m256i; 2], x: i16, y: i16) -> [__m256i; 2] {
            let by = _mm256_set1_epi32(both(x, y));
            [_mm256_madd_epi16(p[0], by), _mm256_madd_epi16(p[1], by)]
        }
        #[inline(always)]
        unsafe fn add32(a: [__m256i; 2], b: [__m256i; 2]) -> [__m256i; 2] {
            [_mm256_add_epi32(a[0], b[0]), _mm256_add_epi32(a[1], b[1])]
        }
        #[inline(always)]
        unsafe fn sub32(a: [__m256i; 2], b: [__m256i; 2]) -> [__m256i; 2] {
            [_mm256_sub_epi32(a[0], b[0]), _mm256_sub_epi32(a[1], b[1])]
        }
        #[inline(always)]
        unsafe fn set32(x: i32) -> [__m256i; 2] {
            [_mm256_set1_epi32(x); 2]
        }
        #[inline(always)]
        unsafe fn down<const BY: i32>(a: [__m256i; 2]) -> __m256i {
            _mm256_packs_epi32(_mm256_srai_epi32::<BY>(a[0]), _mm256_srai_epi32::<BY>(a[1]))
        }
        #[inline(always)]
        unsafe fn turn(r: [__m256i; 8]) -> [__m256i; 8] {
            turn!(r, _mm256_unpacklo_epi16, _mm256_unpackhi_epi16, _mm256_unpacklo_epi32, _mm256_unpackhi_epi32, _mm256_unpacklo_epi64, _mm256_unpackhi_epi64)
        }
        #[inline(always)]
        unsafe fn store(a: __m256i, b: __m256i, p: *mut u8, stride: usize) {
            let px = _mm256_xor_si256(_mm256_packs_epi16(a, b), _mm256_set1_epi8(-128));
            // (Rows a and b of the one block, then those of the other.)
            let px = _mm256_permute4x64_epi64::<0b11_01_10_00>(px);
            _mm_storeu_si128(p.cast(), _mm256_castsi256_si128(px));
            _mm_storeu_si128(p.add(stride).cast(), _mm256_extracti128_si256::<1>(px));
        }
        #[inline(always)]
        unsafe fn part(a: __m256i, x: i16) -> __m256i {
            let twice = _mm256_mulhi_epi16(_mm256_add_epi16(a, a), _mm256_set1_epi16(x));
            _mm256_srai_epi16::<1>(_mm256_add_epi16(twice, _mm256_set1_epi16(1)))
        }
        #[inline(always)]
        unsafe fn wide(p: *const u8) -> [__m256i; 2] {
            let (v, zero) = (_mm256_loadu_si256(p.cast()), _mm256_setzero_si256());
            [_mm256_unpacklo_epi8(v, zero), _mm256_unpackhi_epi8(v, zero)]
        }
        #[inline(always)]
        unsafe fn samples(p: *const u8) -> __m256i {
            _mm256_cvtepu8_epi16(_mm_loadu_si128(p.cast()))
        }
        #[inline(always)]
        unsafe fn right<const BY: i32>(a: __m256i) -> __m256i {
            _mm256_srli_epi16::<BY>(a)
        }
        #[inline(always)]
        unsafe fn turns(a: __m256i, b: __m256i, p: *mut u8) {
            _mm256_storeu_si256(p.cast(), _mm256_or_si256(a, _mm256_slli_epi16::<8>(b)))
        }
        #[inline(always)]
        unsafe fn mix(r: [__m256i; 2], g: [__m256i; 2], b: [__m256i; 2], p: *mut u8) {
            let (r, g, b) = (_mm256_packus_epi16(r[0], r[1]), _mm256_packus_epi16(g[0], g[1]), _mm256_packus_epi16(b[0], b[1]));
            // Each colour's bytes to the places they have in 48 bytes of 16 pixels...
            macro_rules! to {
                ($v:expr, $order:expr) => {
                    _mm256_shuffle_epi8($v, _mm256_broadcastsi128_si256($order))
                };
            }
            let r = to!(r, _mm_setr_epi8(0, 11, 6, 1, 12, 7, 2, 13, 8, 3, 14, 9, 4, 15, 10, 5));
            let g = to!(g, _mm_setr_epi8(5, 0, 11, 6, 1, 12, 7, 2, 13, 8, 3, 14, 9, 4, 15, 10));
            let b = to!(b, _mm_setr_epi8(10, 5, 0, 11, 6, 1, 12, 7, 2, 13, 8, 3, 14, 9, 4, 15));
            // ... and from each the third that is its own.
            let one = _mm256_broadcastsi128_si256(_mm_setr_epi8(0, -1, 0, 0, -1, 0, 0, -1, 0, 0, -1, 0, 0, -1, 0, 0));
            let two = _mm256_broadcastsi128_si256(_mm_setr_epi8(0, 0, -1, 0, 0, -1, 0, 0, -1, 0, 0, -1, 0, 0, -1, 0));
            macro_rules! of {
                ($a:expr, $b:expr, $c:expr) => {
                    _mm256_blendv_epi8(_mm256_blendv_epi8($a, $b, one), $c, two)
                };
            }
            let (first, second, third) = (of!(r, g, b), of!(g, b, r), of!(b, r, g));
            _mm256_storeu_si256(p.cast(), _mm256_permute2x128_si256::<0x20>(first, second));
            _mm256_storeu_si256(p.add(32).cast(), _mm256_permute2x128_si256::<0x30>(third, first));
            _mm256_storeu_si256(p.add(64).cast(), _mm256_permute2x128_si256::<0x31>(second, third));
        }
    }
}

/// NEON has steps of its own (P6-R5n): a register holds one block's rows, there are
/// 32 of them, and numbers are made wider, narrower and rounded on the way. So the
/// arithmetic is put together otherwise than [`Lanes`] does it; the sums are the same.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod neon {
    use core::arch::aarch64::*;

    use super::{flat, grey_plain, h2v1_plain, h2v2_plain, idct_plain, Rows, Steps};

    pub const NEON: Rows = Rows { idct, h2v1, h2v2, rgb, grey, name: "NEON" };

    /// How many blocks are looked at together: if one is beyond what 16 bits take,
    /// the plain code does them all.
    const SOME: usize = 16;

    /// The IDCT's constants, as [`super::pass`] has them.
    static BY: [i16; 16] = [11363, 9633, 6437, 2260, -2259, -11362, -6436, 2261, -11363, 4433, -10704, 10703, 0, 0, 0, 0];

    /// The most the dequantised numbers of a column may come to, each taken as above 0:
    /// the first pass then gives none over 11363 / 2048 times it, which is 14332. Two of
    /// those and the 4096 that become the samples' 128 are still 16 bits.
    const MOST_OF_COLUMN: u16 = 2583;

    /// Sums of products with one of [`BY`] each, by lane: the lower and the upper four.
    macro_rules! sums {
        ($x:expr, $k:ident, $i:literal $(, $y:expr, $l:ident, $j:literal)*) => {{
            #[allow(unused_mut)]
            let mut low = vmull_laneq_s16::<$i>(vget_low_s16($x), $k);
            #[allow(unused_mut)]
            let mut high = vmull_high_laneq_s16::<$i>($x, $k);
            $(low = vmlal_laneq_s16::<$j>(low, vget_low_s16($y), $l);
              high = vmlal_high_laneq_s16::<$j>(high, $y, $l);)*
            [low, high]
        }};
    }

    type Wide = [int32x4_t; 2];

    #[inline(always)]
    unsafe fn plus(a: Wide, b: Wide) -> Wide {
        [vaddq_s32(a[0], b[0]), vaddq_s32(a[1], b[1])]
    }

    #[inline(always)]
    unsafe fn minus(a: Wide, b: Wide) -> Wide {
        [vsubq_s32(a[0], b[0]), vsubq_s32(a[1], b[1])]
    }

    /// The even and the odd half of a pass over 8 numbers, by [`BY`] in `k` and `l`.
    #[inline(always)]
    unsafe fn whole(x: &[int16x8_t; 8], k: int16x8_t, l: int16x8_t) -> ([Wide; 4], [Wide; 4]) {
        let (a, b) = (vaddq_s16(x[0], x[4]), vsubq_s16(x[0], x[4]));
        let t0 = [vshll_n_s16::<13>(vget_low_s16(a)), vshll_high_n_s16::<13>(a)];
        let t1 = [vshll_n_s16::<13>(vget_low_s16(b)), vshll_high_n_s16::<13>(b)];
        let t2 = sums!(x[2], l, 1, x[6], l, 2);
        let t3 = sums!(x[2], l, 3, x[6], l, 1);
        (
            [plus(t0, t3), plus(t1, t2), minus(t1, t2), minus(t0, t3)],
            [
                sums!(x[1], k, 0, x[3], k, 1, x[5], k, 2, x[7], k, 3),
                sums!(x[1], k, 1, x[3], k, 4, x[5], k, 5, x[7], k, 6),
                sums!(x[1], k, 2, x[3], k, 5, x[5], k, 7, x[7], k, 1),
                sums!(x[1], k, 3, x[3], k, 6, x[5], k, 1, x[7], l, 0)
            ]
        )
    }

    /// The same where the last four numbers are 0.
    #[inline(always)]
    unsafe fn first_four(x: &[int16x8_t; 4], k: int16x8_t, l: int16x8_t) -> ([Wide; 4], [Wide; 4]) {
        let t0 = [vshll_n_s16::<13>(vget_low_s16(x[0])), vshll_high_n_s16::<13>(x[0])];
        let (t2, t3) = (sums!(x[2], l, 1), sums!(x[2], l, 3));
        (
            [plus(t0, t3), plus(t0, t2), minus(t0, t2), minus(t0, t3)],
            [
                sums!(x[1], k, 0, x[3], k, 1),
                sums!(x[1], k, 1, x[3], k, 4),
                sums!(x[1], k, 2, x[3], k, 5),
                sums!(x[1], k, 3, x[3], k, 6)
            ]
        )
    }

    /// The end of the second pass: columns 0 to 7 of a block from its two halves, shifted
    /// down by 18 and rounded (half by leaving the lower 16 bits, half as they become
    /// bytes), turned about, and out as rows `stride` apart.
    #[inline(always)]
    unsafe fn put((e, o): ([Wide; 4], [Wide; 4]), to: *mut u8, stride: usize) {
        macro_rules! two {
            // (Columns `i` and `i + 4`, which is the difference of the pair 3 - i.)
            ($i:literal) => {{
                let (e, o, f, p) = (e[$i], o[$i], e[3 - $i], o[3 - $i]);
                let a = vaddhn_high_s32(vaddhn_s32(e[0], o[0]), e[1], o[1]);
                let b = vsubhn_high_s32(vsubhn_s32(f[0], p[0]), f[1], p[1]);
                vqrshrun_high_n_s16::<2>(vqrshrun_n_s16::<2>(a), b)
            }};
        }
        let (a, b, c, d) = (two!(0), two!(1), two!(2), two!(3));
        macro_rules! pairs {
            ($trn:ident, $a:expr, $b:expr) => {
                vreinterpretq_u16_u8($trn($a, $b))
            };
        }
        let (even, even2) = (pairs!(vtrn1q_u8, a, b), pairs!(vtrn1q_u8, c, d));
        let (odd, odd2) = (pairs!(vtrn2q_u8, a, b), pairs!(vtrn2q_u8, c, d));
        macro_rules! fours {
            ($trn:ident, $a:expr, $b:expr) => {
                vreinterpretq_u32_u16($trn($a, $b))
            };
        }
        // (Rows 0 and 4, 1 and 5, 2 and 6, 3 and 7, by halves.)
        let rows = [
            fours!(vtrn1q_u16, even, even2),
            fours!(vtrn1q_u16, odd, odd2),
            fours!(vtrn2q_u16, even, even2),
            fours!(vtrn2q_u16, odd, odd2)
        ];
        let two = [vuzp1q_u32(rows[0], rows[1]), vuzp1q_u32(rows[2], rows[3]), vuzp2q_u32(rows[0], rows[1]), vuzp2q_u32(rows[2], rows[3])];
        let mut to = to;
        for (i, two) in two.into_iter().enumerate() {
            let two = vreinterpretq_u8_u32(two);
            vst1_u8(to, vget_low_u8(two));
            to = to.add(stride);
            vst1_u8(to, vget_high_u8(two));
            // (Not past the last row.)
            if i < 3 {
                to = to.add(stride);
            }
        }
    }

    /// 8 rows of 8 numbers turned about.
    #[inline(always)]
    unsafe fn turn(r: &[int16x8_t; 8]) -> [int16x8_t; 8] {
        macro_rules! two {
            ($i:expr) => {
                (vreinterpretq_s32_s16(vtrn1q_s16(r[$i], r[$i + 1])), vreinterpretq_s32_s16(vtrn2q_s16(r[$i], r[$i + 1])))
            };
        }
        macro_rules! four {
            ($a:expr, $b:expr) => {{
                let ((a, b), (c, d)) = ($a, $b);
                [
                    vreinterpretq_s64_s32(vtrn1q_s32(a, c)), vreinterpretq_s64_s32(vtrn1q_s32(b, d)),
                    vreinterpretq_s64_s32(vtrn2q_s32(a, c)), vreinterpretq_s64_s32(vtrn2q_s32(b, d))
                ]
            }};
        }
        let (x, y) = (four!(two!(0), two!(2)), four!(two!(4), two!(6)));
        [
            vreinterpretq_s16_s64(vtrn1q_s64(x[0], y[0])), vreinterpretq_s16_s64(vtrn1q_s64(x[1], y[1])),
            vreinterpretq_s16_s64(vtrn1q_s64(x[2], y[2])), vreinterpretq_s16_s64(vtrn1q_s64(x[3], y[3])),
            vreinterpretq_s16_s64(vtrn2q_s64(x[0], y[0])), vreinterpretq_s16_s64(vtrn2q_s64(x[1], y[1])),
            vreinterpretq_s16_s64(vtrn2q_s64(x[2], y[2])), vreinterpretq_s16_s64(vtrn2q_s64(x[3], y[3]))
        ]
    }

    unsafe fn idct(coefficients: &[i16], steps: &Steps, out: &mut [u8], stride: usize) {
        for (i, some) in coefficients.chunks(64 * SOME).enumerate() {
            let out = &mut out[i * 8 * SOME..];
            if !idct_some(some, steps, out.as_mut_ptr(), stride) {
                idct_plain(some, steps, out, stride);
            }
        }
    }

    /// [`Rows::idct`] of a few blocks. False: a number of theirs is over what may be
    /// (`Steps::room`, [`MOST_OF_COLUMN`]), and what is in `to` is worth nothing.
    unsafe fn idct_some(blocks: &[i16], steps: &Steps, to: *mut u8, stride: usize) -> bool {
        // (By a road the compiler can't see through: it would make a register of each.)
        let by = core::ptr::addr_of!(BY).read_volatile();
        let (k, l) = (vld1q_s16(by.as_ptr()), vld1q_s16(by.as_ptr().add(8)));
        let (zero, middle) = (vdupq_n_s16(0), vdupq_n_s16(4096));
        // The largest and smallest of the blocks' first rows, their next three, their last
        // four, and the largest sum of a column.
        let (mut most, mut least, mut sum) = ([zero; 3], [zero; 3], vdupq_n_u16(0));
        macro_rules! seen {
            ($group:literal, $c:expr) => {
                most[$group] = vmaxq_s16(most[$group], $c);
                least[$group] = vminq_s16(least[$group], $c);
            };
        }
        for (b, block) in blocks.chunks_exact(64).enumerate() {
            let (from, to) = (block.as_ptr(), to.add(b * 8));
            macro_rules! row {
                ($i:expr) => {
                    vld1q_s16(from.add($i * 8))
                };
            }
            macro_rules! step {
                ($c:expr, $i:expr) => {
                    vmulq_s16($c, vld1q_s16(steps.by.0.as_ptr().add($i * 8)))
                };
            }
            let c = [row!(0), row!(1), row!(2), row!(3), row!(4), row!(5), row!(6), row!(7)];
            let top = vorrq_s16(vorrq_s16(c[1], c[2]), c[3]);
            let low = vorrq_s16(vorrq_s16(c[4], c[5]), vorrq_s16(c[6], c[7]));
            let any = vreinterpretq_u64_u32(vpmaxq_u32(vreinterpretq_u32_s16(low), vreinterpretq_u32_s16(vorrq_s16(top, c[0]))));
            if vgetq_lane_u64::<0>(any) | vgetq_lane_u64::<1>(any) >> 32 == 0 {
                // Nothing but the upper left quarter; or not even that.
                let first = |x: int16x8_t| vgetq_lane_u64::<0>(vreinterpretq_u64_s16(x));
                if first(top) | first(c[0]) >> 16 == 0 {
                    let px = vdup_n_u8(flat(block[0], steps));
                    for r in 0..8 {
                        vst1_u8(to.add(r * stride), px);
                    }
                    continue;
                }
                seen!(0, c[0]);
                seen!(1, c[1]);
                seen!(1, c[2]);
                seen!(1, c[3]);
                let x = [step!(c[0], 0), step!(c[1], 1), step!(c[2], 2), step!(c[3], 3)];
                let column = vreinterpretq_u16_s16(vabaq_s16(vabaq_s16(vabaq_s16(vabsq_s16(x[0]), x[1], zero), x[2], zero), x[3], zero));
                sum = vmaxq_u16(sum, column);
                // The first pass, over four columns: rows 0 to 3, and 4 to 7 in the upper halves.
                let x = [vget_low_s16(x[0]), vget_low_s16(x[1]), vget_low_s16(x[2]), vget_low_s16(x[3])];
                let (t0, t2, t3) = (vshll_n_s16::<13>(x[0]), vmull_laneq_s16::<1>(x[2], l), vmull_laneq_s16::<3>(x[2], l));
                let e = [vaddq_s32(t0, t3), vaddq_s32(t0, t2), vsubq_s32(t0, t2), vsubq_s32(t0, t3)];
                let o = [
                    vmlal_laneq_s16::<1>(vmull_laneq_s16::<0>(x[1], k), x[3], k),
                    vmlal_laneq_s16::<4>(vmull_laneq_s16::<1>(x[1], k), x[3], k),
                    vmlal_laneq_s16::<5>(vmull_laneq_s16::<2>(x[1], k), x[3], k),
                    vmlal_laneq_s16::<6>(vmull_laneq_s16::<3>(x[1], k), x[3], k)
                ];
                macro_rules! rows {
                    ($i:literal) => {
                        vrshrn_high_n_s32::<11>(vrshrn_n_s32::<11>(vaddq_s32(e[$i], o[$i])), vsubq_s32(e[3 - $i], o[3 - $i]))
                    };
                }
                let (a, b, c, d) = (rows!(0), rows!(1), rows!(2), rows!(3));
                // Turned about within each half: columns 0 to 3 of all eight rows.
                let (even, even2) = (vreinterpretq_s32_s16(vtrn1q_s16(a, b)), vreinterpretq_s32_s16(vtrn1q_s16(c, d)));
                let (odd, odd2) = (vreinterpretq_s32_s16(vtrn2q_s16(a, b)), vreinterpretq_s32_s16(vtrn2q_s16(c, d)));
                let y = [
                    vaddq_s16(vreinterpretq_s16_s32(vtrn1q_s32(even, even2)), middle),
                    vreinterpretq_s16_s32(vtrn1q_s32(odd, odd2)),
                    vreinterpretq_s16_s32(vtrn2q_s32(even, even2)),
                    vreinterpretq_s16_s32(vtrn2q_s32(odd, odd2))
                ];
                put(first_four(&y, k, l), to, stride);
                continue;
            }
            seen!(0, c[0]);
            seen!(1, c[1]);
            seen!(1, c[2]);
            seen!(1, c[3]);
            seen!(2, c[4]);
            seen!(2, c[5]);
            seen!(2, c[6]);
            seen!(2, c[7]);
            let x = [
                step!(c[0], 0), step!(c[1], 1), step!(c[2], 2), step!(c[3], 3),
                step!(c[4], 4), step!(c[5], 5), step!(c[6], 6), step!(c[7], 7)
            ];
            let mut column = vabsq_s16(x[0]);
            for x in &x[1..] {
                column = vabaq_s16(column, *x, zero);
            }
            sum = vmaxq_u16(sum, vreinterpretq_u16_s16(column));
            let (e, o) = whole(&x, k, l);
            macro_rules! row {
                ($op:ident, $i:expr) => {{
                    let w = $op(e[$i], o[$i]);
                    vrshrn_high_n_s32::<11>(vrshrn_n_s32::<11>(w[0]), w[1])
                }};
            }
            let mut y = turn(&[
                row!(plus, 0), row!(plus, 1), row!(plus, 2), row!(plus, 3),
                row!(minus, 3), row!(minus, 2), row!(minus, 1), row!(minus, 0)
            ]);
            y[0] = vaddq_s16(y[0], middle);
            put(whole(&y, k, l), to, stride);
        }
        (0..3).all(|i| i32::from(vmaxvq_s16(most[i])) <= steps.room[i] && i32::from(vminvq_s16(least[i])) >= -steps.room[i])
            && vmaxvq_u16(sum) <= MOST_OF_COLUMN
    }

    /// 16 samples as `3 * near + far`.
    #[inline(always)]
    unsafe fn three_and_one(near: *const u8, far: *const u8) -> [uint16x8_t; 2] {
        let (near, far, three) = (vld1q_u8(near), vld1q_u8(far), vdupq_n_u8(3));
        [
            vaddw_u8(vmull_u8(vget_low_u8(near), vget_low_u8(three)), vget_low_u8(far)),
            vaddw_high_u8(vmull_high_u8(near, three), far)
        ]
    }

    /// The 32 samples between 16 sums `here`, the last of `before` and the first of `after`.
    #[inline(always)]
    unsafe fn put_h2v2(before: uint16x8_t, here: [uint16x8_t; 2], after: uint16x8_t, out: *mut u8) {
        let seven = vdupq_n_u16(7);
        let (left, right) = ([vextq_u16::<7>(before, here[0]), vextq_u16::<7>(here[0], here[1])], [vextq_u16::<1>(here[0], here[1]), vextq_u16::<1>(here[1], after)]);
        let thrice = [vaddq_u16(here[0], vshlq_n_u16::<1>(here[0])), vaddq_u16(here[1], vshlq_n_u16::<1>(here[1]))];
        let a = vrshrn_high_n_u16::<4>(vrshrn_n_u16::<4>(vaddq_u16(left[0], thrice[0])), vaddq_u16(left[1], thrice[1]));
        let b = vshrn_high_n_u16::<4>(
            vshrn_n_u16::<4>(vaddq_u16(vaddq_u16(right[0], seven), thrice[0])),
            vaddq_u16(vaddq_u16(right[1], seven), thrice[1])
        );
        vst2q_u8(out, uint8x16x2_t(a, b));
    }

    /// (At the ends a row goes on as its last sample: that is `4 * here` there.)
    unsafe fn h2v2(near: &[u8], far: &[u8], out: &mut [u8]) {
        let n = near.len();
        if n < 16 {
            return h2v2_plain(near, far, out);
        }
        let (p, q, to) = (near.as_ptr(), far.as_ptr(), out.as_mut_ptr());
        let one = |x: usize| vdupq_n_u16(u16::from(near[x]) * 3 + u16::from(far[x]));
        let (mut x, mut before, mut here) = (0, one(0), three_and_one(p, q));
        while x + 32 <= n {
            let next = three_and_one(p.add(x + 16), q.add(x + 16));
            put_h2v2(before, here, next[0], to.add(2 * x));
            (before, here) = (here[1], next);
            x += 16;
        }
        put_h2v2(before, here, one((x + 16).min(n - 1)), to.add(2 * x));
        if x + 16 < n {
            let x = n - 16;
            put_h2v2(one(x - 1), three_and_one(p.add(x), q.add(x)), one(n - 1), to.add(2 * x));
        }
    }

    #[inline(always)]
    unsafe fn put_h2v1(before: uint8x16_t, here: uint8x16_t, after: uint8x16_t, out: *mut u8) {
        let (left, right) = (vextq_u8::<15>(before, here), vextq_u8::<1>(here, after));
        let (three, one) = (vdupq_n_u8(3), vdupq_n_u16(1));
        let thrice = [vmull_u8(vget_low_u8(here), vget_low_u8(three)), vmull_high_u8(here, three)];
        let nearly = [vaddq_u16(thrice[0], one), vaddq_u16(thrice[1], one)];
        let a = vshrn_high_n_u16::<2>(vshrn_n_u16::<2>(vaddw_u8(nearly[0], vget_low_u8(left))), vaddw_high_u8(nearly[1], left));
        let b = vrshrn_high_n_u16::<2>(vrshrn_n_u16::<2>(vaddw_u8(thrice[0], vget_low_u8(right))), vaddw_high_u8(thrice[1], right));
        vst2q_u8(out, uint8x16x2_t(a, b));
    }

    unsafe fn h2v1(row: &[u8], out: &mut [u8]) {
        let n = row.len();
        if n < 16 {
            return h2v1_plain(row, out);
        }
        let (p, to) = (row.as_ptr(), out.as_mut_ptr());
        let one = |x: usize| vdupq_n_u8(row[x]);
        let (mut x, mut before, mut here) = (0, one(0), vld1q_u8(p));
        while x + 32 <= n {
            let next = vld1q_u8(p.add(x + 16));
            put_h2v1(before, here, next, to.add(2 * x));
            (before, here) = (here, next);
            x += 16;
        }
        put_h2v1(before, here, one((x + 16).min(n - 1)), to.add(2 * x));
        if x + 16 < n {
            let x = n - 16;
            put_h2v1(one(x - 1), vld1q_u8(p.add(x)), one(n - 1), to.add(2 * x));
        }
    }

    /// 16 pixels ([`super::some_rgb`]). `vqrdmulh` by half a constant is the product
    /// shifted down by 16 and rounded: exact for blue's, which is even, and for every
    /// `cr` there is with red's (the test goes over all colours).
    #[inline(always)]
    unsafe fn some_rgb(y: *const u8, cb: *const u8, cr: *const u8, out: *mut u8, k: int16x8_t) {
        let (y, cb, cr, middle) = (vld1q_u8(y), vld1q_u8(cb), vld1q_u8(cr), vdupq_n_u8(128));
        macro_rules! half {
            ($less:ident, $with:ident, $half:ident) => {{
                let (cb, cr) = (vreinterpretq_s16_u16($less($half!(cb), $half!(middle))), vreinterpretq_s16_u16($less($half!(cr), $half!(middle))));
                let r = vaddq_s16(cr, vqrdmulhq_laneq_s16::<0>(cr, k));
                let b = vaddq_s16(vshlq_n_s16::<1>(cb), vqrdmulhq_laneq_s16::<1>(cb, k));
                let g = vrshrn_high_n_s32::<16>(
                    vrshrn_n_s32::<16>(vmlal_laneq_s16::<3>(vmull_laneq_s16::<2>(vget_low_s16(cb), k), vget_low_s16(cr), k)),
                    vmlal_high_laneq_s16::<3>(vmull_high_laneq_s16::<2>(cb, k), cr, k)
                );
                let with = |c: int16x8_t| vreinterpretq_s16_u16($with(vreinterpretq_u16_s16(c), $half!(y)));
                (with(r), with(vsubq_s16(g, cr)), with(b))
            }};
        }
        macro_rules! low {
            ($x:expr) => {
                vget_low_u8($x)
            };
        }
        macro_rules! high {
            ($x:expr) => {
                $x
            };
        }
        let (a, b) = (half!(vsubl_u8, vaddw_u8, low), half!(vsubl_high_u8, vaddw_high_u8, high));
        let bytes = |a: int16x8_t, b: int16x8_t| vqmovun_high_s16(vqmovun_s16(a), b);
        vst3q_u8(out, uint8x16x3_t(bytes(a.0, b.0), bytes(a.1, b.1), bytes(a.2, b.2)));
    }

    unsafe fn rgb(y: &[u8], cb: &[u8], cr: &[u8], out: &mut [u8]) {
        static BY: [i16; 8] = [13173, -7471, -22554, 18734, 0, 0, 0, 0];
        let k = vld1q_s16(core::ptr::addr_of!(BY).read_volatile().as_ptr());
        let w = y.len();
        let mut x = 0;
        while x + 16 <= w {
            some_rgb(y.as_ptr().add(x), cb.as_ptr().add(x), cr.as_ptr().add(x), out.as_mut_ptr().add(x * 3), k);
            x += 16;
        }
        if x < w {
            let mut rows = [[0u8; 16]; 3];
            for (part, row) in rows.iter_mut().zip([y, cb, cr]) {
                part[..w - x].copy_from_slice(&row[x..]);
            }
            let mut px = [0u8; 48];
            some_rgb(rows[0].as_ptr(), rows[1].as_ptr(), rows[2].as_ptr(), px.as_mut_ptr(), k);
            out[x * 3..].copy_from_slice(&px[..(w - x) * 3]);
        }
    }

    unsafe fn grey(y: &[u8], out: &mut [u8]) {
        let (w, mut x) = (y.len(), 0);
        while x + 16 <= w {
            let v = vld1q_u8(y.as_ptr().add(x));
            vst3q_u8(out.as_mut_ptr().add(x * 3), uint8x16x3_t(v, v, v));
            x += 16;
        }
        grey_plain(&y[x..], &mut out[x * 3..]);
    }
}

#[cfg(test)]
#[path = "../../../../src/guarded.rs"]
mod guarded;

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;
    use super::guarded::Guarded;
    use crate::color_convert::libjpeg::ycc_to_rgb;

    /// How many rounds; `DFV_ROUNDS` for more of them.
    fn rounds(usual: usize) -> usize {
        std::env::var("DFV_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(1) * usual
    }

    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> u32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) as u32
        }
        fn within(&mut self, most: i32) -> i32 {
            (self.next() % (2 * most as u32 + 1)) as i32 - most
        }
    }

    /// Blocks of every kind: like a picture's, full of large numbers, one number
    /// alone, at the very edge of what 16 bits take, and far beyond it.
    fn block(d: &mut Dice, out: &mut [i16]) {
        out.fill(0);
        let kind = d.next() % 8;
        let count = [1, 3, 12, 64, 1, 2, 64, 64][kind as usize];
        let most = [2047, 200, 60, 1023, 32767, 16383, 300, 32767][kind as usize];
        out[0] = d.within(most) as i16;
        for _ in 1..count {
            let at = if kind == 2 { d.next() % 20 } else { d.next() % 64 };
            out[at as usize] = d.within(most) as i16;
        }
        if kind == 4 && d.next() % 2 == 0 {
            out[0] = 0;
            out[(d.next() % 64) as usize] = [i16::MIN, i16::MAX, -1, 1][(d.next() % 4) as usize];
        }
    }

    fn steps(d: &mut Dice) -> [i32; 64] {
        let most = [1, 3, 20, 255, 16384, 65535][(d.next() % 6) as usize];
        core::array::from_fn(|_| (1 + d.next() % most) as i32)
    }

    #[test]
    fn the_idct_is_libjpegs() {
        let (mut d, mut within) = (Dice(0x1234_5678_9ABC_DEF1), 0);
        for round in 0..rounds(6000) {
            let qt = steps(&mut d);
            let s = Steps::new(&qt);
            let blocks = 1 + round % 9;
            let mut c = vec![0i16; blocks * 64];
            for b in c.chunks_mut(64) {
                block(&mut d, b);
            }
            let stride = blocks * 8 + (d.next() % 3) as usize * 5;
            let mut want = vec![7u8; stride * 8];
            for (i, b) in c.chunks(64).enumerate() {
                let (mut x, mut px) = (core::array::from_fn(|k| i32::from(b[k]).wrapping_mul(qt[k])), [0i16; 64]);
                within += usize::from(x.iter().all(|x: &i32| x.abs() < 2000));
                if x[1..].iter().zip(&b[1..]).all(|(_, &b)| b == 0) {
                    px.fill((x[0].wrapping_add(1028) >> 3).clamp(0, 255) as i16);
                } else {
                    idct_islow(&mut x, &mut px, 8);
                }
                for (k, &p) in px.iter().enumerate() {
                    want[k / 8 * stride + i * 8 + k % 8] = p as u8;
                }
            }
            for rows in Rows::all() {
                let mut got = vec![7u8; stride * 8];
                rows.idct(&c, &s, &mut got, stride);
                assert!(got == want, "{} round {round}", rows.name);
            }
        }
        assert!(within > rounds(6000) / 4, "too few like a picture's: {within}");
    }

    /// Every coefficient at the last number that is taken in 16 bits, and one over it.
    #[test]
    fn the_idct_at_its_edges() {
        for q in [1, 2, 3, 7, 16, 100, 255, 5461, 5462, 16383, 16384, 32768, 65535] {
            let s = Steps::new(&[q; 64]);
            for off in -2..=2 {
                let v = (MOST / q + off).clamp(-32768, 32767) as i16;
                for signs in 0..64u32 {
                    let mut c = [0i16; 128];
                    for (i, c) in c.iter_mut().enumerate() {
                        let up = [i % 2 == 0, i % 8 < 4, i / 8 % 2 == 0, true, i % 3 == 0, i == 9][signs as usize % 6];
                        *c = if signs >= 32 && i % 8 != 0 { 0 } else if up { v } else { -v };
                    }
                    let mut want = [0u8; 128];
                    for b in 0..2 {
                        idct_plain(&c[b * 64..b * 64 + 64], &s, &mut want[b * 8..], 16);
                    }
                    for rows in Rows::all() {
                        let mut got = [0u8; 128];
                        rows.idct(&c, &s, &mut got, 16);
                        assert!(got == want, "{} step {q}, {v}, signs {signs}", rows.name);
                    }
                }
            }
        }
    }

    #[test]
    fn upsampling_is_libjpegs() {
        let mut d = Dice(99);
        for n in (3..90).chain([255, 256, 257, 258, 259, 513, 514, 515, 1000]) {
            for round in 0..rounds(4) {
                let mut row = |all: bool| -> Vec<u8> {
                    (0..n).map(|_| if all { d.next() as u8 } else { [0, 255][d.next() as usize % 2] }).collect()
                };
                let (near, far) = (row(round % 2 == 0), row(round % 2 == 0));
                let s = |i: usize| i32::from(near[i]);
                let t = |i: usize| 3 * i32::from(near[i]) + i32::from(far[i]);
                let (mut one, mut two) = (Vec::new(), Vec::new());
                for i in 0..n {
                    one.push(if i == 0 { near[0] } else { ((3 * s(i) + s(i - 1) + 1) >> 2) as u8 });
                    one.push(if i == n - 1 { near[i] } else { ((3 * s(i) + s(i + 1) + 2) >> 2) as u8 });
                    two.push(((if i == 0 { 4 * t(0) } else { 3 * t(i) + t(i - 1) } + 8) >> 4) as u8);
                    two.push(((if i == n - 1 { 4 * t(i) } else { 3 * t(i) + t(i + 1) } + 7) >> 4) as u8);
                }
                for rows in Rows::all() {
                    let mut out = vec![0; 2 * n];
                    rows.h2v1(&near, &mut out);
                    assert!(out == one, "{} h2v1 {n}", rows.name);
                    rows.h2v2(&near, &far, &mut out);
                    assert!(out == two, "{} h2v2 {n}", rows.name);
                }
            }
        }
    }

    /// All 16.7 million colours.
    #[test]
    fn every_colour_is_libjpegs() {
        let y: Vec<u8> = (0..=255).chain(0..=36).collect();
        for cb in 0..=255u8 {
            for cr in 0..=255u8 {
                let want: Vec<u8> = y.iter().flat_map(|&y| ycc_to_rgb(i32::from(y), i32::from(cb), i32::from(cr))).collect();
                for rows in Rows::all().iter().skip(1) {
                    // (The last pixels too, however many are left over.)
                    let w = y.len() - usize::from(cb % 37);
                    let mut out = vec![0; w * 3];
                    rows.rgb(&y, &vec![cb; w], &vec![cr; w], &mut out);
                    assert!(out == want[..w * 3], "{} {cb} {cr}", rows.name);
                }
            }
        }
        // Each pixel with its own.
        let mut d = Dice(5);
        for _ in 0..rounds(300) {
            let w = 1 + d.next() as usize % 200;
            let [y, cb, cr] = [0; 3].map(|_| (0..w).map(|_| d.next() as u8).collect::<Vec<_>>());
            let want: Vec<u8> = (0..w).flat_map(|i| ycc_to_rgb(i32::from(y[i]), i32::from(cb[i]), i32::from(cr[i]))).collect();
            for rows in Rows::all() {
                let mut out = vec![0; w * 3];
                rows.rgb(&y, &cb, &cr, &mut out);
                assert!(out == want, "{}", rows.name);
                rows.grey(&y, &mut out);
                assert!(out.chunks(3).zip(&y).all(|(px, &y)| px == [y; 3]), "{} grey", rows.name);
            }
        }
    }

    /// Nothing outside the rows is read or written: they lie at the edge of memory that may
    /// not be touched, after them and before them (P6-R5n).
    #[test]
    fn the_rows_are_all_that_is_touched() {
        let mut d = Dice(77);
        for n in (3..=70).chain([127, 128, 129, 300]) {
            for end in [true, false] {
                let mut row = |len: usize| Guarded::of(&(0..len).map(|_| d.next() as u8).collect::<Vec<_>>(), end);
                let (y, cb, cr) = (row(n), row(n), row(n));
                let blocks = n.div_ceil(8);
                let mut c = Guarded::new(blocks * 128, end);
                for b in 0..blocks {
                    let mut one = [0i16; 64];
                    block(&mut d, &mut one);
                    c[b * 128..][..128].copy_from_slice(&one.map(i16::to_ne_bytes).concat());
                }
                let s = Steps::new(&steps(&mut d));
                let stride = blocks * 8 + n % 3;
                let made = |rows: &Rows| {
                    let mut out = [(); 5].map(|_| Guarded::new(0, end));
                    out[0] = Guarded::new(7 * stride + blocks * 8, end);
                    for (out, by) in out[1..].iter_mut().zip([2, 2, 3, 3]) {
                        *out = Guarded::new(by * n, end);
                    }
                    // SAFETY: so many numbers of 16 bits, at a multiple of 16 bytes.
                    let c = unsafe { core::slice::from_raw_parts(c.as_ptr().cast::<i16>(), blocks * 64) };
                    rows.idct(c, &s, &mut out[0], stride);
                    rows.h2v1(&y, &mut out[1]);
                    rows.h2v2(&y, &cb, &mut out[2]);
                    rows.rgb(&y, &cb, &cr, &mut out[3]);
                    rows.grey(&y, &mut out[4]);
                    out.map(|o| o.to_vec())
                };
                let all = Rows::all();
                let want = made(&all[0]);
                assert!(all.iter().all(|rows| made(rows) == want), "{n}");
            }
        }
    }
}
