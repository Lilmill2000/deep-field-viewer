//! A resumable DEFLATE decoder that can start at any bit of the stream.
//!
//! Two things set it apart from an ordinary inflater:
//!   * its input is a chain of fixed-size segments (so the compressed stream
//!     never has to sit in memory in one piece), and
//!   * it is generic over the output symbol. With `u8` it is a normal decoder.
//!     With `u16` the 32 KiB window before the starting point is unknown and
//!     is represented by marker symbols 256 + i, which are resolved later,
//!     once the bytes before the starting point are known. That is what lets
//!     many threads inflate one stream at once.
use crate::{zeroed, NoMemory};
use std::ptr;
use std::sync::{Arc, OnceLock};

pub const WSIZE: usize = 32768;
/// Bytes after a segment's payload that mirror the head of the next segment.
pub const PAD: usize = 64;
/// Room the decoder may use past the output limit it is given.
pub const OUT_SLACK: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Io,
    NotPng,
    BadHeader,
    Unsupported,
    Corrupt,
    Truncated,
    Cancelled,
    Internal,
    /// A speculative decoder asked for input it is not allowed to wait for.
    Limit,
    /// Working memory could not be had.
    NoMemory,
}

impl From<NoMemory> for Error {
    fn from(_: NoMemory) -> Error {
        Error::NoMemory
    }
}

pub struct Seg {
    /// `s + PAD` bytes: the payload, then a copy of the next segment's head
    /// (zeros after the end of the stream).
    pub data: Vec<u8>,
    /// Payload bytes that are real (== s except in the last segment).
    pub valid: usize,
    pub last: bool,
    /// Up to this offset the fast decoding loop may run without looking
    /// where the stream ends (it reads ahead a little).
    pub fast_limit: usize,
    /// Where the stream ends, in bytes from the start of this segment, when
    /// that is within reach of it; otherwise `usize::MAX`.
    pub stream_end: usize,
}

/// The fast loop uses at most this many bytes past the offset it checks.
pub const FAST_MARGIN: usize = 16;

impl Seg {
    /// The stream's last segment, holding `valid` bytes.
    pub fn last(data: Vec<u8>, valid: usize) -> Seg {
        Seg { data, valid, last: true, fast_limit: valid.saturating_sub(FAST_MARGIN), stream_end: valid }
    }
    /// A full segment of `s` bytes, followed by one with `next_valid` bytes
    /// which is the last if `next_last`.
    pub fn full(data: Vec<u8>, s: usize, next_valid: usize, next_last: bool) -> Seg {
        if next_last && next_valid < FAST_MARGIN {
            Seg { data, valid: s, last: false, fast_limit: s + next_valid - FAST_MARGIN, stream_end: s + next_valid }
        } else {
            Seg { data, valid: s, last: false, fast_limit: s, stream_end: usize::MAX }
        }
    }
}

pub trait SegSource: Send + Sync {
    /// Segment `idx`, waiting for it to be read if need be.
    fn get(&self, idx: usize) -> Result<Arc<Seg>, Error>;
    fn seg_size(&self) -> usize;
}

const LTB: u32 = 11;
const DTB: u32 = 8;
const LT_SIZE: usize = (1 << LTB) + 288 * 16;
const DT_SIZE: usize = (1 << DTB) + 32 * 128;
const LMASK: u64 = (1 << LTB) - 1;
const DMASK: u64 = (1 << DTB) - 1;

/// One or two literals. The other bits of such an entry: 29 and 30 how many,
/// 24 to 28 the length of the first one's code, 16 to 23 the second, 8 to 15
/// the first, 0 to 7 the bits both codes take.
const F_LIT: u32 = 1 << 31;
const F_EXC: u32 = 1 << 15;
const F_SUB: u32 = 1 << 14;
const F_EOB: u32 = 1 << 13;
const F_TEMP: u32 = 1 << 12;
const INVALID: u32 = F_EXC;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const PRE_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

#[inline(always)]
fn litlen_entry(sym: usize, bits: u32) -> u32 {
    if sym < 256 {
        F_LIT | 1 << 29 | bits << 24 | (sym as u32) << 8 | bits
    } else if sym == 256 {
        F_EXC | F_EOB | bits
    } else if sym <= 285 {
        ((LEN_BASE[sym - 257] as u32) << 16) | (bits << 8) | (bits + LEN_EXTRA[sym - 257] as u32)
    } else {
        INVALID
    }
}

#[inline(always)]
fn dist_entry(sym: usize, bits: u32) -> u32 {
    if sym < 30 {
        ((DIST_BASE[sym] as u32) << 16) | (bits << 8) | (bits + DIST_EXTRA[sym] as u32)
    } else {
        INVALID
    }
}

