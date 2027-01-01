//! Code blocks written (T.800, annexes C and D), 64 x 64 coefficients at
//! most, on the boards of the reader (`rare::jp2::block`): a word holds the
//! significance of 32 samples and of all their neighbours.
//!
//! A pass is made in two steps. The first goes over the boards and lists the
//! pass's symbols, each with its context. A writer knows the bits beforehand,
//! so nothing has to be guessed here: the bit is added to what follows and
//! never asked for. The second runs the list through the arithmetic coder.

use super::wave::Whole;
use crate::rare::jp2::block::{near, window, FIRST, INNER, LAST, MORE, RUN, SIGNS, STATES, TOP, BOTTOM, UNIFORM, ZERO};

/// A block's side at most.
pub const SIDE: usize = 64;
/// Its boards: 16 stripes of 8.
const BOARDS: usize = 128;
/// A stripe's with those around it.
const STRIDE: usize = 8 + 2;
const ROOM: usize = STRIDE * (16 + 2);
/// A pass's symbols: two for each sample at most, and three for a run.
const SYMBOLS: usize = 1 << 14;
/// Bytes of a block. (16 planes and the signs of 4,096 samples are 8.7 KB,
/// and an arithmetic coder that adapts makes little more of the worst.)
const BYTES: usize = 1 << 15;
/// Bits kept below a coefficient of the 9/7 wavelet, to measure what is lost.
pub const FINE: u32 = 6;
/// Bit planes there is room for. (16 bits without loss, their colours mixed,
/// have 19 at most.)
const PLANES: usize = 32;

/// Up to where a block may be cut off, and what that gives.
#[derive(Clone, Copy, Debug)]
pub struct Cut {
    pub passes: u32,
    /// Bytes up to there.
    pub bytes: u32,
    /// The squared error that has gone by then, in quantiser steps.
    pub gain: f64,
}

// -- The arithmetic coder (annex C.2) ----------------------------------------------------

/// What a symbol does in a state: Qe, whether it is the unlikely one, and the
/// state that follows once the interval has been made larger.
#[derive(Clone, Copy)]
struct Step {
    qe: u16,
    unlikely: bool,
    next: u8,
}

/// By twice the state (of table C.2, twice, with its likely symbol) with the
/// symbol. (Room for any byte's number.)
const STEPS: [Step; 512] = {
    let mut t = [Step { qe: 0x5601, unlikely: false, next: 0 }; 512];
    let mut i = 0;
    while i < 47 * 4 {
        let ((qe, likely, unlikely, switch), mps, symbol) = (STATES[i / 4], (i / 2 % 2) as u8, (i % 2) as u8);
        t[i] = if symbol == mps {
            Step { qe, unlikely: false, next: likely * 2 + mps }
        } else {
            Step { qe, unlikely: true, next: unlikely * 2 + (mps ^ switch as u8) }
        };
        i += 1;
    }
    t
};

const FRESH: [u8; 32] = {
    let mut state = [0; 32];
    (state[0], state[RUN], state[UNIFORM]) = (4 * 2, 3 * 2, 46 * 2);
    state
};

/// The registers of figure C.4.
#[derive(Clone, Copy)]
struct Mq {
    a: u32,
    c: u32,
    /// Shifts until the next byte is ready.
    left: u32,
    /// Where the last byte lies that a carry may still change.
    at: usize,
}

impl Mq {
    const START: Mq = Mq { a: 0x8000, c: 0, left: 12, at: 0 };

    /// A byte goes out (figure C.8). `out[0]` lies before the first.
    #[inline(always)]
    fn byte_out(&mut self, out: &mut [u8; BYTES]) {
        let last = &mut out[self.at & BYTES - 1];
        // (After a 0xFF a carry stays in the byte that follows.)
        if *last != 0xFF {
            *last += (self.c >> 27) as u8;
            self.c &= (1 << 27) - 1;
        }
        // After a 0xFF come 7 bits only.
        let bits = 8 - (*last == 0xFF) as u32;
        self.at += 1;
        out[self.at & BYTES - 1] = (self.c >> 27 - bits) as u8;
        self.c &= (1 << 27 - bits) - 1;
        self.left = bits;
    }

