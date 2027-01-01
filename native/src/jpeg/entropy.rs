//! Huffman coding of quantised blocks: to bytes, only counted, or counted and
//! kept to be written once the tables are there; and the tables that suit a set
//! of counts best.

use super::dct::ZIGZAG;

/// The codes of one Huffman table, by symbol: the code from bit 8 on, its size
/// below. Size 0: the symbol has no code.
pub struct Codes {
    of: [u32; 256],
    /// A symbol of AC with the raw bits that follow it, for up to 15 zeros and then a
    /// coefficient from -63 to 64 (`place`): the bits of both from bit 8 on, at most 23, and
    /// how many below. 0: no code. So nearly every coefficient is one look here.
    near: [u32; NEAR],
}

/// The places there are, 128 for each number of zeros.
const NEAR: usize = 16 * 128;

/// Where in `Codes::near` the coefficient `v` after `run` zeros is; None if it is not.
#[inline(always)]
fn place(run: u32, v: i32) -> Option<usize> {
    let v = (v + 63) as u32;
    // (Under 128 is no bit from the seventh on, and under 16 none from the fourth.)
    ((v | run << 3) < 128).then_some((run << 7 | v) as usize)
}

/// Coefficients that are 0 are not looked up, but their places are there: after no zeros
/// is the end of the block, after 15 a run of sixteen.
const END: usize = 63;
const SIXTEEN: usize = 15 * 128 + 63;

impl Codes {
    /// From a table as DHT stores it: 16 counts, then the symbols (272 bytes
    /// in all). None if the counts do not describe a prefix code.
    pub fn new(table: &[u8]) -> Option<Codes> {
        let mut c = Codes { of: [0; 256], near: [0; NEAR] };
        let (mut code, mut k) = (0u32, 0usize);
        for len in 1..=16u32 {
            for _ in 0..table[len as usize - 1] {
                if k >= 256 || code >= (1 << len) {
                    return None;
                }
                let symbol = table[16 + k] as usize;
                c.of[symbol] = code << 8 | len;
                let (run, nbits) = (symbol as u32 >> 4, symbol as u32 & 15);
                if (1..=6).contains(&nbits) {
                    // (Those below 0 are written as their bits turned over.)
                    for bits in 0..1i32 << nbits {
                        let v = if bits >> (nbits - 1) != 0 { bits } else { bits + 1 - (1 << nbits) };
                        c.near[place(run, v).expect("it is near")] = (code << nbits | bits as u32) << 8 | (len + nbits);
                    }
                }
                match (nbits, run) {
                    // (64, the only one of seven bits.)
                    (7, _) => c.near[place(run, 64).expect("it is near")] = (code << 7 | 64) << 8 | (len + 7),
                    (0, 0) => c.near[END] = code << 8 | len,
                    (0, 15) => c.near[SIXTEEN] = code << 8 | len,
                    _ => {}
                }
                code += 1;
                k += 1;
            }
            code <<= 1;
        }
        Some(c)
    }

    /// The bits that the code of `symbol` takes.
    #[cfg(test)]
    pub fn size(&self, symbol: usize) -> u32 {
        self.of[symbol] & 255
    }
}

pub trait Sink {
    /// What it notes of a block while that is coded: by itself, so that it stays in
    /// registers whatever is written elsewhere.
    type Block;
    /// Whether it wants a coefficient by its `place` where there is one; else every one
    /// comes as a `symbol`.
    const PLACES: bool = true;
    /// A block whose first symbol is from table `t` (0 luma, 2 chroma), the others from
    /// the one after it.
    fn begin(&mut self, t: usize) -> Self::Block;
    /// Its next symbol, from table `t` (0 DC luma, 1 AC luma, 2 DC chroma, 3 AC chroma),
    /// followed by `nbits` raw bits: at most 15, and the low four bits of `symbol`.
    fn symbol(&mut self, block: &mut Self::Block, t: usize, symbol: usize, bits: u32, nbits: u32);
    /// A coefficient or a mark by its `place` in `Codes::near`, from the AC table `t`; the
    /// second in a row, or the last, is followed by `store`.
    fn near(&mut self, block: &mut Self::Block, t: usize, place: usize);
    /// Put away what `near` was given.
    #[inline(always)]
    fn store(&mut self, _block: &mut Self::Block) {}
    fn end(&mut self, block: Self::Block);
    fn restart(&mut self, number: u32);
    fn finish(&mut self);
    /// False once the output buffer can't be sure to hold another MCU of `blocks` blocks.
    fn room(&mut self, blocks: usize) -> bool;
}

