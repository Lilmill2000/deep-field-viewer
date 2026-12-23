//! The code blocks of JPEG 2000 (T.800, annexes C and D): up to 4096
//! coefficients each, coded bit plane by bit plane with an adaptive
//! arithmetic coder. This is where the time goes: nine tenths of a lossless
//! picture's, and OpenJPEG's own decoder takes half as long again
//! (PHASE6_DESIGN, W4), because it looks at every column of every pass. Here
//! one word holds 32 samples and all their neighbours, a bit each, so that
//! those that have something coded are found by counting zeros.

use crate::clib::openjpeg::Segment;

/// Coding styles (table A.19).
pub const BYPASS: u32 = 1;
pub const RESET: u32 = 2;
pub const CAUSAL: u32 = 8;
pub const SEGMARK: u32 = 32;
/// Part 15's blocks, which are not coded so at all.
pub const HIGH_THROUGHPUT: u32 = 64;

#[derive(Clone, Copy)]
pub struct Block<'a> {
    pub w: usize,
    pub h: usize,
    /// 0 LL, 1 HL, 2 LH, 3 HH.
    pub orient: usize,
    pub bitplanes: u32,
    pub roi_shift: u32,
    pub style: u32,
    pub segments: &'a [Segment],
    /// The segments' bytes, one after the other.
    pub data: &'a [u8],
}

// -- The arithmetic decoder (annex C) --------------------------------------------------

/// Table C.2: Qe, the next state after the likely and the unlikely symbol,
/// and whether the likely symbol then changes.
#[rustfmt::skip]
pub const STATES: [(u16, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true), (0x3401, 2, 6, false), (0x1801, 3, 9, false), (0x0AC1, 4, 12, false), (0x0521, 5, 29, false),
    (0x0221, 38, 33, false), (0x5601, 7, 6, true), (0x5401, 8, 14, false), (0x4801, 9, 14, false), (0x3801, 10, 14, false),
    (0x3001, 11, 17, false), (0x2401, 12, 18, false), (0x1C01, 13, 20, false), (0x1601, 29, 21, false), (0x5601, 15, 14, true),
    (0x5401, 16, 14, false), (0x5101, 17, 15, false), (0x4801, 18, 16, false), (0x3801, 19, 17, false), (0x3401, 20, 18, false),
    (0x3001, 21, 19, false), (0x2801, 22, 19, false), (0x2401, 23, 20, false), (0x2201, 24, 21, false), (0x1C01, 25, 22, false),
    (0x1801, 26, 23, false), (0x1601, 27, 24, false), (0x1401, 28, 25, false), (0x1201, 29, 26, false), (0x1101, 30, 27, false),
    (0x0AC1, 31, 28, false), (0x09C1, 32, 29, false), (0x08A1, 33, 30, false), (0x0521, 34, 31, false), (0x0441, 35, 32, false),
    (0x02A1, 36, 33, false), (0x0221, 37, 34, false), (0x0141, 38, 35, false), (0x0111, 39, 36, false), (0x0085, 40, 37, false),
    (0x0049, 41, 38, false), (0x0025, 42, 39, false), (0x0015, 43, 40, false), (0x0009, 44, 41, false), (0x0005, 45, 42, false),
    (0x0001, 45, 43, false), (0x5601, 46, 46, false),
];

/// Where the 16 bits the decoder compares with begin in its registers.
const POINT: u32 = 48;

/// A state with its likely symbol, twice the state plus the symbol: Qe, and
/// what follows the likely and the unlikely symbol.
#[derive(Clone, Copy)]
struct Step {
    qe: u64,
    next: [u8; 2],
}

/// (Room for any byte's number, so that no lookup needs a check.)
const STEPS: [Step; 256] = {
    let mut t = [Step { qe: 0x5601 << POINT, next: [0, 0] }; 256];
    let mut i = 0;
    while i < 94 {
        let ((qe, likely, unlikely, switch), symbol) = (STATES[i / 2], (i % 2) as u8);
        t[i] = Step { qe: (qe as u64) << POINT, next: [likely * 2 + symbol, unlikely * 2 + (symbol ^ switch as u8)] };
        i += 1;
    }
    t
};

/// The contexts: 9 for a sample's becoming significant, 5 for its sign, 3
/// for its further bits, one for runs and one for no context.
const SIGN: usize = 9;
pub const MORE: usize = 14;
pub const RUN: usize = 17;
pub const UNIFORM: usize = 18;

