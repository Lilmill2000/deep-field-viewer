//! Huffman coding of quantised blocks: to bytes, only counted, or counted and
//! kept to be written once the tables are there; and the tables that suit a set
//! of counts best.

use super::dct::ZIGZAG;

/// The codes of one Huffman table, by symbol: the code from bit 8 on, its size
/// below. Size 0: the symbol has no code.
pub struct Codes {
    of: [u32; 256],
    /// A symbol of AC with the raw bits that follow it, for up to 15 zeros and then a
    /// coefficient from -63 to 63 (`place`): the bits of both from bit 8 on, at most 22, and
    /// how many below. 0: no code. So nearly every coefficient is one look here.
    near: [u32; 16 * NEAR],
}

const NEAR: usize = 128;

/// Where in `Codes::near` the coefficient `v` after `run` zeros is; None if it is not.
#[inline(always)]
fn place(run: u32, v: i32) -> Option<usize> {
    let v = (v + 63) as u32;
    (run < 16 && v < NEAR as u32 - 1).then_some((run * NEAR as u32 + v) as usize)
}

impl Codes {
    /// From a table as DHT stores it: 16 counts, then the symbols (272 bytes
    /// in all). None if the counts do not describe a prefix code.
    pub fn new(table: &[u8]) -> Option<Codes> {
        let mut c = Codes { of: [0; 256], near: [0; 16 * NEAR] };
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
    /// A block whose first symbol is from table `t` (0 luma, 2 chroma), the others from
    /// the one after it.
    fn begin(&mut self, t: usize) -> Self::Block;
    /// Its next symbol, from table `t` (0 DC luma, 1 AC luma, 2 DC chroma, 3 AC chroma),
    /// followed by `nbits` raw bits: at most 15, and the low four bits of `symbol`.
    fn symbol(&mut self, block: &mut Self::Block, t: usize, symbol: usize, bits: u32, nbits: u32);
    /// The coefficients of a block after the first, with table `t`: `mask` says which aren't
    /// zero, in zigzag order (bit 0 is not set).
    #[inline(always)]
    fn others<const LZCNT: bool>(&mut self, block: &mut Self::Block, t: usize, coef: &[i16; 64], mut mask: u64) {
        let mut at = 1u32; // the next coefficient to code
        while mask != 0 {
            let k = mask.trailing_zeros();
            mask &= mask - 1;
            self.coefficient::<LZCNT>(block, t, k - at, coef[ZIGZAG[k as usize & 63]] as i32);
            at = k + 1;
        }
        if at < 64 {
            self.symbol(block, t, 0x00, 0, 0);
        }
    }
    /// One of them, after `run` zeros.
    #[inline(always)]
    fn coefficient<const LZCNT: bool>(&mut self, block: &mut Self::Block, t: usize, mut run: u32, v: i32) {
        while run > 15 {
            self.symbol(block, t, 0xF0, 0, 0);
            run -= 16;
        }
        let (nbits, bits) = magnitude::<LZCNT>(v);
        self.symbol(block, t, (((run << 4) | nbits) & 255) as usize, bits, nbits);
    }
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

    /// Append one of `Codes::near`, to be stored next.
    #[inline(always)]
    fn add(&mut self, of: u32) {
        self.missing |= (of == 0) as u32;
        self.acc = (self.acc << (of & 255)) | (of >> 8) as u64;
        self.bits += of & 255;
    }

    /// Store what was appended.
    ///
    /// # Safety
    /// As `put`.
    #[inline(always)]
    unsafe fn store(&mut self, waiting: *mut u8) {
        debug_assert!(self.bits < 40 && self.held + 8 <= WAITING);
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
    fn others<const LZCNT: bool>(&mut self, block: &mut Bits, t: usize, coef: &[i16; 64], mut mask: u64) {
        let near = &self.codes[t].near;
        let waiting = self.waiting.as_mut_ptr();
        let mut at = 1u32;
        while mask != 0 {
            let k = mask.trailing_zeros();
            mask &= mask - 1;
            let (run, v) = (k - at, coef[ZIGZAG[k as usize & 63]] as i32);
            at = k + 1;
            match place(run, v) {
                // SAFETY: as in `symbol`, which this stands for.
                Some(place) => unsafe {
                    block.add(near[place]);
                    block.store(waiting);
                },
                None => self.coefficient::<LZCNT>(block, t, run, v),
            }
        }
        if at < 64 {
            self.symbol(block, t, 0x00, 0, 0);
        }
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

/// Counts the symbols instead: 4 x 256 counters.
pub struct Counter<'a> {
    pub freq: &'a mut [u64; 1024],
}

impl Sink for Counter<'_> {
    type Block = ();

    #[inline(always)]
    fn begin(&mut self, _t: usize) {}
    #[inline(always)]
    fn symbol(&mut self, _block: &mut (), t: usize, symbol: usize, _bits: u32, _nbits: u32) {
        let f = &mut self.freq[(t & 3) * 256 + (symbol & 255)];
        *f = f.wrapping_add(1);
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
/// Kept is, for each block, how many symbols it has and `t << 8`, and then the
/// symbols: each is its number << 8 and the low eight of its raw bits, and where
/// it has more than eight the others come after it. A 0 between blocks is a
/// restart marker.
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
    symbols: usize,
    t: usize,
}

/// The most symbols a block has: one for DC, and one for each other coefficient or,
/// where some are zero, fewer of them with runs of sixteen zeros and an end mark.
const BLOCK_SYMBOLS: usize = 64;

/// The most numbers it takes: each symbol with more bits, and the first.
const BLOCK_KEPT: usize = 2 * BLOCK_SYMBOLS + 1;

impl<'a> Keeper<'a> {
    pub fn new(freq: &'a mut [u64; 1024], kept: &'a mut Vec<u16>, may: &'a dyn Fn(usize) -> bool) -> Keeper<'a> {
        kept.clear();
        Keeper { counter: Counter { freq }, kept, may }
    }
}

impl Sink for Keeper<'_> {
    type Block = Kept;

    #[inline(always)]
    fn begin(&mut self, t: usize) -> Kept {
        // (`room` saw to it, before every MCU; it is asked all the same.)
        let free = self.kept.spare_capacity_mut();
        assert!(free.len() >= BLOCK_KEPT);
        Kept { first: free.as_mut_ptr().cast(), numbers: 1, symbols: 0, t }
    }
    #[inline(always)]
    fn symbol(&mut self, block: &mut Kept, t: usize, symbol: usize, bits: u32, nbits: u32) {
        self.counter.symbol(&mut (), t, symbol, bits, nbits);
        debug_assert!(block.symbols < BLOCK_SYMBOLS);
        // SAFETY: `code_block` has no more symbols than that for a block, and for so many
        // `begin` found room behind `first`.
        unsafe {
            block.first.add(block.numbers).write(((symbol << 8) | (bits & 255) as usize) as u16);
            block.numbers += 1;
            if nbits > 8 {
                block.first.add(block.numbers).write((bits >> 8) as u16);
                block.numbers += 1;
            }
        }
        block.symbols += 1;
    }
    #[inline(always)]
    fn end(&mut self, block: Kept) {
        // SAFETY: as in `symbol`; all of these are written now.
        unsafe {
            block.first.write((block.t << 8 | block.symbols) as u16);
            self.kept.set_len(self.kept.len() + block.numbers);
        }
    }
    fn restart(&mut self, _number: u32) {
        self.kept.push(0);
    }
    fn finish(&mut self) {}
    #[inline(always)]
    fn room(&mut self, blocks: usize) -> bool {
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
pub fn write_kept(sink: &mut Writer, kept: &[u16], mut marker: u32) -> bool {
    let mut kept = kept.iter();
    while let Some(&of) = kept.next() {
        if !sink.room(1) {
            return false;
        }
        if of == 0 {
            sink.restart(marker);
            marker = marker.wrapping_add(1);
            continue;
        }
        let t = (of >> 8) as usize & 2;
        let (first, others) = (&sink.codes[t], &sink.codes[t + 1]);
        // (A copy, which stays in registers while the bytes are written.)
        let (mut at, waiting) = (sink.at, sink.waiting.as_mut_ptr());
        let mut codes = first;
        // (No more than a block can have, whatever is said.)
        for _ in 0..(of & 255).min(BLOCK_SYMBOLS as u16) {
            let Some(&v) = kept.next() else { break };
            let (symbol, mut bits) = ((v >> 8) as usize, (v & 255) as u32);
            let nbits = symbol as u32 & 15;
            if nbits > 8 {
                bits |= (*kept.next().unwrap_or(&0) as u32) << 8;
            }
            // SAFETY: as in `Writer::symbol`.
            unsafe { at.symbol(waiting, codes, symbol, bits, nbits) };
            codes = others;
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

/// Entropy-code one block (natural order; the bits of `used` say which of its
/// coefficients aren't zero) with tables `t` (DC) and `t + 1` (AC).
#[inline(always)]
pub fn code_block<S: Sink, const LZCNT: bool>(sink: &mut S, coef: &[i16; 64], used: u64, last_dc: &mut i32, t: usize) {
    let mut block = sink.begin(t);
    let dc = coef[0] as i32;
    // Real pictures stay within 11 bits here; the limit only keeps the
    // promise to the sink (15 raw bits at most) whatever the numbers.
    let (nbits, bits) = magnitude::<LZCNT>((dc - *last_dc).clamp(-32767, 32767));
    *last_dc = dc;
    sink.symbol(&mut block, t, nbits as usize, bits, nbits);

    sink.others::<LZCNT>(&mut block, t + 1, coef, in_zigzag(used) & !1);
    sink.end(block);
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