/// Build a decoding table from code lengths. `strict` applies zlib's rule
/// (the code must be complete, or be a single 1-bit code); otherwise an
/// incomplete code is accepted and its unused patterns decode as errors.
fn build_table(lens: &[u8], table: &mut [u32], tb: u32, is_dist: bool, strict: bool) -> bool {
    let mut count = [0u32; 16];
    for &l in lens {
        count[(l & 15) as usize] += 1;
    }
    count[0] = 0;
    let main = 1usize << tb;
    table[..main].fill(INVALID);
    let mut left: i32 = 1;
    let mut total = 0u32;
    let mut maxlen = 0u32;
    for l in 1..=15usize {
        left = (left << 1) - count[l] as i32;
        if left < 0 {
            return false;
        }
        total += count[l];
        if count[l] > 0 {
            maxlen = l as u32;
        }
    }
    if total == 0 {
        return is_dist || !strict;
    }
    if left > 0 && strict && maxlen != 1 {
        return false;
    }
    let mut first = [0u32; 16];
    let mut code = 0u32;
    for l in 1..=15usize {
        code = (code + count[l - 1]) << 1;
        first[l] = code;
    }
    let mut next = first;
    for (sym, &l) in lens.iter().enumerate() {
        if l == 0 {
            continue;
        }
        let l = (l & 15) as u32;
        let c = next[l as usize];
        next[l as usize] += 1;
        let r = (c.reverse_bits() >> (32 - l)) as usize;
        if l <= tb {
            let e = if is_dist { dist_entry(sym, l) } else { litlen_entry(sym, l) };
            let step = 1usize << l;
            let mut i = r;
            while i < main {
                table[i] = e;
                i += step;
            }
        } else {
            let p = r & (main - 1);
            let cur = table[p];
            let cm = if cur & F_TEMP != 0 { cur & 0xff } else { 0 };
            if l > cm {
                table[p] = F_EXC | F_TEMP | l;
            }
        }
    }
    if maxlen > tb {
        let mut next = first;
        let mut free = main;
        for (sym, &l) in lens.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let l = (l & 15) as u32;
            let c = next[l as usize];
            next[l as usize] += 1;
            if l <= tb {
                continue;
            }
            let r = (c.reverse_bits() >> (32 - l)) as usize;
            let p = r & (main - 1);
            let mut cur = table[p];
            if cur & F_TEMP != 0 {
                let sb = (cur & 0xff) - tb;
                let start = free;
                free += 1usize << sb;
                if free > table.len() {
                    return false;
                }
                table[start..free].fill(INVALID);
                cur = F_EXC | F_SUB | ((start as u32) << 16) | (sb << 8) | tb;
                table[p] = cur;
            }
            let start = (cur >> 16) as usize;
            let sb = (cur >> 8) & 0xf;
            let e = if is_dist { dist_entry(sym, l - tb) } else { litlen_entry(sym, l - tb) };
            let step = 1usize << (l - tb);
            let mut i = r >> tb;
            while i < (1usize << sb) {
                table[start + i] = e;
                i += step;
            }
        }
    }
    true
}

/// Let entries of a literals table's main part hold two literals where the
/// codes of both fit its index: a photo is little else, and a turn of the
/// loop waits for each look into the table (P6-N3d).
fn pair_literals(table: &mut [u32]) {
    let main = &mut table[..1 << LTB];
    // From the top down: what follows a code of `i` stands at a smaller
    // index, whose entry is still a single one. (0 follows itself.)
    for i in (0..main.len()).rev() {
        let one = main[i];
        let first = one & 15;
        let two = main[i >> first];
        let bits = first + (two & 15);
        let both = F_LIT | 2 << 29 | first << 24 | (two & 0xff00) << 8 | (one & 0xff00) | bits;
        main[i] = if (one & two & F_LIT != 0) & (bits <= LTB) { both } else { one };
    }
}

/// Whether that pays in a long block: a quarter of the looks or more find
/// two, going by the lengths of the literals' codes (a code of `l` bits
/// stands for one symbol in `2^l`).
fn pairs_pay(literals: &[u8]) -> bool {
    let mut share = [0u32; 12]; // of the codes of each length, in 2^-11
    for &l in literals {
        if (1..=LTB as u8).contains(&l) {
            share[l as usize] += 1 << (LTB - l as u32);
        }
    }
    let both: u32 = (1..LTB as usize).map(|l| share[l] * share[1..=LTB as usize - l].iter().sum::<u32>()).sum();
    both >= 1 << (2 * LTB - 2)
}

/// Bytes a block must have made before its table is paired, which costs as
/// much as is won on about 3,000 symbols: some files have blocks of 128.
const LONG_BLOCK: usize = 4096;

struct Fixed {
    lt: Vec<u32>,
    dt: Vec<u32>,
}

fn fixed_tables() -> &'static Fixed {
    static F: OnceLock<Fixed> = OnceLock::new();
    F.get_or_init(|| {
        let mut lens = [0u8; 288];
        for (i, l) in lens.iter_mut().enumerate() {
            *l = if i < 144 {
                8
            } else if i < 256 {
                9
            } else if i < 280 {
                7
            } else {
                8
            };
        }
        let mut lt = vec![0u32; LT_SIZE];
        let mut dt = vec![0u32; DT_SIZE];
        build_table(&lens, &mut lt, LTB, false, false);
        build_table(&[5u8; 32], &mut dt, DTB, true, false);
        Fixed { lt, dt }
    })
}

/// An output symbol: a byte, or a byte-or-marker.
pub trait Sym: Copy + Send + 'static {
    fn lit(b: u8) -> Self;
    /// The two literals of an entry (the second may be nothing yet).
    ///
    /// # Safety
    /// `at[..2]` must be writable.
    unsafe fn put_lits(at: *mut Self, entry: u32);
    /// Copy `len` symbols from `dist` back. May write up to 15 symbols more.
    ///
    /// # Safety
    /// `base[op - dist .. op + len + 16]` must be inside one allocation.
    unsafe fn copy_match(base: *mut Self, op: usize, dist: usize, len: usize, marker_bound: &mut usize);
    /// # Safety
    /// `dst[..n]` and `src[..n]` must be valid.
    unsafe fn copy_bytes(dst: *mut Self, src: *const u8, n: usize);
}