struct Contexts {
    qe: [u64; 32],
    state: [u8; 32],
}

impl Contexts {
    fn new() -> Contexts {
        let mut state = [0; 32];
        (state[0], state[RUN], state[UNIFORM]) = (4 * 2, 3 * 2, 46 * 2);
        Contexts { qe: state.map(|s: u8| STEPS[s as usize].qe), state }
    }
}

/// The registers. The standard keeps an interval A and a code C, and
/// compares both at every symbol; here `least` is the smaller of C and
/// A - 0x8000, and as long as Qe fits in it the symbol is the likely one and
/// nothing else changes (Taubman's trick). `a` and `c` are what A and C have
/// above it.
///
/// (A pass works on a copy that no function is given the address of, so that
/// all of it stays in registers.)
#[derive(Clone, Copy)]
struct Mq<'a> {
    least: u64,
    a: u64,
    c: u64,
    /// The bits of C below `POINT` that have been read in.
    bits: i32,
    data: &'a [u8],
    at: usize,
}

impl<'a> Mq<'a> {
    #[inline(always)]
    fn new(data: &'a [u8]) -> Mq<'a> {
        // (The first byte's lowest bit lies 7 above the point.)
        let mut mq = Mq { least: 0, a: 0x8000 << POINT, c: 0, bits: -15, data, at: 0 };
        mq.fill();
        mq.settle();
        mq
    }

    #[inline(always)]
    fn settle(&mut self) {
        self.least = self.c.min(self.a - (0x8000 << POINT));
        self.a -= self.least;
        self.c -= self.least;
    }

    /// Reads bytes in until the registers are full. A byte after 0xFF brings
    /// 7 bits; where a marker or the end of the data comes, ones follow.
    #[inline(always)]
    fn fill(&mut self) {
        // Four bytes at once, unless a 0xFF is among them or before them.
        if let (true, Some(five)) = (self.at > 0, self.data.get(self.at.wrapping_sub(1)..self.at + 4)) {
            let before = u32::from_le_bytes([five[0], five[1], five[2], five[3]]);
            if before & (!before).wrapping_sub(0x0101_0101) & 0x8080_8080 == 0 {
                let four = u32::from_be_bytes([five[1], five[2], five[3], five[4]]);
                self.c = self.c.wrapping_add((four as u64) << (POINT as i32 - 32 - self.bits));
                self.bits += 32;
                self.at += 4;
                return;
            }
        }
        (self.c, self.bits, self.at) = Self::fill_slowly(self.data, self.c, self.bits, self.at);
    }

    #[inline(never)]
    #[cold]
    fn fill_slowly(data: &[u8], mut c: u64, mut bits: i32, mut at: usize) -> (u64, i32, usize) {
        while bits <= 40 {
            let after_ff = at > 0 && data.get(at - 1).is_none_or(|&b| b == 0xFF);
            let mut byte = 0xFF;
            let mut shift = 8;
            if let Some(&b) = data.get(at) {
                if !after_ff || b <= 0x8F {
                    byte = b;
                    shift = 8 - after_ff as i32;
                    at += 1;
                }
            }
            bits += shift;
            c = c.wrapping_add((byte as u64) << (POINT as i32 - bits));
        }
        (c, bits, at)
    }

    /// The next symbol (figure C.15), 0 or 1.
    #[inline(always)]
    fn decode(&mut self, contexts: &mut Contexts, context: usize) -> u32 {
        let context = context & 31;
        let (qe, state) = (contexts.qe[context], contexts.state[context]);
        if let Some(rest) = self.least.checked_sub(qe) {
            self.least = rest;
            return state as u32 & 1;
        }
        // (Only damaged data makes C wrap round.)
        let (a, c) = (self.a + self.least - qe, self.c.wrapping_add(self.least));
        let low = c < qe;
        let unlikely = low ^ (a < qe);
        let (a, c) = if low { (qe, c) } else { (a, c - qe) };
        let state_after = STEPS[state as usize].next[unlikely as usize];
        contexts.state[context] = state_after;
        contexts.qe[context] = STEPS[state_after as usize].qe;
        let shift = a.leading_zeros();
        self.a = a << shift;
        self.c = c << shift;
        self.bits -= shift as i32;
        if self.bits < 0 {
            self.fill();
        }
        self.settle();
        (state as u32 & 1) ^ unlikely as u32
    }
}

/// Bits that are not coded (D.6).
#[derive(Clone, Copy)]
struct Raw<'a> {
    data: &'a [u8],
    at: usize,
    byte: u32,
    left: u32,
}