/// The most a block can take in the output: it is at most 68 symbols (one for
/// DC, 63 coefficients, three runs of sixteen zeros, an end mark; never all at
/// once), and a symbol is at most 32 bits, each byte of which may need a zero
/// stuffed after it.
const BLOCK_BYTES: usize = 68 * 8;
/// The blocks of an MCU, at most.
const MOST_BLOCKS: usize = 12;

/// Room kept for a restart marker or the end of the strip: the last byte, its
/// stuffed zero, and the marker's two; and a few to spare.
const SPARE: usize = 32;

/// The bits wait in so many bytes, up to half of them full when a block begins.
const WAITING: usize = 8192;

/// Writes the entropy-coded bytes.
///
/// In two steps: the bits go to `waiting` eight bytes at a time whatever is in them,
/// so that nothing has to be decided for a symbol; and from there to `out`, with the
/// zero that JPEG wants after every byte of 0xFF (one in 256 or so).
///
/// What keeps this in bounds: `room` is asked before every MCU and answers
/// true only when the MCU's blocks (BLOCK_BYTES each, half of that before the
/// zeros) and SPARE more bytes fit below `cap` behind twice what waits, and with
/// at most half of `waiting` full; between two such checks at most one MCU and then
/// one restart marker (or the end of the strip) are written.
pub struct Writer<'a> {
    codes: &'a [Codes; 4],
    out: *mut u8,
    pos: usize,
    cap: usize,
    waiting: [u8; WAITING],
    at: Bits,
}

/// How far a `Writer` is in the bits.
#[derive(Clone, Copy, Default)]
pub struct Bits {
    /// Whole bytes in `waiting`.
    held: usize,
    /// The bits, the last ones lowest; `bits` of them, fewer than 8, aren't among those bytes.
    acc: u64,
    bits: u32,
    /// Not zero once a symbol was asked for that its table has no code for.
    missing: u32,
}

/// (A call, so that asking for it is a branch that nobody has to wait for.)
#[cold]
#[inline(never)]
fn none() -> u32 {
    1
}

impl Bits {
    /// Append the low `size` bits of `code`, at most 32, to those in `waiting`.
    ///
    /// # Safety
    /// `waiting` must be writable for eight bytes behind the `held` ones.
    #[inline(always)]
    unsafe fn put(&mut self, waiting: *mut u8, code: u64, size: u32) {
        debug_assert!(size <= 32 && self.bits < 8);
        self.acc = (self.acc << size) | code;
        self.bits += size;
        self.store(waiting);
    }

    /// Append one of `Codes::near`, to be stored next or after another one.
    #[inline(always)]
    fn add(&mut self, of: u32) {
        if of == 0 {
            self.missing = none();
        }
        self.acc = (self.acc << (of & 63)) | (of >> 8) as u64;
        self.bits += of & 255;
    }

    /// Store what was appended.
    ///
    /// # Safety
    /// As `put`.
    #[inline(always)]
    unsafe fn store(&mut self, waiting: *mut u8) {
        debug_assert!(self.bits < 64 && self.held + 8 <= WAITING);
        // (With no bits at all what is stored is of no use, and doesn't count.)
        let bytes = self.acc.wrapping_shl(64 - self.bits).to_be_bytes();
        (waiting.add(self.held) as *mut [u8; 8]).write_unaligned(bytes);
        self.held += (self.bits / 8) as usize;
        self.bits %= 8;
    }