const SMALL_STEP: [usize; 8] = [8, 8, 8, 6, 8, 5, 6, 7];

impl Sym for u8 {
    #[inline(always)]
    fn lit(b: u8) -> u8 {
        b
    }
    #[inline(always)]
    unsafe fn put_lits(at: *mut u8, entry: u32) {
        ptr::write_unaligned(at as *mut u16, ((entry >> 8) as u16).to_le());
    }
    // SAFETY (all of it): the caller vouches for `base[op - dist .. op + len + 16]`.
    // Every branch reads from `op - dist` on and writes less than 16 bytes
    // past `op + len`; the copies go forward in steps no longer than `dist`
    // (or stamp a pattern laid out beforehand), so an overlapping match
    // repeats its own output, as DEFLATE means it to.
    #[inline(always)]
    unsafe fn copy_match(base: *mut u8, op: usize, dist: usize, len: usize, _mb: &mut usize) {
        let dst = base.add(op);
        let src = dst.sub(dist);
        if dist >= 16 {
            let mut i = 0;
            loop {
                ptr::copy_nonoverlapping(src.add(i), dst.add(i), 16);
                i += 16;
                if i >= len {
                    break;
                }
            }
        } else if dist >= 8 {
            let mut i = 0;
            loop {
                let v = ptr::read_unaligned(src.add(i) as *const u64);
                ptr::write_unaligned(dst.add(i) as *mut u64, v);
                i += 8;
                if i >= len {
                    break;
                }
            }
        } else if dist == 1 {
            ptr::write_bytes(dst, *src, len);
        } else {
            // A short period: lay the pattern out once, then stamp it.
            let mut pat = [0u8; 8];
            let mut j = 0;
            for p in pat.iter_mut() {
                *p = *src.add(j);
                j += 1;
                if j == dist {
                    j = 0;
                }
            }
            let v = u64::from_ne_bytes(pat);
            let step = SMALL_STEP[dist];
            let mut i = 0;
            while i < len {
                ptr::write_unaligned(dst.add(i) as *mut u64, v);
                i += step;
            }
        }
    }
    #[inline(always)]
    unsafe fn copy_bytes(dst: *mut u8, src: *const u8, n: usize) {
        ptr::copy_nonoverlapping(src, dst, n);
    }
}

impl Sym for u16 {
    #[inline(always)]
    fn lit(b: u8) -> u16 {
        b as u16
    }
    #[inline(always)]
    unsafe fn put_lits(at: *mut u16, entry: u32) {
        ptr::write_unaligned(at as *mut u32, if cfg!(target_endian = "little") { (entry >> 8 & 0xff) | (entry & 0xff0000) } else { (entry >> 8 & 0xff) << 16 | (entry >> 16 & 0xff) });
    }
    // SAFETY: as for bytes; the steps here are 8 symbols, so at most 7 are
    // written past `op + len`.
    #[inline(always)]
    unsafe fn copy_match(base: *mut u16, op: usize, dist: usize, len: usize, marker_bound: &mut usize) {
        let dst = base.add(op);
        let src = dst.sub(dist);
        if op - dist >= *marker_bound {
            if dist >= 8 {
                let mut i = 0;
                loop {
                    ptr::copy_nonoverlapping(src.add(i), dst.add(i), 8);
                    i += 8;
                    if i >= len {
                        break;
                    }
                }
            } else {
                for i in 0..len {
                    *dst.add(i) = *src.add(i);
                }
            }
        } else {
            let mut or = 0u16;
            for i in 0..len {
                let v = *src.add(i);
                or |= v;
                *dst.add(i) = v;
            }
            if or >= 256 {
                *marker_bound = op + len;
            }
        }
    }
    #[inline(always)]
    unsafe fn copy_bytes(dst: *mut u16, src: *const u8, n: usize) {
        for i in 0..n {
            *dst.add(i) = *src.add(i) as u16;
        }
    }
}

pub struct OutBuf<T> {
    pub buf: Vec<T>,
    /// Next symbol to write.
    pub pos: usize,
    /// Matches may not reach back before this index.
    pub valid_start: usize,
    /// Every symbol at or after this index is a plain byte (u16 mode).
    pub marker_bound: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// At a block boundary at or past the requested bit.
    Boundary,
    /// The output limit was reached (possibly in the middle of a block).
    OutFull,
    /// The final block has ended.
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Header,
    Stored,
    Huff,
    Done,
}

enum HuffStop {
    Eob,
    OutFull,
}

pub struct Inflater {
    src: Arc<dyn SegSource>,
    s: usize,
    seg: Arc<Seg>,
    seg_idx: usize,
    in_limit: usize,
    pos: usize,
    bitbuf: u64,
    bitcnt: u32,
    state: State,
    final_block: bool,
    fixed: bool,
    stored_left: usize,
    lt: Vec<u32>,
    dt: Vec<u32>,
    /// The table `lt` is to be paired once the block has proved to be long.
    pair: bool,
    /// What the last dynamic block has made so far.
    made: usize,
    /// Highest segment this decoder may ask for.
    pub max_seg: usize,
    pub blocks_done: u32,
}

/// Eight bytes at `p`, little-endian.
///
/// # Safety
/// `p[..8]` must be readable.
#[inline(always)]
unsafe fn rd64(p: *const u8) -> u64 {
    u64::from_le(ptr::read_unaligned(p as *const u64))
}