impl Raw<'_> {
    #[inline(always)]
    fn bit(&mut self) -> u32 {
        if self.left == 0 {
            // As OpenJPEG: past the end, or at a marker, ones.
            let after_ff = self.byte == 0xFF;
            let next = self.data.get(self.at).map_or(0xFF, |&b| b as u32);
            if after_ff && next > 0x8F {
                self.left = 8;
            } else {
                (self.byte, self.left) = (next, 8 - after_ff as u32);
                self.at += 1;
            }
        }
        self.left -= 1;
        self.byte >> self.left & 1
    }
}

/// Where a pass's symbols come from.
trait Symbols: Copy {
    /// Whether the signs are coded with their context.
    const CODED: bool;
    fn next(&mut self, contexts: &mut Contexts, context: usize) -> u32;
}

impl Symbols for Mq<'_> {
    const CODED: bool = true;
    #[inline(always)]
    fn next(&mut self, contexts: &mut Contexts, context: usize) -> u32 {
        self.decode(contexts, context)
    }
}

impl Symbols for Raw<'_> {
    const CODED: bool = false;
    #[inline(always)]
    fn next(&mut self, _: &mut Contexts, _: usize) -> u32 {
        self.bit()
    }
}

// -- Boards ------------------------------------------------------------------------------
//
// A block is gone through in stripes of 4 rows. One word is a board of 8
// columns of a stripe and what lies around them: 10 columns of 6 bits each,
// so that a sample's neighbours are 1, 5, 6 and 7 bits away from its own bit,
// and a pass runs over a board without touching memory.

/// The board's own samples: columns 1 to 8, rows 1 to 4.
pub const INNER: u64 = every_column(0b01_1110);
pub const TOP: u64 = every_column(0b00_0010);
pub const BOTTOM: u64 = every_column(0b01_0000);
pub const FIRST: u64 = 0b01_1110 << 6;
pub const LAST: u64 = FIRST << 42;

const fn every_column(rows: u64) -> u64 {
    let mut board = 0;
    let mut c = 1;
    while c <= 8 {
        board |= rows << (6 * c);
        c += 1;
    }
    board
}

/// The own samples that lie next to one that is set.
#[inline(always)]
pub fn near(s: u64) -> u64 {
    let three = s | s << 1 | s >> 1;
    (s << 1 | s >> 1 | three << 6 | three >> 6) & INNER
}

/// What is set around a sample, as 9 bits: the column before it, its own,
/// the one after it.
#[inline(always)]
pub fn window(board: u64, i: usize) -> usize {
    let b = board >> (i - 7 & 63);
    (b & 7 | b >> 3 & 0x38 | b >> 6 & 0x1C0) as usize
}

/// The context of a sample that may become significant (table D.1), by the
/// band and its `window`.
pub const ZERO: [[u8; 512]; 4] = {
    let mut t = [[0; 512]; 4];
    let mut i = 0;
    while i < 4 * 512 {
        let n = i % 512;
        const fn on(n: usize, bits: usize) -> u32 {
            (n & bits).count_ones()
        }
        let (mut h, mut v, d) = (on(n, 0b010_000_010), on(n, 0b000_101_000), on(n, 0b101_000_101));
        if i / 512 == 1 {
            (h, v) = (v, h);
        }
        t[i / 512][n] = if i / 512 == 3 {
            match (d, h + v) {
                (3.., _) => 8,
                (2, 1..) => 7,
                (2, _) => 6,
                (1, 2..) => 5,
                (1, 1) => 4,
                (1, _) => 3,
                (_, 2..) => 2,
                (_, hv) => hv as u8,
            }
        } else {
            match (h, v, d) {
                (2, _, _) => 8,
                (1, 1.., _) => 7,
                (1, _, 1..) => 6,
                (1, _, _) => 5,
                (_, 2, _) => 4,
                (_, 1, _) => 3,
                (_, _, 2..) => 2,
                (_, _, d) => d as u8,
            }
        };
        i += 1;
    }
    t
};

