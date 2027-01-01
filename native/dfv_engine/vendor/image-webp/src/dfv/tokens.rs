//! DFV CHANGE (new file, P6-N3b): the coefficients of a macroblock, read faster.
//!
//! The decisions are those of `BoolReader` (libwebp's `VP8GetBit`), and so is the
//! order of `parse` (its `ParseResiduals` and `GetCoeffsFast`), but
//! - the unread bits stand at the top of the window, so that a decision takes no
//!   shift by a changing amount before its compare;
//! - the window is filled once a coefficient, not looked at in every decision;
//! - the reader is handed on by value, so that it stays in registers;
//! - what is done after a decision is written out behind both of its answers: the
//!   processor goes on by its guess and doesn't wait for the compare;
//! - whether another zero follows can be guessed least (by the file's own probabilities a
//!   detailed photo's is guessed wrong two times in five, and two of three wrong guesses
//!   are of this question): there the next decision's split is
//!   worked out for both answers before the jump, so that after a wrong guess the other one
//!   is ready. (8% of the whole. For the other questions it gave nothing.)
//!
//! It is only used while a partition holds more than any macroblock can take
//! ([`may`]); `BoolReader`, with its rule for data that runs out, reads the rest.

use super::{nz_code_bits, transform_wht, BoolReader, Proba, Quant, BANDS, MB_COEFFS};

/// More bytes than the coefficients of a macroblock can take: 25 blocks of 16, each of at
/// most 19 decisions (7 for its size, 11 of the largest one's bits, the sign) of at most 7
/// bits; and the window.
pub(super) const ROOM: usize = MOST + 8;
const MOST: usize = 8192;
const _: () = assert!(25 * 16 * 19 * 7 / 8 < MOST - 8);

/// Whether `parse` can read the next macroblock. (It leaves enough bits for the decision
/// after it. No writer begins with 255: the first decisions would be of a number beyond
/// their range, and `Window` has no room for that.)
#[inline(always)]
pub(super) fn may(br: &BoolReader) -> bool {
    br.buf.len() - br.pos >= ROOM && br.bits >= 0 && br.buf[0] != 255
}

/// The probabilities by position (17, the last one for "after the 16th") instead of by
/// band, with room between them so that their places are had by shifts.
/// Each is there with what it lacks to 256.
pub(super) type Places = [[[[Prob; 16]; 4]; 17]; 4];
type Prob = (u8, u8);

const fn prob(p: u8) -> Prob {
    // (0 splits every range where 1 does.)
    let p = if p == 0 { 1 } else { p };
    (p, p.wrapping_neg())
}

pub(super) fn places(proba: &Proba) -> Box<Places> {
    let mut to: Box<Places> = Box::new([[[[(1, 255); 16]; 4]; 17]; 4]);
    for (to, from) in to.iter_mut().zip(proba) {
        for (to, band) in to.iter_mut().zip(BANDS) {
            for (to, from) in to.iter_mut().zip(&from[band]) {
                to.iter_mut().zip(from).for_each(|(to, &p)| *to = prob(p));
            }
        }
    }
    to
}

/// What a macroblock is read from.
type Bytes = [u8; ROOM];

#[derive(Clone, Copy)]
struct Window {
    /// The bits not yet used, from the top.
    value: u64,
    /// The range as the last decision left it, 1 to 255: it, `value` and `have` are still to
    /// be moved up until it is 128 or more.
    range: u32,
    /// How many of `value`'s bits count (those below them are the file's too, or 0).
    have: u32,
    /// The next byte of its `Bytes`.
    pos: usize,
    /// Every size of more than 1 times its quantiser, or'ed.
    sizes: u32,
}

impl Window {
    #[inline(always)]
    fn of(br: &BoolReader) -> Window {
        let have = (br.bits + 8) as u32;
        Window { value: br.value << (64 - have), range: br.range + 1, have, pos: 0, sizes: 0 }
    }

    /// Back to `br`, which reads on from the same place.
    #[inline(always)]
    fn put(mut self, br: &mut BoolReader) {
        self.norm();
        br.value = self.value >> (64 - self.have);
        br.bits = self.have as i32 - 8;
        br.range = self.range - 1;
        br.pos += self.pos;
    }

    /// At least 56 bits: enough for 7 decisions, and for `block`'s and `large`'s until they
    /// fill it again and one more (those of set probabilities, and the sign, take 2 at most).
    /// Gives what it was.
    #[inline(always)]
    fn fill(&mut self, buf: &Bytes) -> u64 {
        let was = self.value;
        let at = self.pos & (MOST - 1);
        let word: [u8; 8] = buf[at..at + 8].try_into().unwrap();
        self.value |= u64::from_be_bytes(word) >> (self.have & 63);
        self.pos += (63 - self.have as usize) >> 3;
        self.have |= 56;
        was
    }

    #[inline(always)]
    fn norm(&mut self) -> u32 {
        let n = self.range.leading_zeros() & 7;
        self.range <<= n;
        self.value <<= n;
        self.have -= n;
        n
    }