impl Inflater {
    /// A decoder positioned at `bit` of the stream, at a block header.
    pub fn new(src: Arc<dyn SegSource>, bit: u64) -> Result<Inflater, Error> {
        let s = src.seg_size();
        let idx = ((bit / 8) / s as u64) as usize;
        let seg = src.get(idx)?;
        Inflater::new_at(src, seg, idx, bit)
    }

    /// The same, when the segment holding `bit` is already at hand.
    pub fn new_at(src: Arc<dyn SegSource>, seg: Arc<Seg>, idx: usize, bit: u64) -> Result<Inflater, Error> {
        let s = src.seg_size();
        let mut inf = Inflater {
            src,
            s,
            seg: seg.clone(),
            seg_idx: idx,
            in_limit: 0,
            pos: 0,
            bitbuf: 0,
            bitcnt: 0,
            state: State::Header,
            final_block: false,
            fixed: false,
            stored_left: 0,
            lt: zeroed(LT_SIZE)?,
            dt: zeroed(DT_SIZE)?,
            pair: false,
            made: 0,
            max_seg: usize::MAX,
            blocks_done: 0,
        };
        inf.seek(seg, idx, bit)?;
        Ok(inf)
    }

    /// Reposition at `bit`, which lies in `seg` (number `idx`).
    pub fn seek(&mut self, seg: Arc<Seg>, idx: usize, bit: u64) -> Result<(), Error> {
        self.in_limit = seg.fast_limit;
        self.seg = seg;
        self.seg_idx = idx;
        self.pos = ((bit / 8) % self.s as u64) as usize;
        self.bitbuf = 0;
        self.bitcnt = 0;
        self.state = State::Header;
        self.final_block = false;
        self.blocks_done = 0;
        let skip = (bit & 7) as u32;
        if skip != 0 {
            self.need(8)?;
            self.take(skip);
        }
        Ok(())
    }

    #[inline]
    pub fn bitpos(&self) -> u64 {
        ((self.seg_idx as u64 * self.s as u64) + self.pos as u64) * 8 - self.bitcnt as u64
    }
    #[inline]
    pub fn at_boundary(&self) -> bool {
        self.state == State::Header && !self.final_block
    }
    #[inline]
    pub fn is_done(&self) -> bool {
        self.state == State::Done || (self.state == State::Header && self.final_block)
    }
    #[inline]
    pub fn seg_idx(&self) -> usize {
        self.seg_idx
    }

    /// After the last block: the four bytes that follow it, which in a zlib
    /// stream are the Adler-32 of everything it inflates to (high byte
    /// first). They start at the next whole byte and may lie in the next
    /// segment. None if the stream ends before them.
    pub fn trailer(&mut self) -> Option<u32> {
        debug_assert!(self.is_done());
        let pad = self.bitcnt & 7;
        self.take(pad);
        let mut sum = 0u32;
        for _ in 0..4 {
            self.need(8).ok()?;
            sum = (sum << 8) | self.take(8);
            if self.overrun() {
                return None;
            }
        }
        Some(sum)
    }

    /// More bits have been used than the stream holds.
    #[inline]
    fn overrun(&self) -> bool {
        (self.pos * 8).saturating_sub(self.bitcnt as usize) > self.seg.stream_end.saturating_mul(8)
    }

    /// The stream ends within the next few bytes: an error here most likely
    /// comes from decoding what lies past its end.
    #[inline]
    fn near_end(&self) -> bool {
        self.seg.stream_end != usize::MAX
            && (self.pos * 8).saturating_sub(self.bitcnt as usize) + 64 > self.seg.stream_end * 8
    }

    #[inline]
    fn bad(&self) -> Error {
        if self.near_end() {
            Error::Truncated
        } else {
            Error::Corrupt
        }
    }

    /// Called when `pos` has reached `in_limit`: step to the next segment if
    /// this one is used up, and report a stream that has run out. Afterwards
    /// `pos` may still be at or past `in_limit`, close to the stream's end.
    #[cold]
    #[inline(never)]
    fn input_boundary(&mut self) -> Result<(), Error> {
        if !self.seg.last && self.pos >= self.s {
            if self.seg_idx >= self.max_seg {
                return Err(Error::Limit);
            }
            let next = self.src.get(self.seg_idx + 1)?;
            self.seg_idx += 1;
            self.pos -= self.s;
            self.in_limit = next.fast_limit;
            self.seg = next;
        }
        if self.overrun() {
            return Err(Error::Truncated);
        }
        Ok(())
    }

    #[inline(always)]
    fn need(&mut self, n: u32) -> Result<(), Error> {
        if self.bitcnt < n {
            if self.pos >= self.in_limit {
                self.input_boundary()?;
            }
            // SAFETY: a segment's buffer is its size `s` plus PAD (64) bytes.
            // `pos` is below `s` here (input_boundary steps to the next
            // segment otherwise), or, in the last segment, no more than 8
            // bytes past the end of the stream (it reports an overrun
            // otherwise), and the stream ends within `s`: 8 bytes are there.
            unsafe {
                self.bitbuf |= rd64(self.seg.data.as_ptr().add(self.pos)) << self.bitcnt;
            }
            self.pos += ((63 - self.bitcnt) >> 3) as usize;
            self.bitcnt |= 56;
        }
        Ok(())
    }
    #[inline(always)]
    fn take(&mut self, n: u32) -> u32 {
        let v = (self.bitbuf & ((1u64 << n) - 1)) as u32;
        self.bitbuf >>= n;
        self.bitcnt -= n;
        v
    }