/// The context of a sign (table D.3) and, in bit 7, whether the symbol says
/// the opposite. By the windows of the significant and of the negative ones:
/// before, above, below and after, each its bit of the first, then of the
/// second.
pub const SIGNS: [u8; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        const fn one(i: usize, at: usize) -> i32 {
            match i >> at & 3 {
                1 => 1,
                3 => -1,
                _ => 0,
            }
        }
        const fn two(a: i32, b: i32) -> i32 {
            (a + b).signum()
        }
        let (h, v) = (two(one(i, 0), one(i, 6)), two(one(i, 2), one(i, 4)));
        let (h, v, flip) = if h < 0 || h == 0 && v < 0 { (-h, -v, 0x80) } else { (h, v, 0) };
        t[i] = flip | SIGN as u8 + if h == 1 { (3 + v) as u8 } else { v as u8 };
        i += 1;
    }
    t
};

// -- The passes (annex D) ----------------------------------------------------------------

/// The most boards, with a border of one around them, for any size of 4096
/// samples and sides up to 1024: 256 stripes of one.
const BOARDS: usize = (256 + 2) * (1 + 2);

/// One thread's room for a code block.
pub struct Decoder {
    /// Twice the magnitude, with half a step more; the sign in the top bit.
    values: Box<[u32; 4096]>,
    significant: Box<[u64; BOARDS]>,
    negative: Box<[u64; BOARDS]>,
    visited: Box<[u64; BOARDS]>,
    refined: Box<[u64; BOARDS]>,
    contexts: Contexts,
    shape: Shape,
}

#[derive(Clone, Copy, Default)]
struct Shape {
    w: usize,
    h: usize,
    /// The boards of a stripe, and with the border.
    boards: usize,
    stride: usize,
    stripes: usize,
    causal: bool,
}

impl Shape {
    /// The samples of a board that are in the block.
    #[inline(always)]
    fn inside(&self, stripe: usize, board: usize) -> u64 {
        let (rows, columns) = (self.h - stripe * 4, self.w - board * 8);
        let rows = if rows < 4 { every_column(((1 << rows) - 1) << 1) } else { INNER };
        if columns < 8 {
            rows & ((1 << (columns * 6 + 6)) - 1)
        } else {
            rows
        }
    }

    /// Where a board's samples lie among the values, by their bit.
    #[inline(always)]
    fn places(&self) -> [u32; 64] {
        std::array::from_fn(|i| (i % 6).wrapping_sub(1).wrapping_mul(self.w).wrapping_add(i / 6).wrapping_sub(1) as u32)
    }
}

/// `N` times 0; None: no memory.
fn room<T: Clone + Default, const N: usize>() -> Option<Box<[T; N]>> {
    let mut all = Vec::new();
    all.try_reserve_exact(N).ok()?;
    all.resize(N, T::default());
    all.into_boxed_slice().try_into().ok()
}

impl Decoder {
    /// None: no memory.
    pub fn new() -> Option<Decoder> {
        Some(Decoder {
            values: room()?,
            significant: room()?,
            negative: room()?,
            visited: room()?,
            refined: room()?,
            contexts: Contexts::new(),
            shape: Shape::default(),
        })
    }

    /// Decodes a block; false when it says something that can't be.
    pub fn decode(&mut self, block: &Block) -> bool {
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("bmi1") && is_x86_feature_detected!("bmi2") && is_x86_feature_detected!("lzcnt") {
            // SAFETY: the CPU has them, as just asked.
            return unsafe { self.decode_newer(block) };
        }
        self.decode_any(block)
    }

    /// The same with the bit instructions of CPUs since 2013.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
    unsafe fn decode_newer(&mut self, block: &Block) -> bool {
        self.decode_any(block)
    }

