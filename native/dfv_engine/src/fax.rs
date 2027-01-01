//! CCITT fax pages, as TIFF holds them (ITU-T T.4 and T.6; PHASE6_DESIGN 5.3,
//! item F3): Group 3 with one and two dimensions, Group 4, and TIFF's own rows
//! without marks. F6 calls it from the TIFF reader.
//!
//! [`decode`] does a strip or tile at once. [`Rows`] does it from the top, a
//! stretch of rows at a time: scans are usually one strip as long as the page,
//! and the caller can stop between two stretches. The rows come packed, as the
//! TIFF's own 1-bit samples: a black run's bits are 1 whatever
//! PhotometricInterpretation says, and what a 1 looks like is the caller's
//! business (0: black, as nearly every scan has it; 1: white).
//!
//! A row is a list of the places where its colour changes. The row below reads
//! that list (never the pixels) and [`paint`] draws from it, 64 pixels at a time.
//!
//! Data that isn't as it should be, against libtiff 4.7.2 (through Pillow and
//! libvips, 2026-12-22):
//!
//! - Marks (EOL) may have any number of zeros before them. A strip may have
//!   none, or lack the first (libtiff then loses the first row). Once there was
//!   one, every row begins at one, as in libtiff: what stands before it is what
//!   damage left of the row above, far more often than a row without a mark,
//!   and taken for one it would move the page down. Where no row has one any
//!   more, only the end of the data, the rest is read as rows without.
//! - Group 3 goes on at the next mark after a damaged row, which keeps what
//!   came of it, white after that: libtiff's picture. Six marks in a row end
//!   the data.
//! - Without marks (Group 4, compression 2) a code that can't be ends the
//!   picture. libtiff reads on, and gets more rows wrong than are lost so.
//! - Where the data ends inside a code and zeros happen to complete it, the row
//!   is drawn so, as in libtiff, but isn't counted.
//! - A row longer than the width is cut to it, as in libtiff.

use std::sync::OnceLock;

use crate::error::Error;
use crate::messages;

/// Which of the fax codings a strip is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coding {
    /// Rows of run lengths, each starting on a whole byte, with no marks
    /// between them (TIFF compression 2; 32771 too, whose rows start on an even
    /// byte: whole bytes of zeros before a row are passed over).
    Rle,
    /// Group 3 (TIFF compression 3); `two_d`: rows may refer to the row above
    /// (bit 0 of T4Options).
    G3 { two_d: bool },
    /// Group 4 (TIFF compression 4).
    G4,
}

/// What the tags say of a strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fax {
    pub coding: Coding,
    pub width: u32,
    pub rows: u32,
    /// The first pixel is in a byte's lowest bit (FillOrder 2). The coded data
    /// is given as the file has it; the decoded rows never are that way round.
    pub lsb_first: bool,
    /// Bit 1 of T4Options or T6Options: the strip may switch to pixels that
    /// aren't coded. Where it does, that is refused in words; without the bit
    /// the code that switches is damage.
    pub uncompressed: bool,
}

impl Fax {
    /// By the compression, and T4Options (compression 3) or T6Options (4), 0
    /// when the file has none; None when it isn't fax. (T4Options' bit 2, marks
    /// that end on a whole byte, makes no difference to reading.)
    pub fn from_tiff(compression: u64, options: u64, width: u32, rows: u32, lsb_first: bool) -> Option<Fax> {
        let coding = match compression {
            2 | 32771 => Coding::Rle,
            3 => Coding::G3 { two_d: options & 1 != 0 },
            4 => Coding::G4,
            _ => return None,
        };
        let uncompressed = matches!(compression, 3 | 4) && options & 2 != 0;
        Some(Fax { coding, width, rows, lsb_first, uncompressed })
    }

    /// The bytes of a decoded row.
    pub fn stride(&self) -> usize {
        self.width.div_ceil(8) as usize
    }
}

/// Decode a strip into `out`: 1 bit a pixel, the first pixel in a byte's
/// highest bit, 1 for black; `rows` rows of [`Fax::stride`] bytes. What `out`
/// held before makes no difference. Gives the rows decoded: fewer than asked
/// for when the data ends or breaks, and the caller says what that means for
/// the picture. The row in which that happened holds what came of it; what is
/// left of `out` is white (0).
pub fn decode(data: &[u8], fax: Fax, out: &mut [u8]) -> Result<u32, Error> {
    Rows::new(data, fax)?.read(out)
}

/// A strip decoded from its top, some rows at a time. Beside the caller's rows
/// it takes memory for the changes of two (4 bytes each, room for 4,096 at
/// first).
pub struct Rows<'a> {
    fax: Fax,
    bits: Bits<'a>,
    runs: &'static Runs,
    /// Where the colour changes in the row above, and in the one being read:
    /// from place 1 on, each further right than the last, white first. Before
    /// them a 0, after them three times the width.
    above: Vec<u32>,
    row: Vec<u32>,
    done: u32,
    damaged: u32,
    /// Every row begins at a mark.
    marked: bool,
    ended: bool,
}

/// What reading a row came to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Came {
    Whole,
    Broken,
    /// More changes than there is room for.
    Full,
}