    #[inline(always)]
    fn shift(&mut self, mut by: u32, out: &mut [u8; BYTES]) {
        while by >= self.left {
            self.c <<= self.left;
            by -= self.left;
            self.byte_out(out);
        }
        self.c <<= by;
        self.left -= by;
    }

    /// The end (figure C.11).
    fn flush(&mut self, out: &mut [u8; BYTES]) {
        let top = self.c + self.a;
        self.c |= 0xFFFF;
        if self.c >= top {
            self.c -= 0x8000;
        }
        for _ in 0..2 {
            self.c <<= self.left;
            self.byte_out(out);
        }
    }

    /// How many bytes the decoder needs to have all symbols up to here, once
    /// the whole code is in `out`: it reads ones after the last, and what it
    /// then has must lie in the interval (`self`, which had `byte` at `at`).
    ///
    /// (OpenJPEG always takes `at + 2`. That is a byte too many as a rule, and
    /// too few where the code lies at the interval's upper end: the last
    /// symbols of such a block come out wrong.)
    fn enough(&self, byte: u8, end: usize, out: &[u8; BYTES]) -> usize {
        // In the registers' units, with 64 bits after the point.
        let mut unit = 27 - self.left + 64;
        let (low, top) = ((self.c as u128) << 64, ((self.c + self.a) as u128) << 64);
        let mut n = self.at;
        let mut code = ((out[n & BYTES - 1] != byte) as u128) << unit;
        // (What comes after a 0xFF may have a carry for it: then the ones are
        // less than the code.)
        while n < end && !(low + 1..=top).contains(&(code + (1 << unit))) {
            n += 1;
            unit = unit.saturating_sub(8 - (out[n - 1 & BYTES - 1] == 0xFF) as u32);
            code += (out[n & BYTES - 1] as u128) << unit;
        }
        // No part of a code may end with 0xFF; read as ones it comes back.
        // (And none is empty: after a 0xFF there comes no other.)
        while out[n & BYTES - 1] == 0xFF {
            n -= 1;
        }
        if n == 0 { 1 + (out[1] == 0xFF) as usize } else { n }
    }
}

// -- A block ------------------------------------------------------------------------------

/// The boards of a block.
#[derive(Clone, Copy, Default)]
struct Shape {
    w: usize,
    h: usize,
    across: usize,
    stripes: usize,
}

impl Shape {
    /// The samples of a board that are in the block.
    #[inline(always)]
    fn inside(&self, stripe: usize, board: usize) -> u64 {
        let (rows, columns) = (self.h - stripe * 4, self.w - board * 8);
        let rows = if rows < 4 { TOP * ((1 << rows) - 1) } else { INNER };
        if columns < 8 {
            rows & ((1 << (columns * 6 + 6)) - 1)
        } else {
            rows
        }
    }
}

/// 8 bits as the top row of a board.
const SPREAD: [u64; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 * 8 {
        t[i / 8] |= (i as u64 / 8 >> (i % 8) & 1) << (6 * (i % 8) + 7);
        i += 1;
    }
    t
};

/// Bit `k` of byte `j` becomes bit `j` of byte `k`.
#[inline(always)]
fn transpose(x: u64) -> u64 {
    let swap = |x: u64, by: u32, mask: u64| {
        let t = (x ^ x >> by) & mask;
        x ^ t ^ t << by
    };
    let x = swap(x, 7, 0x00AA_00AA_00AA_00AA);
    let x = swap(x, 14, 0x0000_CCCC_0000_CCCC);
    swap(x, 28, 0x0000_0000_F0F0_F0F0)
}

/// One thread's room for a code block.
pub struct Encoder {
    /// The coefficients' sizes, in rows of `SIDE`.
    size: [u16; SIDE * SIDE],
    /// The same with `FINE` bits more, where that matters; those of 16 bits
    /// without loss, as they are.
    fine: [u32; SIDE * SIDE],
    /// Each bit plane as boards.
    planes: [[u64; BOARDS]; PLANES],
    minus: [u64; BOARDS],
    significant: [u64; ROOM],
    negative: [u64; ROOM],
    visited: [u64; BOARDS],
    refined: [u64; BOARDS],
    /// Twice the context, with the symbol.
    symbols: [u8; SYMBOLS],
    out: [u8; BYTES],
    shape: Shape,
    /// The cuts of the last block, the last one its end.
    pub cuts: Vec<Cut>,
}