    /// Append a symbol of `codes` and `nbits` raw bits, at most 16.
    ///
    /// # Safety
    /// As `put`.
    #[inline(always)]
    unsafe fn symbol(&mut self, waiting: *mut u8, codes: &Codes, symbol: usize, bits: u32, nbits: u32) {
        let of = codes.of[symbol & 255];
        self.missing |= (of == 0) as u32;
        // A code is at most 16 bits long, and so are the raw bits.
        self.put(waiting, (((of >> 8) as u64) << nbits) | bits as u64, (of & 255) + nbits);
    }
}

impl<'a> Writer<'a> {
    /// # Safety
    /// `out` must be writable for `cap` bytes, and `cap` at least `Writer::LEAST`.
    pub unsafe fn new(codes: &'a [Codes; 4], out: *mut u8, cap: usize) -> Writer<'a> {
        Writer { codes, out, pos: 0, cap, waiting: [0; WAITING], at: Bits::default() }
    }

    /// Did the pixels need a symbol that the tables have no code for? Then
    /// what was written is not a JPEG scan (the symbol left no bits at all)
    /// and must not be used. Whether a table has every code a strip needs
    /// cannot be told from the table alone (an optimised table rightly lacks
    /// the symbols its own picture never uses), so it is noted as the symbols
    /// go by, without a branch, and asked once at the end.
    pub fn missing(&self) -> bool {
        self.at.missing != 0
    }

    /// The smallest buffer worth starting with.
    pub const LEAST: usize = 2 * SPARE;

    /// Bytes written so far (all of them after `finish`).
    pub fn written(&self) -> usize {
        self.pos
    }

    /// Write out the whole bytes that wait.
    fn drain(&mut self) {
        let held = std::mem::take(&mut self.at.held);
        let mut words = self.waiting[..held].chunks_exact(8);
        // SAFETY: each byte that waits becomes two at most; see the struct's note.
        unsafe {
            let mut to = self.out.add(self.pos);
            let one = |b: u8, to: &mut *mut u8| {
                (*to as *mut [u8; 2]).write_unaligned([b, 0]);
                *to = to.add(1 + (b == 0xFF) as usize);
            };
            for word in &mut words {
                let word: [u8; 8] = word.try_into().expect("eight bytes");
                let v = u64::from_ne_bytes(word);
                if (!v).wrapping_sub(0x0101_0101_0101_0101) & v & 0x8080_8080_8080_8080 != 0 {
                    // Among these is a byte of 0xFF (or it only looks so).
                    word.iter().for_each(|b| one(*b, &mut to));
                } else {
                    (to as *mut [u8; 8]).write_unaligned(word);
                    to = to.add(8);
                }
            }
            words.remainder().iter().for_each(|b| one(*b, &mut to));
            self.pos = to.offset_from(self.out) as usize;
        }
    }

    /// Pad with 1-bits to a whole byte and write out what is waiting.
    fn align(&mut self) {
        let pad = (8 - self.at.bits) % 8;
        // SAFETY: a byte at most, where a block had room (see the struct's note).
        unsafe { self.at.put(self.waiting.as_mut_ptr(), (1u64 << pad) - 1, pad) };
        self.drain();
    }
}

impl Sink for Writer<'_> {
    type Block = Bits;