impl<'a> Rows<'a> {
    pub fn new(data: &'a [u8], fax: Fax) -> Result<Rows<'a>, Error> {
        static RUNS: OnceLock<Box<Runs>> = OnceLock::new();
        let room = most(fax.width.min(4096));
        let (mut above, mut row) = (Vec::new(), Vec::new());
        grow(&mut above, room)?;
        grow(&mut row, room)?;
        above[1..4].fill(fax.width);
        let bits = Bits { data, at: 0, acc: 0, have: 0, lsb_first: fax.lsb_first };
        let runs = RUNS.get_or_init(|| Box::new(Runs::new()));
        Ok(Rows { fax, bits, runs, above, row, done: 0, damaged: 0, marked: false, ended: fax.width == 0 })
    }

    /// Decode the next rows: as many as fit in `out` whole, up to the strip's
    /// last. Gives how many came. When that is fewer, no more will come; `out`
    /// after them is as [`decode`] leaves it.
    pub fn read(&mut self, out: &mut [u8]) -> Result<u32, Error> {
        let before = self.done;
        for line in out.chunks_exact_mut(self.fax.stride().max(1)) {
            if self.done == self.fax.rows {
                self.ended = true;
            }
            if self.ended || !self.next_row()? {
                line.fill(0);
                continue;
            }
            paint(&self.above[1..], self.fax.width, line);
            // (The row that the data ended in is drawn, but isn't one.)
            self.done += !self.ended as u32;
        }
        Ok(self.done - before)
    }

    /// The rows of those given so far that broke off, in data with marks.
    pub fn damaged(&self) -> u32 {
        self.damaged
    }

    /// Reads a row's changes, which are then in `above`. False when there is
    /// nothing more; `ended` with true when the data ended in this row.
    fn next_row(&mut self) -> Result<bool, Error> {
        loop {
            let Some((marked, flat)) = self.begin() else {
                self.ended = true;
                return Ok(false);
            };
            let start = self.bits;
            let (came, mut n) = loop {
                let got = if flat { self.flat_row() } else { self.coded_row() };
                if got.0 != Came::Full {
                    break got;
                }
                let room = (self.row.len() * 2).min(most(self.fax.width));
                grow(&mut self.row, room)?;
                self.bits = start;
            };
            let mut whole = came != Came::Broken;
            if !whole {
                if self.fax.uncompressed && self.bits.uncompressed(flat) {
                    return Err(Error::value("the fax data switches to its uncompressed mode, which isn't read"));
                }
                n -= (n + 1) & 1; // (A black run whose end isn't known.)
            }
            self.row[n..n + 3].fill(self.fax.width);
            whole &= self.bits.have >= 0; // (Or zeros past the end made up the rest of a code.)
            match self.fax.coding {
                Coding::Rle => self.bits.skip(self.bits.have & 7),
                Coding::G3 { .. } if !whole && self.bits.find_mark() => {
                    if !marked {
                        continue; // (What stood before the first mark.)
                    }
                    self.damaged += 1;
                    whole = true;
                }
                _ => {}
            }
            self.ended = !whole;
            std::mem::swap(&mut self.above, &mut self.row);
            return Ok(true);
        }
    }

    /// Past what stands before a row: whether that was a mark, and whether the
    /// row is coded by itself. None at the end of the data.
    fn begin(&mut self) -> Option<(bool, bool)> {
        if self.fax.coding == Coding::Rle {
            // (No row begins with eight zeros. libtiff's writer loses count of
            // the even bytes in a long strip, and its reader can't follow it.)
            loop {
                self.bits.refill();
                if self.bits.acc >> 56 != 0 {
                    return Some((false, true));
                }
                if self.bits.have <= 8 {
                    return None;
                }
                self.bits.skip(8);
            }
        }
        let here = self.bits;
        let (mut marks, mut flat) = self.marks()?;
        if marks == 0 && self.marked {
            // (On to the next mark that a row follows.)
            match self.bits.find_mark().then(|| self.marks()).flatten() {
                Some(next) => (marks, flat) = next,
                None => self.bits = here,
            }
        }
        self.marked = marks > 0;
        if marks == 0 && self.fax.coding == (Coding::G3 { two_d: true }) {
            flat = self.bits.bit();
        }
        Some((marks > 0, flat))
    }

    /// Past the marks here: how many, and whether the last says that the row
    /// is coded by itself. None when they, or the data, end the picture.
    fn marks(&mut self) -> Option<(u32, bool)> {
        // (Group 4 has marks only at its end.)
        let last = if self.fax.coding == Coding::G4 { 1 } else { 6 };
        let (mut marks, mut flat) = (0, self.fax.coding != Coding::G4);
        loop {
            self.bits.refill();
            let zeros = self.bits.acc.leading_zeros() as i32;
            if zeros < MARK && zeros < self.bits.have {
                return Some((marks, flat));
            }
            if !self.bits.skip_mark() {
                return None;
            }
            marks += 1;
            if marks == last {
                return None;
            }
            if self.fax.coding == (Coding::G3 { two_d: true }) {
                flat = self.bits.bit();
            }
        }
    }

    /// A row of runs, white and black in turns. Gives how it ended and the
    /// place after its last change in `row`.
    fn flat_row(&mut self) -> (Came, usize) {
        let (row, width) = (&mut self.row[..], self.fax.width as i64);
        let mut bits = self.bits;
        let (mut x, mut n) = (0, 1);
        let came = 'row: loop {
            if n + SPARE > row.len() {
                break Came::Full;
            }
            bits.refill_here();
            for colour in [&self.runs.white, &self.runs.black] {
                let Some(run) = bits.run(colour) else { break 'row Came::Broken };
                x += run;
                if x >= width {
                    break 'row Came::Whole;
                }
                change(row, &mut n, x);
            }
        };
        self.bits = bits;
        (came, n)
    }

    /// A row coded by the one above it (T.4's two dimensions, T.6).
    fn coded_row(&mut self) -> (Came, usize) {
        let (above, row, width) = (&self.above[..], &mut self.row[..], self.fax.width as i64);
        let mut bits = self.bits;
        // `x`: how far the row is known (before its first pixel at the start);
        // `n`: where its next change goes, odd while it is white; `i`: the
        // first change above right of `x` that is to the other colour.
        let (mut x, mut n, mut i) = (-1i64, 1, 1);
        let came = loop {
            if n + SPARE > row.len() {
                break Came::Full;
            }
            bits.refill_here();
            let (mode, len) = MODES[(bits.acc >> 57) as usize];
            bits.skip(len as i32);
            if mode < PASS {
                let to = above[i] as i64 + mode as i64;
                if to >= width {
                    break Came::Whole;
                }
                if to <= x {
                    break Came::Broken;
                }
                x = to;
                row[n] = to as u32;
                n += 1;
                // The change above before this one, if `to` is left of it.
                i = if above[i - 1] as i64 > to { i - 1 } else { i + 1 };
                while above[i] as i64 <= to {
                    i += 2;
                }
            } else if mode == PASS {
                x = above[i + 1] as i64;
                if x >= width {
                    break Came::Whole;
                }
                i += 2;
            } else if mode == ACROSS {
                let runs = self.runs;
                let (first, second) = if n & 1 == 1 { (&runs.white, &runs.black) } else { (&runs.black, &runs.white) };
                let (Some(a), Some(b)) = (bits.run(first), bits.run(second)) else { break Came::Broken };
                let to = x.max(0) + a;
                if to < width {
                    change(row, &mut n, to);
                }
                x = to + b;
                if x >= width {
                    break Came::Whole;
                }
                change(row, &mut n, x);
                while above[i] as i64 <= x {
                    i += 2;
                }
            } else {
                break Came::Broken;
            }
        };
        self.bits = bits;
        (came, n)
    }
}

/// Room kept in a row's changes for those of one code, and what goes around them.
const SPARE: usize = 8;

/// A row's changes can't be more than this, with what goes around them.
fn most(width: u32) -> usize {
    width as usize + 1 + SPARE
}

/// Room for `n` changes in all.
fn grow(changes: &mut Vec<u32>, n: usize) -> Result<(), Error> {
    changes.try_reserve_exact(n - changes.len()).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    changes.resize(n, 0);
    Ok(())
}

/// The colour changes at `x`. (A run of no pixels takes the change before it
/// back; the first white run is often one.)
#[inline(always)]
fn change(row: &mut [u32], n: &mut usize, x: i64) {
    if *n > 1 && row[*n - 1] as i64 == x {
        *n -= 1;
    } else {
        row[*n] = x as u32;
        *n += 1;
    }
}

/// Draw a row that is white up to the first of `changes`, black up to the
/// second, and so on; they end with the width.
fn paint(changes: &[u32], width: u32, line: &mut [u8]) {
    // 64 pixels, their colours up to the last change going on to the end.
    let (mut word, mut at) = (0u64, 0);
    for (i, &x) in changes.iter().enumerate() {
        if x == width && i & 1 == 0 {
            break; // (White to the end.)
        }
        let to = (x / 64) as usize * 8;
        if to > at {
            line[at..at + 8].copy_from_slice(&word.to_be_bytes());
            word = 0u64.wrapping_sub(word & 1);
            for eight in line[at + 8..to].chunks_exact_mut(8) {
                eight.copy_from_slice(&word.to_be_bytes());
            }
            at = to;
        }
        word ^= u64::MAX >> (x % 64);
        if x == width {
            break;
        }
    }
    let rest = &mut line[at..];
    let n = rest.len().min(8);
    rest[..n].copy_from_slice(&word.to_be_bytes()[..n]);
    let white = 0u64.wrapping_sub(word & 1) as u8;
    rest[n..].fill(white);
}

/// The coded data, its next bit highest in `acc`. Past the end come zeros: no
/// code is made of them alone, so nothing goes on there, but they may be taken
/// for the end of a code that is cut (`have` tells).
#[derive(Clone, Copy)]
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    acc: u64,
    /// Bits of the data in `acc`; under 0 when more than there were are used.
    have: i32,
    lsb_first: bool,
}