impl Encoder {
    /// None: no memory.
    pub fn new() -> Option<Box<Encoder>> {
        let mut cuts = Vec::new();
        cuts.try_reserve_exact(3 * PLANES).ok()?;
        let layout = std::alloc::Layout::new::<Encoder>();
        // SAFETY: the size is not 0; every field but `cuts` is made of
        // numbers for which all bits 0 is a value, and `cuts` is written
        // before the box is made.
        unsafe {
            let p = std::alloc::alloc_zeroed(layout) as *mut Encoder;
            if p.is_null() {
                return None;
            }
            (&raw mut (*p).cuts).write(cuts);
            Some(Box::from_raw(p))
        }
    }

    /// Takes the coefficients of a block; rows are `stride` apart. Gives the
    /// number of its bit planes.
    #[inline(always)]
    pub fn take_exact<T: Whole>(&mut self, from: &[T], stride: usize, w: usize, h: usize) -> u32 {
        let negative = |y: usize, x: usize| from[y * stride + x].minus() as u64;
        if T::DEEP {
            let mut most = 0;
            for y in 0..h {
                let (from, to) = (&from[y * stride..][..w], &mut self.fine[y * SIDE..][..w]);
                for (to, &v) in to.iter_mut().zip(from) {
                    *to = v.size();
                    most |= *to;
                }
            }
            return self.board::<true>(w, h, most, negative);
        }
        let mut most = 0;
        for y in 0..h {
            let (from, to) = (&from[y * stride..][..w], &mut self.size[y * SIDE..][..w]);
            for (to, &v) in to.iter_mut().zip(from) {
                *to = v.size() as u16;
                most |= *to;
            }
        }
        self.board::<false>(w, h, most as u32, negative)
    }

    /// The same for the 9/7 wavelet; `scale`: `1 << FINE` by the quantiser's step.
    #[inline(always)]
    pub fn take_smooth(&mut self, from: &[f32], stride: usize, w: usize, h: usize, scale: f32) -> u32 {
        let mut most = 0;
        for y in 0..h {
            let (from, size) = (&from[y * stride..][..w], &mut self.size[y * SIDE..][..w]);
            let fine = &mut self.fine[y * SIDE..][..w];
            for ((size, fine), &v) in size.iter_mut().zip(fine).zip(from) {
                // (Far below 2^31: SIZE_MOST. The cast alone would saturate.)
                *fine = unsafe { (v.abs() * scale + 0.5).to_int_unchecked::<i32>() } as u32;
                *size = (*fine >> FINE) as u16;
                most |= *size;
            }
        }
        self.board::<false>(w, h, most as u32, |y, x| (from[y * stride + x] < 0.0) as u64)
    }

    /// The boards of the block taken; `DEEP`: its sizes are in `fine`, of 24 bits at most.
    #[inline(always)]
    fn board<const DEEP: bool>(&mut self, w: usize, h: usize, most: u32, negative: impl Fn(usize, usize) -> u64) -> u32 {
        self.shape = Shape { w, h, across: w.div_ceil(8), stripes: h.div_ceil(4) };
        let planes = 32 - most.leading_zeros();
        if planes == 0 {
            return 0;
        }
        for stripe in 0..self.shape.stripes {
            for board in 0..self.shape.across {
                let at = stripe * 8 + board;
                let mut minus = 0;
                let mut rows = [[0u64; 3]; 4];
                for y in 0..(h - stripe * 4).min(4) {
                    let columns = (w - board * 8).min(8);
                    let first = (stripe * 4 + y) * SIDE + board * 8;
                    let (mut low, mut high, mut top, mut signs) = (0, 0, 0, 0);
                    if DEEP {
                        for (x, &v) in self.fine[first..first + 8].iter().enumerate() {
                            low |= (v as u64 & 255) << (8 * x);
                            high |= (v as u64 >> 8 & 255) << (8 * x);
                            top |= (v as u64 >> 16 & 255) << (8 * x);
                        }
                    } else {
                        let eight: [u16; 8] = self.size[first..first + 8].try_into().unwrap();
                        for x in 0..8 {
                            low |= (eight[x] as u64 & 255) << (8 * x);
                            high |= (eight[x] as u64 >> 8) << (8 * x);
                        }
                    }
                    for x in 0..columns {
                        signs |= negative(stripe * 4 + y, board * 8 + x) << x;
                    }
                    let within = if columns < 8 { (1 << (8 * columns)) - 1 } else { !0 };
                    rows[y] = [transpose(low & within), transpose(high & within), if DEEP { transpose(top & within) } else { 0 }];
                    minus |= SPREAD[signs as usize] << y;
                }
                self.minus[at] = minus;
                for (p, plane) in self.planes[..(planes as usize).min(if DEEP { 24 } else { 16 })].iter_mut().enumerate() {
                    let mut all = 0;
                    for (y, row) in rows.iter().enumerate() {
                        all |= SPREAD[(row[p / 8] >> (p % 8 * 8)) as usize & 255] << y;
                    }
                    plane[at] = all;
                }
            }
        }
        planes
    }