    /// Where the range is split: 1 + ((range - 1) * prob >> 8), the range moved up. (The
    /// multiplication is what takes longest, so it doesn't wait for that move.)
    #[inline(always)]
    fn split(&mut self, (prob, lacks): Prob) -> (u32, u64, u32) {
        let part = self.range * u32::from(prob);
        let n = self.norm();
        let s = ((part << n) + u32::from(lacks)) >> 8;
        (s, u64::from(s) << 56, n)
    }

    /// `split` for a range that isn't the window's yet: how far it moves up, and the split.
    #[inline(always)]
    fn ahead(range: u32, (prob, lacks): Prob) -> (u32, u32) {
        let n = range.leading_zeros() & 7;
        (n, ((range * u32::from(prob) << n) + u32::from(lacks)) >> 8)
    }

    /// `split`, as `ahead` had it.
    #[inline(always)]
    fn split_as(&mut self, (n, s): (u32, u32)) -> (u32, u64, u32) {
        self.range <<= n;
        self.value <<= n;
        self.have -= n;
        (s, u64::from(s) << 56, n)
    }

    /// `VP8GetSigned`: `v` or `-v`.
    #[inline(always)]
    fn signed(&mut self, v: i32) -> i32 {
        self.norm();
        let s = (self.range + 1) >> 1;
        let big = u64::from(s) << 56;
        let minus = self.value >= big;
        let m = -i32::from(minus);
        self.value -= if minus { big } else { 0 };
        self.range = if minus { self.range - s } else { s };
        // (Half of the range at most: it moves up by one, if it isn't 128 already.)
        (v ^ m) - m
    }
}

/// A decision, and what follows either answer.
macro_rules! bit {
    ($r:ident, $prob:expr, $one:expr, $zero:expr) => {{
        let was = $r.value;
        bit!($r, was, $prob, $one, $zero)
    }};
    // `$was`: the window before it was filled, which is known some steps sooner.
    ($r:ident, $was:ident, $prob:expr, $one:expr, $zero:expr) => {{
        let (s, big, n) = $r.split($prob);
        if $was << n >= big {
            $r.value -= big;
            $r.range -= s;
            $one
        } else {
            $r.range = s;
            $zero
        }
    }};
}

/// The two as they are, but both worked out here: the compiler would put each off until
/// after the jump, to where it is used.
#[inline(always)]
#[allow(unsafe_code, unused_mut)]
fn now(mut a: (u32, u32), mut b: (u32, u32)) -> [(u32, u32); 2] {
    // SAFETY: a comment.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::asm!("/* {:e} {:e} {:e} {:e} */", inout(reg) a.0, inout(reg) a.1, inout(reg) b.0, inout(reg) b.1, options(nomem, nostack, preserves_flags));
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        std::arch::asm!("/* {:w} {:w} {:w} {:w} */", inout(reg) a.0, inout(reg) a.1, inout(reg) b.0, inout(reg) b.1, options(nomem, nostack, preserves_flags));
    }
    [a, b]
}

/// `GetLargeValue`. Given: a window just filled. Left in it: enough for the sign.
#[inline(always)]
fn large(mut r: Window, was: u64, buf: &Bytes, p: &[Prob; 16]) -> (Window, i32) {
    let v = bit!(
        r,
        was,
        p[3],
        bit!(
            r,
            p[6],
            {
                const CATS: [&[u8]; 4] = [
                    &[173, 148, 140],
                    &[176, 155, 140, 135],
                    &[180, 157, 141, 134, 130],
                    &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129],
                ];
                let cat = bit!(r, p[8], 2 + bit!(r, p[10], 1, 0), bit!(r, p[9], 1, 0));
                let mut v = 0;
                for &t in CATS[cat] {
                    if r.have < 24 {
                        r.fill(buf);
                    }
                    v = bit!(r, prob(t), v + v + 1, v + v);
                }
                v + 3 + (8 << cat)
            },
            bit!(r, p[7], 7 + bit!(r, prob(165), 2, 0) + bit!(r, prob(145), 1, 0), 5 + bit!(r, prob(159), 1, 0))
        ),
        bit!(r, p[4], 3 + bit!(r, p[5], 1, 0), 2)
    );
    (r, v)
}