/// The zeros that a mark has at least.
const MARK: i32 = 11;

impl Bits<'_> {
    /// At least 32 bits, or all that are left.
    #[inline(never)]
    fn refill(&mut self) {
        self.refill_here();
    }

    /// [`Bits::refill`] for the loops over a row's codes, without a call.
    #[inline(always)]
    fn refill_here(&mut self) {
        if self.have >= 32 {
            return;
        }
        let next = match self.data.get(self.at..self.at + 8) {
            Some(next) => next.try_into().unwrap(),
            None if self.at == self.data.len() => return,
            None => self.last(),
        };
        let next = if self.lsb_first { u64::from_le_bytes(next).reverse_bits() } else { u64::from_be_bytes(next) };
        // (What is taken in beyond the bits counted is the same when it comes again.)
        self.acc |= next >> self.have;
        let bytes = ((63 - self.have) / 8).min((self.data.len() - self.at).min(8) as i32);
        self.at += bytes as usize;
        self.have += bytes * 8;
    }

    /// The last bytes, fewer than eight, and zeros.
    #[cold]
    fn last(&self) -> [u8; 8] {
        let mut last = [0; 8];
        let rest = &self.data[self.at..];
        last[..rest.len()].copy_from_slice(rest);
        last
    }

    #[inline(always)]
    fn skip(&mut self, n: i32) {
        self.acc <<= n;
        self.have -= n;
    }

    fn bit(&mut self) -> bool {
        self.refill();
        let bit = self.acc >> 63 == 1;
        self.skip(1);
        bit
    }

    /// The next run of a colour, None (and nothing skipped) at no code of it.
    #[inline(always)]
    fn run(&mut self, colour: &[u16; 8192]) -> Option<i64> {
        let code = colour[(self.acc >> 51) as usize];
        self.skip(code as i32 & 15);
        if (1..64 << 4).contains(&code) {
            return Some(code as i64 >> 4);
        }
        self.long_run(colour, code)
    }

    /// A run of 64 or more: any number of codes for its 64s, then the rest.
    fn long_run(&mut self, colour: &[u16; 8192], mut code: u16) -> Option<i64> {
        let mut run = 0;
        while code >= 64 << 4 {
            run += code as i64 >> 4;
            self.refill();
            code = colour[(self.acc >> 51) as usize];
            self.skip(code as i32 & 15);
        }
        self.refill();
        (code != 0).then_some(run + (code as i64 >> 4))
    }

    /// Past the zeros here and the 1 after them; false when there is none.
    fn skip_mark(&mut self) -> bool {
        loop {
            let zeros = self.acc.leading_zeros() as i32;
            if zeros < self.have {
                self.skip(zeros + 1);
                return true;
            }
            if self.at == self.data.len() {
                return false;
            }
            self.skip(self.have);
            self.refill();
        }
    }

    /// On to the next mark's zeros; false when no mark follows.
    fn find_mark(&mut self) -> bool {
        loop {
            self.refill();
            let zeros = self.acc.leading_zeros() as i32;
            if zeros >= MARK || zeros >= self.have {
                return { *self }.skip_mark();
            }
            self.skip(zeros + 1);
        }
    }

    /// Whether the code here, which no row goes on with, switches to pixels
    /// that aren't coded.
    fn uncompressed(&self, flat: bool) -> bool {
        self.acc >> 52 == 0b0000_0000_1111 && flat || self.acc >> 54 == 0b00_0000_1111 && !flat
    }
}