    /// The lowest planes of the block taken that gain less than `enough` a
    /// byte (in steps squared): which is the first after them, and what they
    /// would have gained.
    ///
    /// Their bytes are what their bits would take if all samples were alike,
    /// less two fifths for what the contexts know.
    #[inline(always)]
    pub fn leave_out(&self, planes: u32, enough: f64) -> (u32, f64) {
        let Shape { w, h, .. } = self.shape;
        let mut rest = 0.0;
        for plane in 0..planes {
            let worth = 1u32 << (plane + FINE);
            let (mut open, mut found, mut gain) = (0u32, 0u32, 0u64);
            for y in 0..h {
                let mut of_row = 0;
                for &x in &self.fine[y * SIDE..][..w] {
                    let (new, old) = (x >> (plane + FINE) == 1, x >> (plane + FINE) > 1);
                    let u = (x & 2 * worth - 1).abs_diff(worth);
                    // (As `Gained` counts, in a quarter of the plane's worth.)
                    of_row += if plane == 0 {
                        if new { x * x } else if old { u * u } else { 0 }
                    } else if new {
                        12 * x - 9 * worth
                    } else if old {
                        (4 * u).saturating_sub(worth)
                    } else {
                        0
                    };
                    open += !old as u32;
                    found += new as u32;
                }
                gain += of_row as u64;
            }
            let gain = UNIT * gain as f64 * if plane == 0 { 1.0 } else { worth as f64 / 4.0 };
            let (all, open, found) = ((w * h) as f64, open as f64, found as f64);
            let part = |n: f64| if n > 0.0 { n * (open / n).log2() } else { 0.0 };
            let bits = part(found) + part(open - found) + found + (all - open);
            if gain >= enough * bits * (0.6 / 8.0) && gain > 0.0 {
                return (plane, rest);
            }
            rest += gain;
        }
        (planes, rest)
    }

    /// Codes the block taken, down to plane `last`; false when it has more
    /// planes than fit (which no picture gives). `MEASURE`: what each pass
    /// gains is worked out, and the cuts are those of every pass; without it
    /// there is one, the end.
    #[inline(always)]
    pub fn encode<const MEASURE: bool>(&mut self, orient: usize, planes: u32, last: u32) -> bool {
        self.cuts.clear();
        self.significant.fill(0);
        self.negative.fill(0);
        self.visited.fill(0);
        self.refined.fill(0);
        let mut states = FRESH;
        let mut mq = Mq::START;
        self.out[0] = 0;
        let zero = &ZERO[orient & 3];
        let mut gain = 0.0;
        let mut passes = 0;
        // The coder after each pass.
        let mut stands = [(Mq::START, 0); 3 * PLANES];
        for plane in (last..planes).rev() {
            for pass in if plane == planes - 1 { 2..3 } else { 0..3 } {
                let (count, gained) = match pass {
                    0 => self.become_significant::<MEASURE>(plane, zero),
                    1 => self.refine::<MEASURE>(plane),
                    _ => self.clean_up::<MEASURE>(plane, zero),
                };
                mq = code(mq, &mut states, &self.symbols[..count], &mut self.out);
                passes += 1;
                gain += gained;
                let last = plane == last && pass == 2;
                if MEASURE || last {
                    stands[self.cuts.len()] = (mq, self.out[mq.at & BYTES - 1]);
                    self.cuts.push(Cut { passes, bytes: 0, gain });
                }
            }
        }
        mq.flush(&mut self.out);
        for (cut, (stand, byte)) in self.cuts.iter_mut().zip(&stands) {
            cut.bytes = stand.enough(*byte, mq.at, &self.out) as u32;
        }
        mq.at < BYTES - 1
    }