    /// Read a block header. The decoder must be at a block boundary.
    pub fn read_header(&mut self, strict: bool) -> Result<(), Error> {
        self.need(3)?;
        self.final_block = self.take(1) != 0;
        match self.take(2) {
            0 => {
                let drop = self.bitcnt & 7;
                self.take(drop);
                self.need(32)?;
                let len = self.take(16);
                let nlen = self.take(16);
                if len != (!nlen & 0xffff) {
                    return Err(Error::Corrupt);
                }
                self.stored_left = len as usize;
                self.state = State::Stored;
            }
            1 => {
                self.fixed = true;
                self.pair = false;
                self.state = State::Huff;
            }
            2 => {
                self.need(14)?;
                let hlit = self.take(5) as usize + 257;
                let hdist = self.take(5) as usize + 1;
                let hclen = self.take(4) as usize + 4;
                if hlit > 286 || hdist > 30 {
                    return Err(Error::Corrupt);
                }
                let mut pre = [0u8; 19];
                for &o in PRE_ORDER.iter().take(hclen) {
                    self.need(3)?;
                    pre[o] = self.take(3) as u8;
                }
                // The code-length code: at most 7 bits, must be complete.
                let mut pt = [0u16; 128];
                {
                    let mut count = [0u32; 8];
                    for &l in &pre {
                        count[l as usize] += 1;
                    }
                    count[0] = 0;
                    let mut left = 1i32;
                    for c in count.iter().skip(1) {
                        left = (left << 1) - *c as i32;
                        if left < 0 {
                            return Err(Error::Corrupt);
                        }
                    }
                    if left != 0 {
                        return Err(Error::Corrupt);
                    }
                    let mut next = [0u32; 8];
                    let mut code = 0u32;
                    for l in 1..8 {
                        code = (code + count[l - 1]) << 1;
                        next[l] = code;
                    }
                    for (sym, &l) in pre.iter().enumerate() {
                        if l == 0 {
                            continue;
                        }
                        let l = l as u32;
                        let c = next[l as usize];
                        next[l as usize] += 1;
                        let r = (c.reverse_bits() >> (32 - l)) as usize;
                        let mut i = r;
                        while i < 128 {
                            pt[i] = ((l as u16) << 8) | sym as u16;
                            i += 1 << l;
                        }
                    }
                }
                let n = hlit + hdist;
                let mut lens = [0u8; 320];
                let mut i = 0;
                while i < n {
                    self.need(14)?;
                    let e = pt[(self.bitbuf & 127) as usize];
                    if e == 0 {
                        return Err(Error::Corrupt);
                    }
                    self.take((e >> 8) as u32);
                    let sym = (e & 0xff) as usize;
                    if sym < 16 {
                        lens[i] = sym as u8;
                        i += 1;
                    } else {
                        let (rep, val) = match sym {
                            16 => {
                                if i == 0 {
                                    return Err(Error::Corrupt);
                                }
                                (3 + self.take(2) as usize, lens[i - 1])
                            }
                            17 => (3 + self.take(3) as usize, 0),
                            _ => (11 + self.take(7) as usize, 0),
                        };
                        if i + rep > n {
                            return Err(Error::Corrupt);
                        }
                        for l in &mut lens[i..i + rep] {
                            *l = val;
                        }
                        i += rep;
                    }
                }
                if lens[256] == 0 {
                    return Err(Error::Corrupt);
                }
                if !build_table(&lens[..hlit], &mut self.lt, LTB, false, strict)
                    || !build_table(&lens[hlit..n], &mut self.dt, DTB, true, strict)
                {
                    return Err(Error::Corrupt);
                }
                // After a long block another one is expected.
                self.pair = pairs_pay(&lens[..256]);
                if self.pair && self.made >= LONG_BLOCK {
                    self.pair = false;
                    pair_literals(&mut self.lt);
                }
                self.made = 0;
                self.fixed = false;
                self.state = State::Huff;
            }
            _ => return Err(Error::Corrupt),
        }
        Ok(())
    }

    /// Decode until a block boundary at or past `stop_bit`, until `out.pos`
    /// reaches `out_limit`, or to the end of the stream.
    pub fn run<T: Sym>(&mut self, out: &mut OutBuf<T>, stop_bit: u64, out_limit: usize) -> Result<Stop, Error> {
        let out_limit = out_limit.min(out.buf.len().saturating_sub(OUT_SLACK));
        loop {
            match self.state {
                State::Header => {
                    if self.final_block {
                        self.state = State::Done;
                        continue;
                    }
                    if self.bitpos() >= stop_bit {
                        return Ok(Stop::Boundary);
                    }
                    if let Err(e) = self.read_header(false) {
                        return Err(if e == Error::Corrupt { self.bad() } else { e });
                    }
                    if self.overrun() {
                        return Err(Error::Truncated);
                    }
                }
                State::Stored => {
                    if !self.run_stored(out, out_limit)? {
                        return Ok(Stop::OutFull);
                    }
                    self.state = State::Header;
                    self.blocks_done += 1;
                }
                State::Huff => {
                    let from = out.pos;
                    let limit = if self.pair { out_limit.min(from + LONG_BLOCK - self.made) } else { out_limit };
                    let stop = self.run_huff(out, limit)?;
                    self.made += out.pos - from;
                    match stop {
                        HuffStop::Eob => {
                            self.state = State::Header;
                            self.blocks_done += 1;
                        }
                        HuffStop::OutFull => {
                            if self.pair && self.made >= LONG_BLOCK {
                                self.pair = false;
                                pair_literals(&mut self.lt);
                            }
                            if out.pos >= out_limit {
                                return Ok(Stop::OutFull);
                            }
                        }
                    }
                }
                State::Done => {
                    if self.overrun() {
                        return Err(Error::Truncated);
                    }
                    return Ok(Stop::Done);
                }
            }
        }
    }