    #[inline(always)]
    fn begin(&mut self, _t: usize) -> Bits {
        self.at
    }
    #[inline(always)]
    fn symbol(&mut self, block: &mut Bits, t: usize, symbol: usize, bits: u32, nbits: u32) {
        // SAFETY: a block takes less than half of `waiting`, and `room` saw to it that
        // the other half is free (see the struct's note).
        unsafe { block.symbol(self.waiting.as_mut_ptr(), &self.codes[t], symbol, bits, nbits) }
    }
    #[inline(always)]
    fn near(&mut self, block: &mut Bits, t: usize, place: usize) {
        block.add(self.codes[t].near[place & (NEAR - 1)]);
    }
    #[inline(always)]
    fn store(&mut self, block: &mut Bits) {
        // SAFETY: as in `symbol`: two of `near` are no more than two symbols.
        unsafe { block.store(self.waiting.as_mut_ptr()) }
    }
    #[inline(always)]
    fn end(&mut self, block: Bits) {
        self.at = block;
    }
    fn restart(&mut self, number: u32) {
        self.align();
        // SAFETY: two bytes inside SPARE (see the struct's note).
        unsafe {
            *self.out.add(self.pos) = 0xFF;
            *self.out.add(self.pos + 1) = 0xD0 + (number % 8) as u8;
        }
        self.pos += 2;
    }
    fn finish(&mut self) {
        self.align();
    }
    #[inline(always)]
    fn room(&mut self, blocks: usize) -> bool {
        const { assert!(MOST_BLOCKS * BLOCK_BYTES / 2 + SPARE <= WAITING / 2) };
        assert!(blocks <= MOST_BLOCKS);
        let needs = blocks * BLOCK_BYTES + SPARE;
        if self.at.held > WAITING / 2 || self.cap - self.pos < 2 * self.at.held + needs {
            self.drain();
        }
        self.cap - self.pos >= needs
    }
}

/// Writes, and counts what is written: for whoever has tables and wants to know whether they are the best.
/// (To keep the symbols and write them then takes half as long again, and memory for them.)
pub struct Both<'a, 'b> {
    pub writer: Writer<'a>,
    pub counter: Counter<'b>,
}

impl Sink for Both<'_, '_> {
    type Block = Bits;

    #[inline(always)]
    fn begin(&mut self, t: usize) -> Bits {
        self.writer.begin(t)
    }
    #[inline(always)]
    fn symbol(&mut self, block: &mut Bits, t: usize, symbol: usize, bits: u32, nbits: u32) {
        self.counter.symbol(&mut (), t, symbol, bits, nbits);
        self.writer.symbol(block, t, symbol, bits, nbits);
    }
    #[inline(always)]
    fn near(&mut self, block: &mut Bits, t: usize, place: usize) {
        self.counter.near(&mut (), t, place);
        self.writer.near(block, t, place);
    }
    #[inline(always)]
    fn store(&mut self, block: &mut Bits) {
        self.writer.store(block);
    }
    #[inline(always)]
    fn end(&mut self, block: Bits) {
        self.writer.end(block);
    }
    fn restart(&mut self, number: u32) {
        self.writer.restart(number);
    }
    fn finish(&mut self) {
        self.writer.finish();
    }
    #[inline(always)]
    fn room(&mut self, blocks: usize) -> bool {
        self.writer.room(blocks)
    }
}

/// The symbol of each `place`.
static SYMBOL: [u8; NEAR] = {
    let mut t = [0; NEAR];
    let mut place = 0;
    while place < NEAR {
        t[place] = ((place / 128) << 4) as u8 | magnitude_of(place as i32 % 128 - 63).0 as u8;
        place += 1;
    }
    t
};

/// Counts the symbols instead: 4 x 256 counters. (Straight into them: an export asks for one
/// MCU row at a time, so what a call costs by itself, such as counters by `place` to be
/// cleared and added up, is more than a look at `SYMBOL` for each.)
pub struct Counter<'a> {
    freq: &'a mut [u64; 1024],
}

impl<'a> Counter<'a> {
    pub fn new(freq: &'a mut [u64; 1024]) -> Counter<'a> {
        Counter { freq }
    }
}

impl Sink for Counter<'_> {
    type Block = ();
    /// (Only the symbol is of use here: x86 has it sooner from the number itself, Arm from
    /// the place.)
    const PLACES: bool = FROM_TOP;

    #[inline(always)]
    fn begin(&mut self, _t: usize) {}
    #[inline(always)]
    fn symbol(&mut self, _block: &mut (), t: usize, symbol: usize, _bits: u32, _nbits: u32) {
        let f = &mut self.freq[(t & 3) * 256 + (symbol & 255)];
        *f = f.wrapping_add(1);
    }
    #[inline(always)]
    fn near(&mut self, block: &mut (), t: usize, place: usize) {
        self.symbol(block, t, SYMBOL[place & (NEAR - 1)] as usize, 0, 0);
    }
    #[inline(always)]
    fn end(&mut self, _block: ()) {}
    fn restart(&mut self, _number: u32) {}
    fn finish(&mut self) {}
    #[inline(always)]
    fn room(&mut self, _blocks: usize) -> bool {
        true
    }
}