    /// The first `n` bytes of the last block.
    pub fn bytes(&self, n: u32) -> &[u8] {
        &self.out[1..1 + n as usize]
    }

    /// Samples of board `at` have become significant, `s` and `n` being all
    /// of them now: told to the boards around it.
    #[inline(always)]
    fn tell(&mut self, at: usize, s: u64, n: u64) {
        let new = s ^ self.significant[at];
        if new == 0 {
            return;
        }
        let (all, minus) = (&mut self.significant, &mut self.negative);
        all[at] = s;
        minus[at] = n;
        let n = n & new;
        all[at - 1] |= (new & FIRST) << 48;
        minus[at - 1] |= (n & FIRST) << 48;
        all[at + 1] |= (new & LAST) >> 48;
        minus[at + 1] |= (n & LAST) >> 48;
        let (top, bottom) = (new & TOP, new & BOTTOM);
        all[at - STRIDE - 1] |= (top & FIRST) << 52;
        all[at - STRIDE] |= top << 4;
        all[at - STRIDE + 1] |= (top & LAST) >> 44;
        minus[at - STRIDE] |= (n & TOP) << 4;
        all[at + STRIDE - 1] |= (bottom & FIRST) << 44;
        all[at + STRIDE] |= bottom >> 4;
        all[at + STRIDE + 1] |= (bottom & LAST) >> 52;
        minus[at + STRIDE] |= (n & BOTTOM) >> 4;
    }

    /// The first pass of a bit plane: samples next to a significant one.
    #[inline(always)]
    fn become_significant<const MEASURE: bool>(&mut self, plane: u32, zero: &[u8; 512]) -> (usize, f64) {
        let shape = self.shape;
        let mut count = 0;
        let mut gained = Gained::new(plane);
        for stripe in 0..shape.stripes {
            for board in 0..shape.across {
                let (at, own) = ((stripe + 1) * STRIDE + board + 1, stripe * 8 + board);
                let (mut s, mut n) = (self.significant[at], self.negative[at]);
                let open = !s & shape.inside(stripe, board);
                let mut todo = near(s) & open;
                if todo == 0 {
                    continue;
                }
                let mut all = todo;
                let (bits, minus) = (self.planes[plane as usize & PLANES - 1][own], self.minus[own]);
                while todo != 0 {
                    let i = todo.trailing_zeros() as usize;
                    todo &= todo - 1;
                    let bit = bits >> i & 1;
                    let around = window(s, i);
                    self.symbols[count & SYMBOLS - 1] = zero[around] << 1 | bit as u8;
                    self.symbols[count + 1 & SYMBOLS - 1] = sign(around, window(n, i), minus >> i & 1);
                    count += 1 + bit as usize;
                    s |= bit << i;
                    n |= (minus >> i & bit) << i;
                    // Its neighbours that come after it.
                    let more = 0b1110_0010 << i & open & bit.wrapping_neg();
                    todo |= more;
                    all |= more;
                    if MEASURE {
                        gained.found(self.fine[place(stripe, board, i)], bit);
                    }
                }
                self.visited[own] = all;
                self.tell(at, s, n);
            }
        }
        (count, gained.found_all())
    }