/// What a row coded by the one above does next, by seven bits: the next change
/// is this far right of the one above (-3 to 3), or one of the three below;
/// and the code's length.
static MODES: [(i8, u8); 128] = {
    let mut modes = [(NONE, 0); 128];
    let codes = [
        (0b1, 1, 0),
        (0b011, 3, 1),
        (0b010, 3, -1),
        (0b000011, 6, 2),
        (0b000010, 6, -2),
        (0b0000011, 7, 3),
        (0b0000010, 7, -3),
        (0b0001, 4, PASS),
        (0b001, 3, ACROSS),
    ];
    let mut c = 0;
    while c < codes.len() {
        let (code, len, mode) = codes[c];
        let mut i = code << (7 - len);
        while i < (code + 1) << (7 - len) {
            modes[i] = (mode, len);
            i += 1;
        }
        c += 1;
    }
    modes
};
/// The colour goes on under the next two changes above.
const PASS: i8 = 4;
/// Two runs follow.
const ACROSS: i8 = 5;
/// No code (a mark, an extension, damage).
const NONE: i8 = 6;

/// For the next 13 bits, what the code at their start says: the run times 16,
/// and the code's length; 0 for no code. (Made when first needed, and on the
/// heap: as constants, or in the lock itself, they are 32 KB of the program.)
struct Runs {
    white: [u16; 8192],
    black: [u16; 8192],
}

impl Runs {
    fn new() -> Runs {
        let table = |own: &[u16; 91]| {
            let mut table = [0; 8192];
            let runs = (0..64).chain((64..=2560).step_by(64));
            for (run, &code) in runs.zip(own.iter().chain(&LONGEST)) {
                let len = code.ilog2();
                let first = ((code as usize) << (13 - len)) - 8192;
                table[first..first + (8192 >> len)].fill(run << 4 | len as u16);
            }
            table
        };
        Runs { white: table(&WHITE), black: table(&BLACK) }
    }
}