/// Counts the symbols and keeps them, so that they can be written (`write_kept`)
/// without the pixels being looked at again.
///
/// Kept is, for each block, how many numbers it has and `t << 8`, and then these. The
/// first is the DC symbol << 8 and the low eight of its raw bits, and where it has more
/// than eight the others come after it. The rest are the `place`s of the others; and what
/// has none is `FAR` and the symbol, and its raw bits after it. A 0 between blocks is
/// a restart marker.
pub struct Keeper<'a> {
    counter: Counter<'a>,
    kept: &'a mut Vec<u16>,
    /// Whether so many bytes may be asked for.
    may: &'a dyn Fn(usize) -> bool,
}

/// A block that a `Keeper` keeps.
pub struct Kept {
    /// Where its first number goes, and how many there are so far.
    first: *mut u16,
    numbers: usize,
    t: usize,
}

const FAR: u16 = 1 << 15;

/// The most symbols a block has: one for DC, and one for each other coefficient or,
/// where some are zero, fewer of them with runs of sixteen zeros and an end mark.
const BLOCK_SYMBOLS: usize = 64;

/// The most numbers it takes: each symbol with more bits, and the first.
const BLOCK_KEPT: usize = 2 * BLOCK_SYMBOLS + 1;

impl<'a> Keeper<'a> {
    pub fn new(freq: &'a mut [u64; 1024], kept: &'a mut Vec<u16>, may: &'a dyn Fn(usize) -> bool) -> Keeper<'a> {
        kept.clear();
        Keeper { counter: Counter::new(freq), kept, may }
    }
}

impl Sink for Keeper<'_> {
    type Block = Kept;

    #[inline(always)]
    fn begin(&mut self, t: usize) -> Kept {
        // (`room` saw to it, before every MCU; it is asked all the same.)
        let free = self.kept.spare_capacity_mut();
        assert!(free.len() >= BLOCK_KEPT);
        Kept { first: free.as_mut_ptr().cast(), numbers: 1, t }
    }
    #[inline(always)]
    fn symbol(&mut self, block: &mut Kept, t: usize, symbol: usize, bits: u32, nbits: u32) {
        self.counter.symbol(&mut (), t, symbol, bits, nbits);
        debug_assert!(block.numbers + 2 <= BLOCK_KEPT);
        // SAFETY: `code_block` has no more symbols than BLOCK_SYMBOLS for a block, and for so
        // many `begin` found room behind `first`.
        unsafe {
            let to = block.first.add(block.numbers);
            if t & 1 == 0 {
                to.write(((symbol << 8) | (bits & 255) as usize) as u16);
                if nbits > 8 {
                    to.add(1).write((bits >> 8) as u16);
                }
                block.numbers += 1 + (nbits > 8) as usize;
            } else {
                to.write(FAR | symbol as u16);
                to.add(1).write(bits as u16);
                block.numbers += 2;
            }
        }
    }
    #[inline(always)]
    fn near(&mut self, block: &mut Kept, t: usize, place: usize) {
        self.counter.near(&mut (), t, place);
        debug_assert!(block.numbers < BLOCK_KEPT);
        // SAFETY: as in `symbol`.
        unsafe { block.first.add(block.numbers).write(place as u16) };
        block.numbers += 1;
    }
    #[inline(always)]
    fn end(&mut self, block: Kept) {
        // SAFETY: as in `symbol`; all of these are written now.
        unsafe {
            block.first.write((block.t << 8 | (block.numbers - 1)) as u16);
            self.kept.set_len(self.kept.len() + block.numbers);
        }
    }
    fn restart(&mut self, _number: u32) {
        self.kept.push(0);
    }
    fn finish(&mut self) {
        self.counter.finish();
    }
    #[inline(always)]
    fn room(&mut self, blocks: usize) -> bool {
        self.counter.room(blocks);
        // (One more: the restart marker that may come before the next time.)
        let more = blocks * BLOCK_KEPT + 1;
        self.kept.capacity() - self.kept.len() >= more || self.grow(more)
    }
}