    /// The second pass: one more bit of what was significant before.
    #[inline(always)]
    fn refine<const MEASURE: bool>(&mut self, plane: u32) -> (usize, f64) {
        let shape = self.shape;
        let mut count = 0;
        let mut gained = Gained::new(plane);
        for stripe in 0..shape.stripes {
            for board in 0..shape.across {
                let (at, own) = ((stripe + 1) * STRIDE + board + 1, stripe * 8 + board);
                let s = self.significant[at];
                let mut todo = s & INNER & !self.visited[own];
                if todo == 0 {
                    continue;
                }
                let again = self.refined[own];
                self.refined[own] = again | todo;
                let near = near(s) & !again;
                let bits = self.planes[plane as usize & PLANES - 1][own];
                while todo != 0 {
                    let i = todo.trailing_zeros() as usize;
                    todo &= todo - 1;
                    let context = MORE as u64 + (again >> i & 1) * 2 + (near >> i & 1);
                    self.symbols[count & SYMBOLS - 1] = (context * 2 + (bits >> i & 1)) as u8;
                    count += 1;
                    if MEASURE {
                        gained.refined(self.fine[place(stripe, board, i)]);
                    }
                }
            }
        }
        (count, gained.refined_all())
    }

    /// The third pass: all that is left. A column with nothing around it is
    /// coded as a run.
    #[inline(always)]
    fn clean_up<const MEASURE: bool>(&mut self, plane: u32, zero: &[u8; 512]) -> (usize, f64) {
        let shape = self.shape;
        let mut count = 0;
        let mut gained = Gained::new(plane);
        for stripe in 0..shape.stripes {
            for board in 0..shape.across {
                let (at, own) = ((stripe + 1) * STRIDE + board + 1, stripe * 8 + board);
                let (mut s, mut n) = (self.significant[at], self.negative[at]);
                let done = s | self.visited[own] | !shape.inside(stripe, board);
                self.visited[own] = 0;
                if done == !0 {
                    continue;
                }
                let (bits, minus) = (self.planes[plane as usize & PLANES - 1][own], self.minus[own]);
                // One bit for each column that is a run; of such a column
                // only that bit is in `todo`.
                let busy = done | near(s);
                let busy = busy | busy >> 1;
                let mut runs = !(busy | busy >> 2) & TOP;
                let mut todo = !done & !(runs * 15) | runs;
                while todo != 0 {
                    let mut i = todo.trailing_zeros() as usize;
                    todo &= todo - 1;
                    let mut bit = bits >> i & 1;
                    if runs >> i & 1 != 0 {
                        let column = bits >> i & 15;
                        self.symbols[count & SYMBOLS - 1] = (RUN * 2) as u8 + (column != 0) as u8;
                        count += 1;
                        if column == 0 {
                            continue;
                        }
                        let rows = column.trailing_zeros() as u8;
                        self.symbols[count & SYMBOLS - 1] = (UNIFORM * 2) as u8 + (rows >> 1);
                        self.symbols[count + 1 & SYMBOLS - 1] = (UNIFORM * 2) as u8 + (rows & 1);
                        count += 2;
                        // The rows after it are coded one by one.
                        todo |= (0xE << rows & 0xF) << i;
                        i += rows as usize;
                        bit = 1;
                    } else {
                        self.symbols[count & SYMBOLS - 1] = zero[window(s, i)] << 1 | bit as u8;
                        count += 1;
                    }
                    self.symbols[count & SYMBOLS - 1] = sign(window(s, i), window(n, i), minus >> i & 1);
                    count += bit as usize;
                    s |= bit << i;
                    n |= (minus >> i & bit) << i;
                    // The next column is no run any more.
                    let next = runs & 0b111_1000 << i & bit.wrapping_neg();
                    runs ^= next;
                    todo |= next * 15;
                    if MEASURE {
                        gained.found(self.fine[place(stripe, board, i)], bit);
                    }
                }
                self.tell(at, s, n);
            }
        }
        (count, gained.found_all())
    }
}

/// The symbol of a sign.
#[inline(always)]
fn sign(significant: usize, negative: usize, minus: u64) -> u8 {
    let sign = SIGNS[significant >> 1 & 0x55 | negative & 0xAA];
    (sign & 31) << 1 | sign >> 7 ^ minus as u8
}

/// Where a board's sample lies among the values.
#[inline(always)]
fn place(stripe: usize, board: usize, i: usize) -> usize {
    const PLACES: [u16; 64] = {
        let mut t = [0; 64];
        let mut i = 7;
        while i < 53 {
            t[i] = ((i % 6 + 3) % 4 * SIDE + i / 6 - 1) as u16;
            i += 1;
        }
        t
    };
    stripe * 4 * SIDE + board * 8 + PLACES[i & 63] as usize & SIDE * SIDE - 1
}