    /// Returns true when the stored block is finished, false on a full output.
    fn run_stored<T: Sym>(&mut self, out: &mut OutBuf<T>, out_limit: usize) -> Result<bool, Error> {
        let optr = out.buf.as_mut_ptr();
        // Whole bytes still sitting in the bit buffer come first.
        while self.stored_left > 0 && self.bitcnt >= 8 {
            if out.pos >= out_limit {
                return Ok(false);
            }
            let b = self.bitbuf as u8;
            self.bitbuf >>= 8;
            self.bitcnt -= 8;
            if self.overrun() {
                return Err(Error::Truncated);
            }
            // SAFETY: `out.pos < out_limit`, which `run` keeps inside the buffer.
            unsafe { *optr.add(out.pos) = T::lit(b) };
            out.pos += 1;
            self.stored_left -= 1;
        }
        if self.stored_left == 0 {
            return Ok(true);
        }
        self.bitbuf = 0;
        self.bitcnt = 0;
        while self.stored_left > 0 {
            if out.pos >= out_limit {
                return Ok(false);
            }
            let end = if self.seg.last { self.seg.valid } else { self.s };
            if self.pos >= end {
                if self.seg.last {
                    return Err(Error::Truncated);
                }
                if self.seg_idx >= self.max_seg {
                    return Err(Error::Limit);
                }
                let next = self.src.get(self.seg_idx + 1)?;
                self.seg_idx += 1;
                self.pos -= self.s;
                self.in_limit = next.fast_limit;
                self.seg = next;
                continue;
            }
            let n = self.stored_left.min(end - self.pos).min(out_limit - out.pos);
            // SAFETY: `n` bytes are left in the segment's payload from `pos`
            // (`pos < end`), and `n` symbols of room in the output below `out_limit`.
            unsafe { T::copy_bytes(optr.add(out.pos), self.seg.data.as_ptr().add(self.pos), n) };
            out.pos += n;
            self.pos += n;
            self.stored_left -= n;
        }
        Ok(true)
    }