/// `GetCoeffsFast`.
#[inline(always)]
fn block(mut r: Window, buf: &Bytes, probs: &[[[Prob; 16]; 4]; 17], ctx: usize, dq: [i32; 2], first: usize, out: &mut [i16; 16]) -> (Window, usize) {
    const ZIGZAG: [u8; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
    let mut n = first;
    let mut p = &probs[n][ctx & 3];
    while n < 16 {
        let was = r.fill(buf);
        bit!(r, was, p[0], {}, return (r, n));
        let mut was = r.value;
        let mut next = Window::ahead(r.range, p[1]);
        let more = loop {
            // Another zero?
            let (s, big, k) = r.split_as(next);
            let further = &probs[n + 1][0];
            let [zero, other] = now(Window::ahead(s, further[1]), Window::ahead(r.range - s, p[2]));
            if was << k >= big {
                r.value -= big;
                r.range -= s;
                break other;
            }
            r.range = s;
            next = zero;
            n += 1;
            if n == 16 {
                return (r, 16);
            }
            p = further;
            was = r.fill(buf);
        };
        let at = usize::from(ZIGZAG[n & 15] & 15);
        let q = dq[usize::from(n > 0)];
        n += 1;
        let (s, big, _) = r.split_as(more);
        let v = if r.value >= big {
            r.value -= big;
            r.range -= s;
            let was = r.fill(buf);
            let (to, v) = large(r, was, buf, p);
            r = to;
            p = &probs[n][2];
            r.sizes |= (v * q) as u32;
            v * q
        } else {
            r.range = s;
            p = &probs[n][1];
            q
        };
        out[at] = r.signed(v) as i16;
    }
    (r, 16)
}

/// `read`, as this processor does it best.
pub(super) type Parse = fn(&mut BoolReader, &Places, &Quant, bool, &mut (u8, u8), &mut (u8, u8), &mut [i16; MB_COEFFS]) -> (u32, u32, bool);

pub(super) fn parser() -> Parse {
    #[cfg(target_arch = "x86_64")]
    if super::HELD.load(std::sync::atomic::Ordering::Relaxed) >= 3 && is_x86_feature_detected!("bmi2") && is_x86_feature_detected!("lzcnt") {
        // The first bit of a number, and shifts by `n`, in one step.
        #[target_feature(enable = "bmi2,lzcnt")]
        fn best(
            br: &mut BoolReader,
            probs: &Places,
            q: &Quant,
            is_i4x4: bool,
            top: &mut (u8, u8),
            left: &mut (u8, u8),
            dst: &mut [i16; MB_COEFFS],
        ) -> (u32, u32, bool) {
            read(br, probs, q, is_i4x4, top, left, dst)
        }
        // SAFETY: it has them.
        #[allow(unsafe_code)]
        return |br, probs, q, is_i4x4, top, left, dst| unsafe { best(br, probs, q, is_i4x4, top, left, dst) };
    }
    |br, probs, q, is_i4x4, top, left, dst| read(br, probs, q, is_i4x4, top, left, dst)
}

/// `ParseResiduals`, as `parse_residuals`: gives (`non_zero_y`, `non_zero_uv`), and `MbInfo::wide`.
#[inline(always)]
fn read(
    br: &mut BoolReader,
    probs: &Places,
    q: &Quant,
    is_i4x4: bool,
    top: &mut (u8, u8),
    left: &mut (u8, u8),
    dst: &mut [i16; MB_COEFFS],
) -> (u32, u32, bool) {
    let buf: &Bytes = br.buf[br.pos..].first_chunk().unwrap();
    let mut r = Window::of(br);
    let (blocks, _) = dst.as_chunks_mut::<16>();
    let (first, ac) = if !is_i4x4 {
        let mut dc = [0i16; 16];
        let (to, nz) = block(r, buf, &probs[1], usize::from(top.1 + left.1), q.y2, 0, &mut dc);
        r = to;
        (top.1, left.1) = (u8::from(nz > 0), u8::from(nz > 0));
        r.sizes = 0;
        if nz > 1 {
            transform_wht(&dc, blocks);
            r.sizes |= blocks[..16].iter().fold(0, |m, b| m | u32::from(b[0].unsigned_abs()));
        } else if nz > 0 {
            let dc0 = ((i32::from(dc[0]) + 3) >> 3) as i16;
            r.sizes |= u32::from(dc0.unsigned_abs());
            blocks[..16].iter_mut().for_each(|b| b[0] = dc0);
        }
        (1, &probs[0])
    } else {
        (0, &probs[3])
    };
    // A bit a block: whether the one above, and the one to the left, has any.
    let (mut above, mut beside) = (u32::from(top.0), u32::from(left.0));
    let mut nz_y = 0;
    for y in 0..4 {
        let mut l = beside >> y & 1;
        for x in 0..4 {
            let b = &mut blocks[4 * y + x];
            let (to, nz) = block(r, buf, ac, (l + (above >> x & 1)) as usize, q.y1, first, b);
            r = to;
            l = u32::from(nz > first);
            above = above & !(1 << x) | l << x;
            nz_y = nz_code_bits(nz_y, nz, b[0] != 0);
        }
        beside = beside & !(1 << y) | l << y;
    }
    let mut nz_uv = 0;
    for ch in [0, 2] {
        let mut nz_coeffs = 0;
        for y in 0..2 {
            let mut l = beside >> (4 + ch + y) & 1;
            for x in 0..2 {
                let (b, at) = (&mut blocks[16 + 2 * ch + 2 * y + x], 4 + ch + x);
                let (to, nz) = block(r, buf, &probs[2], (l + (above >> at & 1)) as usize, q.uv, 0, b);
                r = to;
                l = u32::from(nz > 0);
                above = above & !(1 << at) | l << at;
                nz_coeffs = nz_code_bits(nz_coeffs, nz, b[0] != 0);
            }
            beside = beside & !(1 << (4 + ch + y)) | l << (4 + ch + y);
        }
        nz_uv |= nz_coeffs << (4 * ch);
    }
    (top.0, left.0) = (above as u8, beside as u8);
    r.put(br);
    (nz_y, nz_uv, r.sizes >= 2048)
}