/// Runs symbols through the arithmetic coder.
#[inline(always)]
fn code(mut mq: Mq, states: &mut [u8; 32], symbols: &[u8], out: &mut [u8; BYTES]) -> Mq {
    for &symbol in symbols {
        let state = &mut states[(symbol >> 1) as usize & 31];
        let step = STEPS[*state as usize * 2 + (symbol & 1) as usize];
        let qe = step.qe as u32;
        let rest = mq.a - qe;
        // Which of the two parts of the interval: the smaller one is the
        // unlikely symbol's.
        let lower = (rest < qe) ^ step.unlikely;
        let a = if lower { qe } else { rest };
        mq.c += if lower { 0 } else { qe };
        let shift = a.leading_zeros() - 16;
        *state = if shift != 0 { step.next } else { *state };
        mq.a = a << shift;
        mq.shift(shift, out);
    }
    mq
}

/// What a pass takes away of the squared error, in steps of the quantiser.
/// As in OpenJPEG, a sample is shown in the middle of what its bits leave
/// open, and the last plane is counted as if it left nothing.
///
/// Of a new sample x, where w is the plane's worth, goes x^2 - (x - 1.5 w)^2;
/// of an old one, which lay u beside the middle, u^2 - (u - 0.5 w)^2.
struct Gained {
    /// `FINE` bits below the quantiser's step.
    worth: u32,
    last: bool,
    sum: u64,
    count: u64,
}

impl Gained {
    #[inline(always)]
    fn new(plane: u32) -> Gained {
        Gained { worth: 1 << (plane + FINE), last: plane == 0, sum: 0, count: 0 }
    }

    #[inline(always)]
    fn found(&mut self, x: u32, bit: u64) {
        let x = x as u64;
        self.sum += if self.last { x * x } else { x } & bit.wrapping_neg();
        self.count += bit;
    }

    #[inline(always)]
    fn refined(&mut self, x: u32) {
        let u = (x & 2 * self.worth - 1).abs_diff(self.worth) as u64;
        // (OpenJPEG counts no loss either.)
        self.sum += if self.last { u * u } else { u.saturating_sub(self.worth as u64 / 4) };
    }

    #[inline(always)]
    fn found_all(&self) -> f64 {
        let (sum, count, worth) = (self.sum as f64, self.count as f64, self.worth as f64);
        UNIT * if self.last { sum } else { worth * (3.0 * sum - 2.25 * worth * count) }
    }

    #[inline(always)]
    fn refined_all(&self) -> f64 {
        UNIT * self.sum as f64 * if self.last { 1.0 } else { self.worth as f64 }
    }
}