    #[inline(always)]
    fn decode_any(&mut self, block: &Block) -> bool {
        let (w, h) = (block.w, block.h);
        if w == 0 || h == 0 || w > 1024 || h > 1024 || w * h > 4096 || block.orient > 3 {
            return false;
        }
        let causal = block.style & CAUSAL != 0;
        let boards = w.div_ceil(8);
        self.shape = Shape { w, h, boards, stride: boards + 2, stripes: h.div_ceil(4), causal };
        self.values[..w * h].fill(0);
        let boards = self.shape.stride * (self.shape.stripes + 2);
        self.significant[..boards].fill(0);
        self.negative[..boards].fill(0);
        self.visited[..boards].fill(0);
        self.refined[..boards].fill(0);
        self.contexts = Contexts::new();
        // (Fewer planes than none is how OpenJPEG writes some that are blank.)
        let planes = block.bitplanes.wrapping_add(block.roi_shift) as i32;
        if planes >= 31 {
            return false;
        }
        let mut plane = planes.max(0) as u32;
        let mut pass = 2;
        let mut data = block.data;
        for segment in block.segments {
            let Some((now, rest)) = data.split_at_checked(segment.len as usize) else { return false };
            data = rest;
            let raw = block.style & BYPASS != 0 && pass < 2 && plane as i64 <= block.bitplanes as i64 - 4;
            let mut mq = Mq::new(if raw { &[] } else { now });
            let mut bits = Raw { data: now, at: 0, byte: 0, left: 0 };
            for _ in 0..segment.passes {
                if plane == 0 {
                    break;
                }
                match (pass, raw) {
                    (0, false) => self.become_significant(&mut mq, plane, &ZERO[block.orient]),
                    (0, true) => self.become_significant(&mut bits, plane, &ZERO[block.orient]),
                    (1, false) => self.refine(&mut mq, plane),
                    (1, true) => self.refine(&mut bits, plane),
                    _ => {
                        self.clean_up(&mut mq, plane, &ZERO[block.orient]);
                        if block.style & SEGMARK != 0 {
                            for _ in 0..4 {
                                mq.decode(&mut self.contexts, UNIFORM);
                            }
                        }
                    }
                }
                if block.style & RESET != 0 && !raw {
                    self.contexts = Contexts::new();
                }
                pass += 1;
                if pass == 3 {
                    pass = 0;
                    plane -= 1;
                }
            }
        }
        if block.roi_shift > 0 {
            self.unshift(block.roi_shift);
        }
        true
    }

    /// The rows of the last block: twice the magnitudes, the sign in the top bit.
    pub fn rows(&self) -> impl Iterator<Item = &[u32]> {
        self.values[..self.shape.w * self.shape.h].chunks_exact(self.shape.w.max(1))
    }

    /// A region of interest (annex H): what stands above the shift belongs to
    /// it, and goes down by it.
    fn unshift(&mut self, shift: u32) {
        for v in self.values.iter_mut() {
            let (sign, size) = (*v & 1 << 31, *v & !(1 << 31));
            if size >= 1 << shift.min(30) {
                *v = sign | size >> shift;
            }
        }
    }

    /// Samples of board `at` have become significant, `s` and `n` being all
    /// of them now: told to the boards around it.
    #[inline(always)]
    fn tell(&mut self, at: usize, s: u64, n: u64) {
        let new = s ^ self.significant[at];
        if new == 0 {
            return;
        }
        let stride = self.shape.stride;
        let (all, minus) = (&mut self.significant, &mut self.negative);
        all[at] = s;
        minus[at] = n;
        let n = n & new;
        all[at - 1] |= (new & FIRST) << 48;
        minus[at - 1] |= (n & FIRST) << 48;
        all[at + 1] |= (new & LAST) >> 48;
        minus[at + 1] |= (n & LAST) >> 48;
        let (top, bottom) = (new & TOP, new & BOTTOM);
        if !self.shape.causal {
            all[at - stride - 1] |= (top & FIRST) << 52;
            all[at - stride] |= top << 4;
            all[at - stride + 1] |= (top & LAST) >> 44;
            minus[at - stride] |= (n & TOP) << 4;
        }
        all[at + stride - 1] |= (bottom & FIRST) << 44;
        all[at + stride] |= bottom >> 4;
        all[at + stride + 1] |= (bottom & LAST) >> 52;
        minus[at + stride] |= (n & BOTTOM) >> 4;
    }

    /// The first pass of a bit plane: samples next to a significant one.
    #[inline(always)]
    fn become_significant<T: Symbols>(&mut self, symbols: &mut T, plane: u32, zero: &[u8; 512]) {
        let mut from = *symbols;
        let shape = self.shape;
        let places = shape.places();
        let value = 3 << (plane - 1);
        for stripe in 0..shape.stripes {
            for board in 0..shape.boards {
                let at = (stripe + 1) * shape.stride + board + 1;
                let (mut s, mut n) = (self.significant[at], self.negative[at]);
                let open = !s & shape.inside(stripe, board);
                let mut todo = near(s) & open;
                let mut all = todo;
                let first = stripe * 4 * shape.w + board * 8;
                while todo != 0 {
                    let i = todo.trailing_zeros() as usize;
                    todo &= todo - 1;
                    let around = window(s, i);
                    if from.next(&mut self.contexts, zero[around] as usize) != 0 {
                        let negative = Self::sign(&mut from, &mut self.contexts, around, window(n, i));
                        s |= 1 << i;
                        n |= (negative as u64) << i;
                        self.values[(first + places[i & 63] as usize) & 4095] = value | negative << 31;
                        // Its neighbours that come after it.
                        let more = 0b1110_0010 << i & open;
                        todo |= more;
                        all |= more;
                    }
                }
                self.visited[at] = all;
                self.tell(at, s, n);
            }
        }
        *symbols = from;
    }