impl Keeper<'_> {
    #[cold]
    fn grow(&mut self, more: usize) -> bool {
        let more = more.max(self.kept.len() / 2);
        // (The old room is there until all is in the new one.)
        (self.may)(2 * (self.kept.len() + more)) && self.kept.try_reserve_exact(more).is_ok()
    }
}

/// Write what a `Keeper` kept, with restart markers numbered from `marker` on.
/// False if the sink ran out of room.
#[inline(always)]
pub fn write_kept(sink: &mut Writer, mut kept: &[u16], mut marker: u32) -> bool {
    while let [of, others @ ..] = kept {
        let (mut block, after) = others.split_at((*of as usize & 255).min(others.len()));
        // (A block that a `Keeper` kept has as many symbols as another. Whatever the numbers
        // say, one is 23 bits at most, but for the first with its 31: 255 are under three blocks.)
        const { assert!(BLOCK_KEPT < 256 && 255 * 23 / 8 + 2 < 3 * BLOCK_BYTES / 2) };
        if !sink.room(if block.len() > BLOCK_SYMBOLS { 3 } else { 1 }) {
            return false;
        }
        if *of == 0 {
            sink.restart(marker);
            marker = marker.wrapping_add(1);
            kept = others;
            continue;
        }
        kept = after;
        let t = (of >> 8) as usize & 2;
        let (first, codes) = (&sink.codes[t], &sink.codes[t + 1]);
        // (A copy, which stays in registers while the bytes are written.)
        let (mut at, waiting) = (sink.at, sink.waiting.as_mut_ptr());
        let mut next = || {
            let (v, more) = block.split_first()?;
            block = more;
            Some(*v)
        };
        let v = next().unwrap_or(0);
        let nbits = (v >> 8) as u32 & 15;
        let more = if nbits > 8 { next().unwrap_or(0) } else { 0 };
        // SAFETY: as in `Writer::symbol`, here and below.
        unsafe { at.symbol(waiting, first, (v >> 8) as usize, (v & 255) as u32 | (more as u32) << 8 & ((1 << nbits) - 1), nbits) };
        loop {
            match block {
                [a, b, more @ ..] if (*a | *b) < NEAR as u16 => {
                    at.add(codes.near[*a as usize & (NEAR - 1)]);
                    at.add(codes.near[*b as usize & (NEAR - 1)]);
                    unsafe { at.store(waiting) };
                    block = more;
                }
                [far, bits, more @ ..] if *far & FAR != 0 => {
                    let nbits = *far as u32 & 15;
                    unsafe { at.symbol(waiting, codes, *far as usize & 255, *bits as u32 & ((1 << nbits) - 1), nbits) };
                    block = more;
                }
                [a, more @ ..] => {
                    at.add(codes.near[*a as usize & (NEAR - 1)]);
                    unsafe { at.store(waiting) };
                    block = more;
                }
                [] => break,
            }
        }
        sink.at = at;
    }
    sink.finish();
    true
}

/// Where each bit of a mask in natural order goes in zigzag order, eight at a time (a row of
/// the block; of the lower ones most have nothing, so little of this is ever read).
static ZIGZAG_BITS: [[u64; 256]; 8] = {
    let mut t = [[0u64; 256]; 8];
    let mut k = 0;
    while k < 64 {
        let (at, bit) = (ZIGZAG[k] / 8, ZIGZAG[k] % 8);
        let mut v = 0;
        while v < 256 {
            if v >> bit & 1 != 0 {
                t[at][v] |= 1 << k;
            }
            v += 1;
        }
        k += 1;
    }
    t
};