/// A square of `FINE` bits more.
const UNIT: f64 = 1.0 / (1 << (2 * FINE)) as f64;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clib::openjpeg::Segment;
    use crate::rare::jp2::block::{Block, Decoder};

    /// Coefficients as pictures give them: small ones most, some large.
    fn coefficients(seed: u64, most: u32, thin: u64) -> Vec<i16> {
        let mut dice = seed * 2 + 1;
        (0..SIDE * SIDE)
            .map(|_| {
                dice ^= dice << 13;
                dice ^= dice >> 7;
                dice ^= dice << 17;
                let size = (dice >> 40) as u32 & (1 << most) - 1;
                let size = size >> (dice >> 8 & 15).min(most as u64);
                if dice >> 20 & 7 < thin { 0 } else if dice & 1 != 0 { -(size as i16) } else { size as i16 }
            })
            .collect()
    }

    /// Every block comes back as it was, through the reader's decoder.
    #[test]
    fn blocks_come_back() {
        there_and_back(15, |v| v, |v| v as i16);
        // Of 16 bits' numbers.
        there_and_back(15, |v| v as i32, |v| v as i16);
        there_and_back(15, |v| v as i32 * 31, |v| (v / 31) as i16);
    }

    fn there_and_back<T: Whole>(bits: u32, to: impl Fn(i16) -> T, back: impl Fn(i32) -> i16) {
        let mut encoder = Encoder::new().unwrap();
        let mut decoder = Decoder::new().unwrap();
        for seed in 1..400u64 {
            let (w, h) = if seed % 3 == 0 { (64, 64) } else { (1 + seed as usize * 7 % 64, 1 + seed as usize * 13 % 64) };
            let (orient, most) = (seed as usize % 4, seed as u32 % bits);
            let from = coefficients(seed, most, seed % 8);
            let numbers: Vec<T> = from.iter().map(|&v| to(v)).collect();
            let planes = encoder.take_exact(&numbers, SIDE, w, h);
            assert!(encoder.encode::<false>(orient, planes, 0));
            let end = encoder.cuts.last().copied().unwrap_or(Cut { passes: 0, bytes: 0, gain: 0.0 });
            assert_eq!(end.passes, (planes * 3).saturating_sub(2));
            let mut show = |passes: u32, data: &[u8]| {
                assert!(data.windows(2).all(|b| b[0] != 0xFF || b[1] <= 0x8F) && data.last() != Some(&0xFF));
                let segments = [Segment { passes, len: data.len() as u32 }];
                let segments = if passes == 0 { &[][..] } else { &segments };
                assert!(decoder.decode(&Block { w, h, orient, bitplanes: planes, roi_shift: 0, style: 0, segments, data }));
                decoder.rows().map(<[u32]>::to_vec).collect::<Vec<_>>()
            };
            let whole = encoder.bytes(end.bytes).to_vec();
            for (y, row) in show(end.passes, &whole).iter().enumerate() {
                for (x, &v) in row.iter().enumerate() {
                    let size = ((v & !(1 << 31)) / 2) as i32;
                    let got = back(if v >> 31 != 0 { -size } else { size });
                    assert_eq!(got, from[y * SIDE + x], "block {seed}, {w} x {h}, at {x}, {y}");
                }
            }
            // And after every pass what the whole code shows of it.
            assert!(encoder.encode::<true>(orient, planes, 0));
            for cut in &encoder.cuts {
                assert!(show(cut.passes, encoder.bytes(cut.bytes)) == show(cut.passes, &whole), "block {seed}, cut after {} passes", cut.passes);
            }
        }
    }

    /// Cut off after any pass, a block shows what the passes said: the error
    /// left is what was there, without the gains.
    #[test]
    fn a_cut_leaves_what_was_measured() {
        let mut encoder = Encoder::new().unwrap();
        let mut decoder = Decoder::new().unwrap();
        for seed in 1..60u64 {
            let (w, h) = (64, 1 + seed as usize * 13 % 64);
            let from: Vec<f32> = coefficients(seed, 10, 2).iter().map(|&v| v as f32 * 0.37).collect();
            let planes = encoder.take_smooth(&from, SIDE, w, h, 64.0);
            assert!(encoder.encode::<true>(3, planes, 0));
            let all: f64 = from[..h * SIDE].iter().map(|&v| (v as f64).powi(2)).sum();
            let cuts = encoder.cuts.clone();
            assert!(cuts.windows(2).all(|c| c[0].bytes <= c[1].bytes && c[0].gain <= c[1].gain));
            // (The last plane's gains are counted as if nothing were left.)
            for cut in cuts.iter().filter(|c| c.passes + 3 <= planes * 3 - 2) {
                let segments = [Segment { passes: cut.passes, len: cut.bytes }];
                let data = encoder.bytes(cut.bytes).to_vec();
                assert!(decoder.decode(&Block { w, h, orient: 3, bitplanes: planes, roi_shift: 0, style: 0, segments: &segments, data: &data }));
                let mut left = 0.0;
                for (y, row) in decoder.rows().enumerate() {
                    for (x, &v) in row.iter().enumerate() {
                        let size = (v & !(1 << 31)) as f64 / 2.0;
                        let shown = if v >> 31 != 0 { -size } else { size };
                        left += (shown - from[y * SIDE + x] as f64).powi(2);
                    }
                }
                // (OpenJPEG's measure takes the losses for nothing; and what
                // is measured has been rounded.)
                let said = all - cut.gain;
                assert!(said <= left + 1.0 + all * 1e-4 && left - said < 0.05 * all.max(1.0), "{seed}: after {} of {planes} planes: {left} left, {said} said", cut.passes);
            }
        }
    }
}