    fn run_huff<T: Sym>(&mut self, out: &mut OutBuf<T>, out_limit: usize) -> Result<HuffStop, Error> {
        let (lt, dt) = if self.fixed {
            let f = fixed_tables();
            (f.lt.as_ptr(), f.dt.as_ptr())
        } else {
            (self.lt.as_ptr(), self.dt.as_ptr())
        };
        let mut bitbuf = self.bitbuf;
        let mut bitcnt = self.bitcnt;
        let mut pos = self.pos;
        let mut base = self.seg.data.as_ptr();
        let mut in_limit = self.in_limit;
        let optr = out.buf.as_mut_ptr();
        let mut op = out.pos;
        let valid_start = out.valid_start;
        let mut mb = out.marker_bound;
        macro_rules! refill {
            () => {
                bitbuf |= rd64(base.add(pos)) << bitcnt;
                pos += ((63 - bitcnt) >> 3) as usize;
                bitcnt |= 56;
            };
        }
        macro_rules! consume {
            ($e:expr) => {
                bitbuf >>= ($e & 0xff);
                bitcnt -= $e & 0xff;
            };
        }
        macro_rules! look {
            () => {
                *lt.add((bitbuf & LMASK) as usize)
            };
        }
        macro_rules! literals {
            ($e:expr) => {
                consume!($e);
                T::put_lits(optr.add(op), $e);
                op += ($e >> 29 & 3) as usize;
            };
        }
        // SAFETY, for the whole loop:
        // Input. A refill reads 8 bytes at `pos`. The first of a turn comes
        // right after the check `pos < in_limit`, and `in_limit` is at most
        // the segment size `s`; the second comes with `pos` at most 7 further
        // on. The segment's buffer is `s + PAD` (64) bytes long.
        // Bits. A turn starts with 56 at least. Four looks into the main table
        // take 11 each at most; the look for the turn after comes before its
        // refill, with 12 left. A length takes at most 20 after three looks,
        // a distance 28 of the 56 after the second refill.
        // Tables. Every index into `lt` and `dt` is masked to the main table,
        // or is a sub-table's start plus an index masked to that sub-table's
        // size, which build_table laid out inside the table.
        // Output. A turn starts with `op < out_limit`, writes at most eight
        // literals and then one match of at most 258 symbols, which may run
        // 15 symbols over: under 400 (OUT_SLACK) past `out_limit`, and `run`
        // keeps `out_limit` that far from the end of the buffer. A match
        // never reaches back before `valid_start` (checked before the copy).
        let res = unsafe {
            'stop: loop {
                if op >= out_limit {
                    break Ok(HuffStop::OutFull);
                }
                if pos >= in_limit {
                    self.pos = pos;
                    self.bitbuf = bitbuf;
                    self.bitcnt = bitcnt;
                    if let Err(e) = self.input_boundary() {
                        break Err(e);
                    }
                    if self.pos >= self.in_limit {
                        // Close to the end of the stream: go one symbol at a
                        // time, so that nothing past the end is taken for data.
                        out.pos = op;
                        out.marker_bound = mb;
                        let r = self.run_huff_careful(out, out_limit, lt, dt);
                        op = out.pos;
                        mb = out.marker_bound;
                        pos = self.pos;
                        bitbuf = self.bitbuf;
                        bitcnt = self.bitcnt;
                        match r {
                            Ok(Some(stop)) => break Ok(stop),
                            Ok(None) => {}
                            Err(e) => break Err(e),
                        }
                    }
                    pos = self.pos;
                    bitbuf = self.bitbuf;
                    bitcnt = self.bitcnt;
                    base = self.seg.data.as_ptr();
                    in_limit = self.in_limit;
                    continue;
                }
                refill!();
                let mut e = look!();
                // Turn after turn, with `e` looked up before the refill: its
                // bits are there already, and nothing then waits for the rest.
                loop {
                    'one: {
                        if e & F_LIT != 0 {
                            literals!(e);
                            e = look!();
                            if e & F_LIT != 0 {
                                literals!(e);
                                e = look!();
                                if e & F_LIT != 0 {
                                    literals!(e);
                                    e = look!();
                                    if e & F_LIT != 0 {
                                        literals!(e);
                                        break 'one;
                                    }
                                }
                            }
                        }
                        if e & F_EXC != 0 {
                            if e & F_SUB != 0 {
                                bitbuf >>= LTB;
                                bitcnt -= LTB;
                                let idx = (e >> 16) as usize + (bitbuf & ((1u64 << ((e >> 8) & 0xf)) - 1)) as usize;
                                e = *lt.add(idx);
                                if e & F_LIT != 0 {
                                    literals!(e);
                                    // (Too few bits may be left for a look.)
                                    continue 'stop;
                                }
                                if e & F_EXC != 0 {
                                    if e & F_EOB != 0 {
                                        consume!(e);
                                        break 'stop Ok(HuffStop::Eob);
                                    }
                                    break 'stop Err(Error::Corrupt);
                                }
                            } else if e & F_EOB != 0 {
                                consume!(e);
                                break 'stop Ok(HuffStop::Eob);
                            } else {
                                break 'stop Err(Error::Corrupt);
                            }
                        }
                        let saved = bitbuf;
                        consume!(e);
                        let len = (e >> 16) as usize + ((saved & ((1u64 << (e & 0xff)) - 1)) >> ((e >> 8) & 0xff)) as usize;
                        refill!();
                        let mut d = *dt.add((bitbuf & DMASK) as usize);
                        if d & F_EXC != 0 {
                            if d & F_SUB == 0 {
                                break 'stop Err(Error::Corrupt);
                            }
                            bitbuf >>= DTB;
                            bitcnt -= DTB;
                            let idx = (d >> 16) as usize + (bitbuf & ((1u64 << ((d >> 8) & 0xf)) - 1)) as usize;
                            d = *dt.add(idx);
                            if d & F_EXC != 0 {
                                break 'stop Err(Error::Corrupt);
                            }
                        }
                        let saved = bitbuf;
                        consume!(d);
                        let dist = (d >> 16) as usize + ((saved & ((1u64 << (d & 0xff)) - 1)) >> ((d >> 8) & 0xff)) as usize;
                        if dist > op - valid_start {
                            break 'stop Err(Error::Corrupt);
                        }
                        T::copy_match(optr, op, dist, len, &mut mb);
                        op += len;
                    }
                    e = look!();
                    if op >= out_limit || pos >= in_limit {
                        break;
                    }
                    refill!();
                }
            }
        };
        self.bitbuf = bitbuf;
        self.bitcnt = bitcnt;
        self.pos = pos;
        out.pos = op;
        out.marker_bound = mb;
        res
    }
}