/// `used` (bit i: coefficient i in natural order) in zigzag order.
#[inline(always)]
fn in_zigzag(used: u64) -> u64 {
    let mut out = 0;
    for (i, of) in ZIGZAG_BITS.iter().enumerate() {
        out |= of[(used >> (8 * i)) as usize & 255];
    }
    out
}

/// `magnitude` of -128 to 127, by the low eight bits: how many bits, and from bit 8 on those.
static SMALL: [u16; 256] = {
    let mut t = [0; 256];
    let mut i = 0;
    while i < 256 {
        let (nbits, bits) = magnitude_of(i as u8 as i8 as i32);
        t[i] = (bits << 8 | nbits) as u16;
        i += 1;
    }
    t
};

/// How many bits `v` takes, and those bits (JPEG's way of writing a number).
/// `v` is within -65535..=65535, so at most 16 bits.
///
/// Nearly all are small. To find the highest bit takes a processor without `lzcnt`
/// longer than to look them up, some of them several times as long; `LZCNT` says
/// that the code is built for one that has it.
#[inline(always)]
fn magnitude<const LZCNT: bool>(v: i32) -> (u32, u32) {
    if LZCNT || (v + 128) as u32 > 255 {
        return magnitude_of(v);
    }
    let of = SMALL[(v & 255) as usize] as u32;
    (of & 255, of >> 8)
}

#[inline(always)]
const fn magnitude_of(v: i32) -> (u32, u32) {
    let nbits = 32 - v.unsigned_abs().leading_zeros();
    let bits = (if v < 0 { v - 1 } else { v }) as u32 & ((1u32 << nbits) - 1);
    (nbits, bits)
}

/// The coefficients of a block after the first that aren't zero, in zigzag order.
///
/// On Arm `lanes.rs` gives them so, and from the top bit down: there the first set bit is
/// one instruction to find. Elsewhere from the lowest bit up.
struct Order {
    mask: u64,
    /// The last one given.
    k: u32,
}

const FROM_TOP: bool = cfg!(target_arch = "aarch64");

impl Order {
    #[inline(always)]
    fn new(used: u64) -> Order {
        Order { mask: if FROM_TOP { used << 1 } else { in_zigzag(used) & !1 }, k: 0 }
    }

    /// The zeros before the next one, which becomes `k`. (There must be one.)
    #[inline(always)]
    fn next(&mut self) -> u32 {
        if FROM_TOP {
            let run = self.mask.leading_zeros();
            self.mask = self.mask << (run & 63) << 1;
            self.k += run + 1;
            return run;
        }
        let k = self.mask.trailing_zeros();
        self.mask &= self.mask - 1;
        let run = k - self.k - 1;
        self.k = k;
        run
    }
}

/// Entropy-code one block (natural order; the bits of `used`, as `Steps::blocks` gives them,
/// say which of its coefficients aren't zero) with tables `t` (DC) and `t + 1` (AC).
#[inline(always)]
pub fn code_block<S: Sink, const LZCNT: bool>(sink: &mut S, coef: &[i16; 64], used: u64, last_dc: &mut i32, t: usize) {
    let mut block = sink.begin(t);
    let dc = coef[0] as i32;
    // Real pictures stay within 11 bits here; the limit only keeps the
    // promise to the sink (15 raw bits at most) whatever the numbers.
    let (nbits, bits) = magnitude::<LZCNT>((dc - *last_dc).clamp(-32767, 32767));
    *last_dc = dc;
    sink.symbol(&mut block, t, nbits as usize, bits, nbits);

    let mut order = Order::new(used);
    let t = t + 1;
    macro_rules! one {
        () => {
            if order.mask == 0 {
                break;
            }
            let run = order.next();
            let v = coef[ZIGZAG[order.k as usize & 63]] as i32;
            match place(run, v) {
                Some(place) if S::PLACES => sink.near(&mut block, t, place),
                _ => far::<S, LZCNT>(sink, &mut block, t, run, v),
            }
        };
    }
    loop {
        one!();
        if FROM_TOP {
            one!();
        }
        sink.store(&mut block);
    }
    if order.k < 63 {
        sink.near(&mut block, t, END);
    }
    sink.store(&mut block);
    sink.end(block);
}