    /// The sign of a sample, by the windows of the significant and the
    /// negative ones around it: 1 for a negative one.
    #[inline(always)]
    fn sign<T: Symbols>(from: &mut T, contexts: &mut Contexts, significant: usize, negative: usize) -> u32 {
        if !T::CODED {
            return from.next(contexts, 0);
        }
        let sign = SIGNS[significant >> 1 & 0x55 | negative & 0xAA];
        from.next(contexts, (sign & 31) as usize) ^ (sign >> 7) as u32
    }

    /// The second pass: one more bit of what was significant before.
    #[inline(always)]
    fn refine<T: Symbols>(&mut self, symbols: &mut T, plane: u32) {
        let mut from = *symbols;
        let shape = self.shape;
        let places = shape.places();
        let half = 1 << (plane - 1);
        for stripe in 0..shape.stripes {
            for board in 0..shape.boards {
                let at = (stripe + 1) * shape.stride + board + 1;
                let s = self.significant[at];
                let mut todo = s & INNER & !self.visited[at];
                if todo == 0 {
                    continue;
                }
                let again = self.refined[at];
                self.refined[at] = again | todo;
                let near = near(s) & !again;
                let first = stripe * 4 * shape.w + board * 8;
                while todo != 0 {
                    let i = todo.trailing_zeros() as usize;
                    todo &= todo - 1;
                    let context = MORE + (again >> i & 1) as usize * 2 + (near >> i & 1) as usize;
                    let bit = from.next(&mut self.contexts, context);
                    let value = &mut self.values[(first + places[i & 63] as usize) & 4095];
                    *value = value.wrapping_add(bit << plane).wrapping_sub(half);
                }
            }
        }
        *symbols = from;
    }

    /// The third pass: all that is left. A column with nothing around it is
    /// coded as a run.
    #[inline(always)]
    fn clean_up(&mut self, symbols: &mut Mq, plane: u32, zero: &[u8; 512]) {
        let mut mq = *symbols;
        let shape = self.shape;
        let places = shape.places();
        let value = 3 << (plane - 1);
        for stripe in 0..shape.stripes {
            for board in 0..shape.boards {
                let at = (stripe + 1) * shape.stride + board + 1;
                let (mut s, mut n) = (self.significant[at], self.negative[at]);
                let done = s | self.visited[at] | !shape.inside(stripe, board);
                self.visited[at] = 0;
                if done == !0 {
                    continue;
                }
                // One bit for each column that is a run; of such a column
                // only that bit is in `todo`.
                let busy = done | near(s);
                let busy = busy | busy >> 1;
                let mut runs = !(busy | busy >> 2) & TOP;
                let mut todo = !done & !(runs * 15) | runs;
                let first = stripe * 4 * shape.w + board * 8;
                while todo != 0 {
                    let mut i = todo.trailing_zeros() as usize;
                    todo &= todo - 1;
                    if runs >> i & 1 != 0 {
                        if mq.decode(&mut self.contexts, RUN) == 0 {
                            continue;
                        }
                        let rows = mq.decode(&mut self.contexts, UNIFORM) << 1;
                        let rows = rows | mq.decode(&mut self.contexts, UNIFORM);
                        // The rows after it are coded one by one.
                        todo |= (0xE << rows & 0xF) << i;
                        i += rows as usize;
                    } else if mq.decode(&mut self.contexts, zero[window(s, i)] as usize) == 0 {
                        continue;
                    }
                    let negative = Self::sign(&mut mq, &mut self.contexts, window(s, i), window(n, i));
                    s |= 1 << i;
                    n |= (negative as u64) << i;
                    self.values[(first + places[i & 63] as usize) & 4095] = value | negative << 31;
                    // The next column is no run any more.
                    let next = runs & 0b111_1000 << i;
                    runs ^= next;
                    todo |= next * 15;
                }
                self.tell(at, s, n);
            }
        }
        *symbols = mq;
    }
}