impl Inflater {
    /// The same decoding as the loop in `run_huff`, one symbol at a time, and
    /// each symbol is only kept if all its bits lie inside the stream. Returns
    /// `None` when there is room again for the fast loop.
    ///
    /// # Safety
    /// `lt` and `dt` are the current block's tables. (The reads and writes
    /// then stay in bounds for the reasons given in `run_huff`: `pos` is
    /// checked by input_boundary before every read, table indices are
    /// masked, and one symbol is written per turn below `out_limit`.)
    unsafe fn run_huff_careful<T: Sym>(
        &mut self, out: &mut OutBuf<T>, out_limit: usize, lt: *const u32, dt: *const u32,
    ) -> Result<Option<HuffStop>, Error> {
        let optr = out.buf.as_mut_ptr();
        loop {
            if out.pos >= out_limit {
                return Ok(Some(HuffStop::OutFull));
            }
            if self.pos >= self.in_limit {
                self.input_boundary()?;
            }
            if self.pos < self.in_limit {
                return Ok(None);
            }
            // 48 bits are enough for any one symbol: 15 + 5 for a length,
            // 15 + 13 for a distance.
            if self.bitcnt < 48 {
                self.bitbuf |= rd64(self.seg.data.as_ptr().add(self.pos)) << self.bitcnt;
                self.pos += ((63 - self.bitcnt) >> 3) as usize;
                self.bitcnt |= 56;
            }
            let mut e = *lt.add((self.bitbuf & LMASK) as usize);
            if e & (F_LIT | F_EXC | F_SUB) == F_EXC | F_SUB {
                self.bitbuf >>= LTB;
                self.bitcnt -= LTB;
                let idx = (e >> 16) as usize + (self.bitbuf & ((1u64 << ((e >> 8) & 0xf)) - 1)) as usize;
                e = *lt.add(idx);
            }
            if e & F_LIT != 0 {
                // (The first of two alone: the second may lie past the end.)
                self.bitbuf >>= e >> 24 & 31;
                self.bitcnt -= e >> 24 & 31;
                if self.overrun() {
                    return Err(Error::Truncated);
                }
                *optr.add(out.pos) = T::lit((e >> 8) as u8);
                out.pos += 1;
                continue;
            }
            if e & F_EXC != 0 {
                if e & F_EOB == 0 {
                    return Err(self.bad());
                }
                self.bitbuf >>= e & 0xff;
                self.bitcnt -= e & 0xff;
                if self.overrun() {
                    return Err(Error::Truncated);
                }
                return Ok(Some(HuffStop::Eob));
            }
            let saved = self.bitbuf;
            self.bitbuf >>= e & 0xff;
            self.bitcnt -= e & 0xff;
            let len = (e >> 16) as usize + ((saved & ((1u64 << (e & 0xff)) - 1)) >> ((e >> 8) & 0xff)) as usize;
            let mut d = *dt.add((self.bitbuf & DMASK) as usize);
            if d & F_EXC != 0 {
                if d & F_SUB == 0 {
                    return Err(self.bad());
                }
                self.bitbuf >>= DTB;
                self.bitcnt -= DTB;
                let idx = (d >> 16) as usize + (self.bitbuf & ((1u64 << ((d >> 8) & 0xf)) - 1)) as usize;
                d = *dt.add(idx);
                if d & F_EXC != 0 {
                    return Err(self.bad());
                }
            }
            let saved = self.bitbuf;
            self.bitbuf >>= d & 0xff;
            self.bitcnt -= d & 0xff;
            let dist = (d >> 16) as usize + ((saved & ((1u64 << (d & 0xff)) - 1)) >> ((d >> 8) & 0xff)) as usize;
            if self.overrun() {
                return Err(Error::Truncated);
            }
            if dist > out.pos - out.valid_start {
                return Err(Error::Corrupt);
            }
            T::copy_match(optr, out.pos, dist, len, &mut out.marker_bound);
            out.pos += len;
        }
    }
}

// ---------------------------------------------------------------------------
// Finding a place to start in the middle of a stream
// ---------------------------------------------------------------------------

fn kraft4() -> &'static [u16; 4096] {
    static T: OnceLock<Box<[u16; 4096]>> = OnceLock::new();
    T.get_or_init(|| {
        let w = [0u16, 64, 32, 16, 8, 4, 2, 1];
        let mut t = Box::new([0u16; 4096]);
        for (i, v) in t.iter_mut().enumerate() {
            *v = w[i & 7] + w[(i >> 3) & 7] + w[(i >> 6) & 7] + w[(i >> 9) & 7];
        }
        t
    })
}

/// First bit offset in `[from, to)` of `seg` (bits from the segment's start)
/// that looks like the header of a non-final dynamic-Huffman block: the block
/// type, the code counts and a complete code-length code all check out. Most
/// hits are real, but only decoding on from there can confirm one.
pub fn find_candidate(seg: &Seg, from: u64, to: u64) -> Option<u64> {
    let k4 = kraft4();
    let data = seg.data.as_ptr();
    let limit_byte = seg.data.len() - 16;
    let mut bit = from;
    while bit < to {
        let p = (bit >> 3) as usize;
        if p >= limit_byte {
            return None;
        }
        // SAFETY: `p + 16 <= seg.data.len()` (checked just above).
        let (w0, w1, w2) = unsafe { (rd64(data.add(p)), rd64(data.add(p + 2)), rd64(data.add(p + 8))) };
        let mut i = (bit & 7) as u32;
        while i < 8 {
            let h = w0 >> i;
            // BFINAL = 0, BTYPE = 2, HLIT <= 29, HDIST <= 29
            if h & 7 == 4 && (h >> 3) & 31 <= 29 && (h >> 8) & 31 <= 29 {
                let n = ((h >> 13) & 15) as u32 + 4;
                let a = w1 >> (i + 1);
                let b = w2 >> (i + 1);
                let lo = if n >= 16 { a & 0xffff_ffff_ffff } else { a & ((1u64 << (3 * n)) - 1) };
                let hi = if n > 16 { b & ((1u64 << (3 * (n - 16))) - 1) } else { 0 };
                let sum = k4[(lo & 4095) as usize]
                    + k4[((lo >> 12) & 4095) as usize]
                    + k4[((lo >> 24) & 4095) as usize]
                    + k4[((lo >> 36) & 4095) as usize]
                    + k4[(hi & 4095) as usize];
                if sum == 128 {
                    let found = (p as u64) * 8 + i as u64;
                    if found >= to {
                        return None;
                    }
                    return Some(found);
                }
            }
            i += 1;
        }
        bit = (p as u64 + 1) * 8;
    }
    None
}

/// Check the two-byte zlib header; the deflate data starts at bit 16.
pub fn check_zlib_header(b0: u8, b1: u8) -> Result<(), Error> {
    if b0 & 15 != 8 || (b0 >> 4) > 7 || (((b0 as u32) << 8) | b1 as u32) % 31 != 0 || b1 & 0x20 != 0 {
        return Err(Error::Corrupt);
    }
    Ok(())
}