/// The coefficient `v` after `run` zeros, of which one or the other is large
/// (or neither, for a sink without `PLACES`).
#[inline(always)]
fn far<S: Sink, const LZCNT: bool>(sink: &mut S, block: &mut S::Block, t: usize, mut run: u32, v: i32) {
    sink.store(block);
    while run > 15 {
        sink.near(block, t, SIXTEEN);
        sink.store(block);
        run -= 16;
    }
    let (nbits, bits) = magnitude::<LZCNT>(v);
    sink.symbol(block, t, (((run << 4) | nbits) & 255) as usize, bits, nbits);
}

/// Build a Huffman table from symbol counts, the way libjpeg does
/// (jpeg_gen_optimal_table): no code longer than 16 bits, none all ones.
/// `table` receives 16 counts, then the symbols, zero padded. Returns the
/// number of symbols in the table.
pub fn optimal_table(counts: &[u64; 256], ensure: i32, table: &mut [u8; 272]) -> usize {
    let mut base = [0u64; 257];
    base[..256].copy_from_slice(counts);
    match ensure {
        1 => (0..12).for_each(|s| base[s] = base[s].max(1)),
        2 => {
            for run in 0..16 {
                for size in 1..11 {
                    let s = (run << 4) | size;
                    base[s] = base[s].max(1);
                }
            }
            base[0x00] = base[0x00].max(1);
            base[0xF0] = base[0xF0].max(1);
        }
        _ => {}
    }
    table.fill(0);
    if base.iter().all(|&v| v == 0) {
        return 0; // nothing was counted: a table with no codes
    }
    loop {
        let mut f = base;
        f[256] = 1; // a stand-in symbol that takes the all-ones code
        let mut codesize = [0usize; 257];
        let mut others = [usize::MAX; 257];
        loop {
            // The two least frequent, the later one on ties.
            let (mut c1, mut v) = (usize::MAX, u64::MAX);
            for i in 0..257 {
                if f[i] != 0 && f[i] <= v {
                    v = f[i];
                    c1 = i;
                }
            }
            let (mut c2, mut v) = (usize::MAX, u64::MAX);
            for i in 0..257 {
                if f[i] != 0 && f[i] <= v && i != c1 {
                    v = f[i];
                    c2 = i;
                }
            }
            if c2 == usize::MAX {
                break;
            }
            f[c1] = f[c1].saturating_add(f[c2]);
            f[c2] = 0;
            codesize[c1] += 1;
            while others[c1] != usize::MAX {
                c1 = others[c1];
                codesize[c1] += 1;
            }
            others[c1] = c2;
            codesize[c2] += 1;
            while others[c2] != usize::MAX {
                c2 = others[c2];
                codesize[c2] += 1;
            }
        }
        if codesize.iter().any(|&n| n > 32) {
            // Counts so lopsided that a code would pass 32 bits: flatten them a little.
            for v in base.iter_mut() {
                if *v > 0 {
                    *v = *v / 2 + *v % 2;
                }
            }
            continue;
        }
        let mut bits = [0i32; 33];
        for &n in codesize.iter() {
            if n > 0 {
                bits[n] += 1;
            }
        }
        // Shorten anything over 16 bits (JPEG standard, section K.2).
        for i in (17..=32).rev() {
            while bits[i] > 0 {
                let mut j = i - 2;
                while bits[j] == 0 {
                    j -= 1;
                }
                bits[i] -= 2;
                bits[i - 1] += 1;
                bits[j + 1] += 2;
                bits[j] -= 1;
            }
        }
        let mut i = 16;
        while bits[i] == 0 {
            i -= 1;
        }
        bits[i] -= 1; // the stand-in symbol goes
        for len in 1..=16 {
            table[len - 1] = bits[len] as u8;
        }
        let mut k = 0;
        for len in 1..=32 {
            for s in 0..256 {
                if codesize[s] == len {
                    table[16 + k] = s as u8;
                    k += 1;
                }
            }
        }
        return k;
    }
}