/// T.4's codes for runs of 0 to 63 and of 64 to 1,728 by 64s, a 1 before each.
#[rustfmt::skip]
const WHITE: [u16; 91] = [
    0b1_00110101, 0b1_000111, 0b1_0111, 0b1_1000, 0b1_1011, 0b1_1100, 0b1_1110, 0b1_1111,
    0b1_10011, 0b1_10100, 0b1_00111, 0b1_01000, 0b1_001000, 0b1_000011, 0b1_110100, 0b1_110101,
    0b1_101010, 0b1_101011, 0b1_0100111, 0b1_0001100, 0b1_0001000, 0b1_0010111, 0b1_0000011, 0b1_0000100,
    0b1_0101000, 0b1_0101011, 0b1_0010011, 0b1_0100100, 0b1_0011000, 0b1_00000010, 0b1_00000011, 0b1_00011010,
    0b1_00011011, 0b1_00010010, 0b1_00010011, 0b1_00010100, 0b1_00010101, 0b1_00010110, 0b1_00010111, 0b1_00101000,
    0b1_00101001, 0b1_00101010, 0b1_00101011, 0b1_00101100, 0b1_00101101, 0b1_00000100, 0b1_00000101, 0b1_00001010,
    0b1_00001011, 0b1_01010010, 0b1_01010011, 0b1_01010100, 0b1_01010101, 0b1_00100100, 0b1_00100101, 0b1_01011000,
    0b1_01011001, 0b1_01011010, 0b1_01011011, 0b1_01001010, 0b1_01001011, 0b1_00110010, 0b1_00110011, 0b1_00110100,
    0b1_11011, 0b1_10010, 0b1_010111, 0b1_0110111, 0b1_00110110, 0b1_00110111, 0b1_01100100, 0b1_01100101,
    0b1_01101000, 0b1_01100111, 0b1_011001100, 0b1_011001101, 0b1_011010010, 0b1_011010011, 0b1_011010100, 0b1_011010101,
    0b1_011010110, 0b1_011010111, 0b1_011011000, 0b1_011011001, 0b1_011011010, 0b1_011011011, 0b1_010011000, 0b1_010011001,
    0b1_010011010, 0b1_011000, 0b1_010011011,
];
#[rustfmt::skip]
const BLACK: [u16; 91] = [
    0b1_0000110111, 0b1_010, 0b1_11, 0b1_10, 0b1_011, 0b1_0011, 0b1_0010, 0b1_00011,
    0b1_000101, 0b1_000100, 0b1_0000100, 0b1_0000101, 0b1_0000111, 0b1_00000100, 0b1_00000111, 0b1_000011000,
    0b1_0000010111, 0b1_0000011000, 0b1_0000001000, 0b1_00001100111, 0b1_00001101000, 0b1_00001101100, 0b1_00000110111, 0b1_00000101000,
    0b1_00000010111, 0b1_00000011000, 0b1_000011001010, 0b1_000011001011, 0b1_000011001100, 0b1_000011001101, 0b1_000001101000, 0b1_000001101001,
    0b1_000001101010, 0b1_000001101011, 0b1_000011010010, 0b1_000011010011, 0b1_000011010100, 0b1_000011010101, 0b1_000011010110, 0b1_000011010111,
    0b1_000001101100, 0b1_000001101101, 0b1_000011011010, 0b1_000011011011, 0b1_000001010100, 0b1_000001010101, 0b1_000001010110, 0b1_000001010111,
    0b1_000001100100, 0b1_000001100101, 0b1_000001010010, 0b1_000001010011, 0b1_000000100100, 0b1_000000110111, 0b1_000000111000, 0b1_000000100111,
    0b1_000000101000, 0b1_000001011000, 0b1_000001011001, 0b1_000000101011, 0b1_000000101100, 0b1_000001011010, 0b1_000001100110, 0b1_000001100111,
    0b1_0000001111, 0b1_000011001000, 0b1_000011001001, 0b1_000001011011, 0b1_000000110011, 0b1_000000110100, 0b1_000000110101, 0b1_0000001101100,
    0b1_0000001101101, 0b1_0000001001010, 0b1_0000001001011, 0b1_0000001001100, 0b1_0000001001101, 0b1_0000001110010, 0b1_0000001110011, 0b1_0000001110100,
    0b1_0000001110101, 0b1_0000001110110, 0b1_0000001110111, 0b1_0000001010010, 0b1_0000001010011, 0b1_0000001010100, 0b1_0000001010101, 0b1_0000001011010,
    0b1_0000001011011, 0b1_0000001100100, 0b1_0000001100101,
];
/// The same for 1,792 to 2,560 by 64s, of either colour.
#[rustfmt::skip]
const LONGEST: [u16; 13] = [
    0b1_00000001000, 0b1_00000001100, 0b1_00000001101, 0b1_000000010010, 0b1_000000010011, 0b1_000000010100, 0b1_000000010101,
    0b1_000000010110, 0b1_000000010111, 0b1_000000011100, 0b1_000000011101, 0b1_000000011110, 0b1_000000011111,
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Coded data written bit by bit.
    #[derive(Clone, Default)]
    struct Pen(Vec<bool>);

    impl Pen {
        /// The bits of `text`, spaces left out.
        fn put(mut self, text: &str) -> Pen {
            self.0.extend(text.bytes().filter(|b| *b != b' ').map(|b| b == b'1'));
            self
        }

        fn mark(self) -> Pen {
            self.put("000000000001")
        }

        /// Runs, white first.
        fn runs(mut self, runs: &[u16]) -> Pen {
            for (i, &run) in runs.iter().enumerate() {
                let own = if i & 1 == 0 { &WHITE } else { &BLACK };
                let mut code = |code: u16| self.0.extend((0..code.ilog2()).rev().map(|k| code >> k & 1 == 1));
                if run >= 64 {
                    code(*own[64..].iter().chain(&LONGEST).nth(run as usize / 64 - 1).unwrap());
                }
                code(own[run as usize % 64]);
            }
            self
        }

        fn bytes(&self) -> Vec<u8> {
            self.0.chunks(8).map(|c| c.iter().enumerate().fold(0, |b, (i, &on)| b | (on as u8) << (7 - i))).collect()
        }
    }

    const G3: Coding = Coding::G3 { two_d: false };
    const MIXED: Coding = Coding::G3 { two_d: true };

    fn fax(coding: Coding, rows: u32) -> Fax {
        Fax { coding, width: 12, rows, lsb_first: false, uncompressed: false }
    }

    /// The rows as text, `|` where they stop counting; and those damaged.
    fn read(pen: &Pen, fax: Fax) -> (String, u32) {
        let data = pen.bytes();
        let mut out = vec![0x5A; fax.rows as usize * fax.stride()];
        let mut rows = Rows::new(&data, fax).unwrap();
        let n = rows.read(&mut out).unwrap() as usize;
        let damaged = rows.damaged();
        let mut text = String::new();
        for (y, line) in out.chunks(fax.stride()).enumerate() {
            text.push_str(if y == n { "|" } else { " " });
            text.extend((0..fax.width as usize).map(|x| if line[x / 8] << (x % 8) & 128 != 0 { '#' } else { '.' }));
            assert_eq!(line[1] & 15, 0, "past the width");
        }
        // The same a row at a time, and with the bits of every byte turned.
        let turned: Vec<u8> = data.iter().map(|b| b.reverse_bits()).collect();
        let mut rows = Rows::new(&turned, Fax { lsb_first: true, ..fax }).unwrap();
        let mut again = vec![0x5A; out.len()];
        let came: u32 = again.chunks_mut(fax.stride()).map(|line| rows.read(line).unwrap()).sum();
        assert_eq!((came as usize, again), (n, out));
        (text, damaged)
    }

    const ROWS: [&[u16]; 4] = [&[3, 4, 5], &[0, 5, 2, 5], &[12], &[5, 7]];
    const DRAWN: &str = " ...####..... #####..##### ............ .....#######";

    #[test]
    fn marks_that_are_there_or_not() {
        let rows = |before: fn(usize, Pen) -> Pen| ROWS.iter().enumerate().fold(Pen::default(), |pen, (i, r)| before(i, pen).runs(r));
        let whole = [
            rows(|_, pen| pen.mark()),
            rows(|_, pen| pen),
            rows(|i, pen| if i > 0 { pen.mark() } else { pen }),
            rows(|i, pen| if i == 0 { pen.mark() } else { pen }),
            rows(|i, pen| if i == 0 { pen.mark() } else { pen }).put(&"0".repeat(500)),
            rows(|i, pen| pen.put(&"0".repeat(i * 97)).mark()),
            rows(|i, pen| (0..=i).fold(pen, |pen, _| pen.mark())),
            // What comes before the first mark and is no row.
            rows(|i, pen| if i == 0 { pen.put("10110").mark() } else { pen.mark() }),
        ];
        for (i, pen) in whole.iter().enumerate() {
            assert_eq!(read(pen, fax(G3, 4)), (DRAWN.into(), 0), "{i}");
        }
        // One missing between others: its row is taken for the end of the one above.
        let missing = rows(|i, pen| if i != 2 { pen.mark() } else { pen });
        assert_eq!(read(&missing, fax(G3, 4)), (" ...####..... #####..##### .....#######|............".into(), 0));
        // Six marks end it, whatever follows; more rows asked for than there are.
        let end = (0..6).fold(whole[0].clone(), |pen, _| pen.mark()).runs(ROWS[0]);
        assert_eq!(read(&end, fax(G3, 6)), (format!("{DRAWN}|............ ............"), 0));
        assert_eq!(read(&whole[1], fax(G3, 5)), (format!("{DRAWN}|............"), 0));
        assert_eq!(read(&Pen::default().put(&"0".repeat(999)), fax(G3, 1)), ("|............".into(), 0));
        // A mark before the first row, or the first two, and none after it but those at the end: six, or one.
        let coded = |coding, marked: usize, end: usize| {
            let mark = |pen: Pen, tag| if coding == MIXED { pen.mark().put(tag) } else { pen.mark() };
            let pen = ROWS.iter().enumerate().fold(Pen::default(), |pen, (i, r)| match i {
                _ if i < marked => mark(pen, "1").runs(r),
                _ if coding == MIXED => pen.put("1").runs(r),
                _ => pen.runs(r),
            });
            (0..end).fold(pen, |pen, _| mark(pen, "1"))
        };
        for (coding, marked, end) in [G3, MIXED].into_iter().flat_map(|c| (0..5).flat_map(move |m| [0, 1, 6].map(|e| (c, m, e)))) {
            let pen = coded(coding, marked, end);
            assert_eq!(read(&pen, fax(coding, 4)), (DRAWN.into(), 0), "{coding:?}, {marked} marks, {end} at the end");
            let more = read(&pen.put(&"0".repeat(40)), fax(coding, 6));
            assert_eq!(more, (format!("{DRAWN}|............ ............"), 0), "{coding:?}, {marked} marks, {end} at the end");
        }
        // Rows on whole bytes, on even ones and further apart; the last needs no filling up.
        for by in [8, 16, 160] {
            let pen = ROWS.iter().fold(Pen::default(), |mut pen, r| {
                pen.0.resize(pen.0.len().next_multiple_of(by), false);
                pen.runs(r)
            });
            assert_eq!(read(&pen, fax(Coding::Rle, 4)), (DRAWN.into(), 0));
        }
    }

    #[test]
    fn damaged_rows() {
        let around = |row: fn(Pen) -> Pen| row(Pen::default().mark().runs(ROWS[0]).mark()).mark().runs(ROWS[3]);
        for (row, want, damaged) in [
            (around(|p| p.runs(&[3, 4])), "...####.....", 1),                      // short
            (around(|p| p.runs(&[3])), "............", 1),                         // a black run without its end
            (around(|p| p.runs(&[3, 4]).put("000000001")), "...####.....", 1),      // no code
            (around(|p| p.runs(&[3, 4, 60, 9, 9])), "...####.....", 0),             // too long
            (around(|p| p.runs(&[3, 64, 2560])), "...#########", 0),
        ] {
            assert_eq!(read(&row, fax(G3, 3)), (format!(" ...####..... {want} .....#######"), damaged));
        }
        // The data ends in a row: what came of it is there, but it isn't counted.
        let cut = Pen::default().mark().runs(ROWS[0]).mark().runs(&[1, 2]);
        assert_eq!(read(&cut, fax(G3, 3)), (" ...####.....|.##......... ............".into(), 0));
        assert_eq!(read(&Pen::default().runs(&[1, 2]), fax(Coding::Rle, 1)), ("|.##.........".into(), 0));
        // Without marks a row too long is cut, and the next begins after it.
        let long = Pen::default().runs(ROWS[0]).runs(&[3, 20]).runs(ROWS[3]);
        assert_eq!(read(&long, fax(G3, 3)), (" ...####..... ...######### .....#######".into(), 0));
    }

    #[test]
    fn data_cut_anywhere() {
        // A row counts when all its bits are there: the zeros read past the end
        // may make up the end of a code, as of each row's last here.
        let runs: [&[u16]; 5] = [&[9, 3], &[2, 10], &[3, 9], &[11, 1], &[1, 6, 2, 3]];
        for coding in [G3, MIXED, Coding::G4, Coding::Rle] {
            for marks in [false, true] {
                let (mut pen, mut ends) = (Pen::default(), Vec::new());
                for r in runs {
                    match coding {
                        Coding::G4 => {
                            for two in r.chunks(2) {
                                // (The second pair starts white, as the first does.)
                                pen = pen.put("001").runs(two);
                            }
                        }
                        Coding::Rle => {
                            pen.0.resize(pen.0.len().next_multiple_of(8), false);
                            pen = pen.runs(r);
                        }
                        Coding::G3 { two_d } => {
                            pen = if marks { pen.mark() } else { pen };
                            pen = if two_d { pen.put("1") } else { pen }.runs(r);
                        }
                    }
                    ends.push(pen.0.len());
                }
                let whole = read(&pen, fax(coding, 5));
                assert!(!whole.0.contains('|') && whole.1 == 0, "{whole:?}");
                for bytes in 0..=pen.0.len() / 8 {
                    let mut cut = pen.clone();
                    cut.0.truncate(bytes * 8);
                    let (text, _) = read(&cut, fax(coding, 5));
                    let n = ends.iter().filter(|&&end| end <= bytes * 8).count();
                    assert_eq!(text.find('|'), (n < 5).then_some(n * 13), "{coding:?}, {bytes} bytes: {text}");
                    assert_eq!(text[..n * 13], whole.0[..n * 13], "{coding:?}, {bytes} bytes");
                }
            }
        }
    }

    #[test]
    fn zeros_that_complete_a_code() {
        // libtiff's picture of it, too. (25 bits; the last, a 0, is cut off.)
        let page = Pen::default().put("001").runs(&[11, 1]).put("001").runs(&[2, 10]);
        assert_eq!(read(&page, fax(Coding::G4, 2)), (" ...........# ..##########".into(), 0));
        let cut = Pen(page.0[..24].to_vec());
        assert_eq!(read(&cut, fax(Coding::G4, 2)), (" ...........#|..##########".into(), 0));
    }

    #[test]
    fn what_a_byte_can_hold() {
        // (For the reader's rule on strips said to be larger than they can be.)
        for width in [1u32, 8, 9, 100, 4961] {
            let fax = Fax { width, ..fax(Coding::G4, 4000) };
            let mut out = vec![0; 4000 * fax.stride()];
            assert_eq!(decode(&[0xFF; 100], fax, &mut out).unwrap(), 800, "{width}");
        }
        // White: 1,664 is the shortest for what it gives, in six bits.
        let pen = Pen::default().put(&"011000".repeat(800)).put("1011");
        let bytes = pen.bytes();
        let fax = Fax { width: 800 * 1664 + 4, ..fax(Coding::Rle, 1) };
        assert_eq!(decode(&bytes, fax, &mut vec![0; fax.stride()]).unwrap(), 1);
        assert!(fax.stride() > 276 * bytes.len() && fax.stride() < 278 * bytes.len());
    }

    #[test]
    fn rows_by_the_row_above() {
        let start = || Pen::default().put("001").runs(&[3, 4]).put("1"); // two runs, then on as above
        let page = start()
            .put("1 1 1")
            .put("000011 010 1") // two to the right, one to the left
            .put("0001 1") // both changes above passed over
            .put("0000010 1") // three to the left of the end
            .put("001").runs(&[2, 3]).put("001").runs(&[0, 2]).put("0000011"); // a run of none joins two
        let drawn = " ...####..... ...####..... .....#...... ............ .........### ..#####.....";
        assert_eq!(read(&page, fax(Coding::G4, 6)), (drawn.into(), 0));
        assert_eq!(read(&page.clone().mark().mark().put("1111"), fax(Coding::G4, 7)), (format!("{drawn}|............"), 0));
        // Longer than the width, twice; then damage: no code, and a change left of where the row is.
        let long = start().put("001").runs(&[9, 7]).put("1 011");
        assert_eq!(read(&long.clone().put("1 0000000 1"), fax(Coding::G4, 5)),
            (" ...####..... .........### .........###|............ ............".into(), 0));
        assert_eq!(read(&start().put("1 0000010 0000010 0000010"), fax(Coding::G4, 3)),
            (" ...####.....|...#........ ............".into(), 0));

        // Group 3: a bit says which way a row is coded, with a mark before it or without.
        let mixed = |mark: fn(Pen) -> Pen, bad: &str| {
            mark(mark(mark(Pen::default()).put("1").runs(ROWS[0])).put("0").put(bad)).put("1").runs(ROWS[3])
        };
        let drawn = " ...####..... ...####..... .....#######";
        assert_eq!(read(&mixed(|pen| pen.mark(), "111"), fax(MIXED, 3)), (drawn.into(), 0));
        assert_eq!(read(&mixed(|pen| pen, "111"), fax(MIXED, 3)), (drawn.into(), 0));
        assert_eq!(read(&mixed(|pen| pen.mark(), "11 00000001"), fax(MIXED, 3)), (drawn.into(), 1));
    }

    #[test]
    fn pixels_that_are_not_coded() {
        let four = Pen::default().put("001").runs(&[3, 4]).put("1 0000001111 0101");
        let flat = Pen::default().mark().runs(ROWS[0]).mark().put("000000001111 0101");
        for (pen, coding) in [(four, Coding::G4), (flat, G3)] {
            // Damage, where the tags don't speak of them.
            assert_eq!(read(&pen, fax(coding, 2)), (" ...####.....|............".into(), 0));
            let said = decode(&pen.bytes(), Fax { uncompressed: true, ..fax(coding, 2) }, &mut [0; 4]).unwrap_err();
            assert_eq!(said.reason, "the fax data switches to its uncompressed mode, which isn't read");
        }
    }

    #[test]
    fn odd_sizes() {
        let page = ROWS.iter().fold(Pen::default(), |pen, r| pen.runs(r)).bytes();
        // Room for fewer rows, for more, and for a part of one.
        let mut out = [0x5A; 5];
        assert_eq!(decode(&page, fax(G3, 4), &mut out).unwrap(), 2);
        assert_eq!(out, [0b00011110, 0, 0b11111001, 0b11110000, 0x5A]);
        let mut out = [0x5A; 8];
        assert_eq!(decode(&page, fax(G3, 1), &mut out).unwrap(), 1);
        assert_eq!(out, [0b00011110, 0, 0, 0, 0, 0, 0, 0]);
        for coding in [G3, MIXED, Coding::G4, Coding::Rle] {
            assert_eq!(decode(&[], fax(coding, 1), &mut [0; 2]).unwrap(), 0);
            assert_eq!(decode(&page, Fax { width: 0, ..fax(coding, 9) }, &mut [0; 2]).unwrap(), 0);
            assert_eq!(decode(&page, fax(coding, 0), &mut [0; 2]).unwrap(), 0);
        }
        // The widest that a TIFF can say: memory for what is there, not for the width.
        let wide = Fax { width: u32::MAX, ..fax(G3, u32::MAX) };
        assert_eq!(decode(&page, wide, &mut [0; 2]).unwrap(), 0);
        let mut rows = Rows::new(&page, wide).unwrap();
        assert!(rows.next_row().unwrap() && rows.row.len() + rows.above.len() < 9000);
    }

    #[test]
    fn a_change_at_every_pixel() {
        // Past the room there is at first, white first and black first.
        for (width, first) in [(1u32, 0u16), (4095, 0), (4096, 1), (4097, 1), (9000, 0), (20_001, 1)] {
            let mut pen = Pen::default();
            for _ in 0..3 {
                let row = std::iter::once(first).chain(std::iter::repeat_n(1, (width - first as u32) as usize));
                pen = pen.runs(&row.collect::<Vec<_>>());
            }
            let fax = Fax { width, ..fax(G3, 3) };
            let mut out = vec![0; 3 * fax.stride()];
            assert_eq!(decode(&pen.bytes(), fax, &mut out).unwrap(), 3, "{width}");
            let byte = if first == 0 { 0xAA } else { 0x55 };
            for line in out.chunks(fax.stride()) {
                assert!(line[..width as usize / 8].iter().all(|&b| b == byte), "{width}");
                assert_eq!(line[fax.stride() - 1], byte & (0xFF00u16 >> ((width - 1) % 8 + 1)) as u8, "{width}");
            }
        }
    }

    #[test]
    fn what_the_tags_say() {
        let of = |compression, options| Fax::from_tiff(compression, options, 12, 3, false).map(|f| (f.coding, f.uncompressed));
        assert_eq!((of(2, 3), of(32771, 0)), (Some((Coding::Rle, false)), Some((Coding::Rle, false))));
        assert_eq!((of(3, 0), of(3, 5), of(3, 2)), (Some((G3, false)), Some((MIXED, false)), Some((G3, true))));
        assert_eq!((of(4, 0), of(4, 2), of(5, 0)), (Some((Coding::G4, false)), Some((Coding::G4, true)), None));
    }
}
