//! Huffman coding of quantised blocks: to bytes, or only counted; and the
//! tables that suit a set of counts best.

use super::dct::ZIGZAG;

/// The codes of one Huffman table, by symbol. Size 0: the symbol has no code.
pub struct Codes {
    pub code: [u32; 256],
    pub size: [u32; 256],
}

impl Codes {
    /// From a table as DHT stores it: 16 counts, then the symbols (272 bytes
    /// in all). None if the counts do not describe a prefix code.
    pub fn new(table: &[u8]) -> Option<Codes> {
        let mut c = Codes { code: [0; 256], size: [0; 256] };
        let (mut code, mut k) = (0u32, 0usize);
        for len in 1..=16u32 {
            for _ in 0..table[len as usize - 1] {
                if k >= 256 || code >= (1 << len) {
                    return None;
                }
                let symbol = table[16 + k] as usize;
                c.code[symbol] = code;
                c.size[symbol] = len;
                code += 1;
                k += 1;
            }
            code <<= 1;
        }
        Some(c)
    }
}

pub trait Sink {
    /// A Huffman symbol from table `t` (0 DC luma, 1 AC luma, 2 DC chroma, 3 AC chroma)
    /// followed by `nbits` (at most 16) raw bits.
    fn symbol(&mut self, t: usize, symbol: usize, bits: u32, nbits: u32);
    fn restart(&mut self, number: u32);
    fn finish(&mut self);
    /// False once the output buffer can't be sure to hold another MCU of `blocks` blocks.
    fn room(&self, blocks: usize) -> bool;
}

/// The most a block can take in the output: it is at most 68 symbols (one for
/// DC, 63 coefficients, three runs of sixteen zeros, an end mark; never all at
/// once), and a symbol makes `put` write at most one 32-bit word, each byte
/// of which may need a zero stuffed after it.
const BLOCK_BYTES: usize = 68 * 8;
/// Room kept for a restart marker or the end of the strip: padding to a whole
/// byte flushes at most one word (8 bytes) and then up to three bytes (6),
/// and a marker is two more.
const SPARE: usize = 32;

/// Writes the entropy-coded bytes.
///
/// What keeps this in bounds: `room` is asked before every MCU and answers
/// true only when the MCU's blocks (BLOCK_BYTES each) and SPARE more bytes
/// fit below `cap`; between two such checks at most one MCU and then one
/// restart marker (or the end of the strip) are written.
pub struct Writer<'a> {
    codes: &'a [Codes; 4],
    out: *mut u8,
    pos: usize,
    cap: usize,
    acc: u64,
    bits: u32,
    /// Not zero once a symbol was asked for that its table has no code for.
    missing: u32,
}

impl<'a> Writer<'a> {
    /// # Safety
    /// `out` must be writable for `cap` bytes, and `cap` at least `Writer::LEAST`.
    pub unsafe fn new(codes: &'a [Codes; 4], out: *mut u8, cap: usize) -> Writer<'a> {
        Writer { codes, out, pos: 0, cap, acc: 0, bits: 0, missing: 0 }
    }

    /// Did the pixels need a symbol that the tables have no code for? Then
    /// what was written is not a JPEG scan (the symbol left no bits at all)
    /// and must not be used. Whether a table has every code a strip needs
    /// cannot be told from the table alone (an optimised table rightly lacks
    /// the symbols its own picture never uses), so it is noted as the symbols
    /// go by, without a branch, and asked once at the end.
    pub fn missing(&self) -> bool {
        self.missing != 0
    }

    /// The smallest buffer worth starting with.
    pub const LEAST: usize = 2 * SPARE;

    /// Bytes written so far.
    pub fn written(&self) -> usize {
        self.pos
    }

    /// # Safety
    /// Two bytes of room at `pos` (see the struct's note).
    #[inline(always)]
    unsafe fn byte(&mut self, b: u8) {
        *self.out.add(self.pos) = b;
        self.pos += 1;
        if b == 0xFF {
            *self.out.add(self.pos) = 0;
            self.pos += 1;
        }
    }

    /// Append the low `size` bits of `code`; `size` is at most 32.
    #[inline(always)]
    fn put(&mut self, code: u64, size: u32) {
        // At most 31 bits wait in `acc`, so with 32 more nothing is lost off its top.
        debug_assert!(size <= 32 && self.bits < 32);
        self.acc = (self.acc << size) | code;
        self.bits += size;
        if self.bits >= 32 {
            self.bits -= 32;
            let word = (self.acc >> self.bits) as u32;
            // SAFETY: at most 8 bytes are written; see the struct's note.
            unsafe {
                if (!word).wrapping_sub(0x0101_0101) & word & 0x8080_8080 != 0 {
                    // One of the four bytes is 0xFF: each needs a zero stuffed after it.
                    for b in word.to_be_bytes() {
                        self.byte(b);
                    }
                } else {
                    (self.out.add(self.pos) as *mut [u8; 4]).write_unaligned(word.to_be_bytes());
                    self.pos += 4;
                }
            }
        }
    }

    /// Pad with 1-bits to a whole byte and write out what is waiting.
    fn align(&mut self) {
        let pad = (8 - self.bits % 8) % 8;
        self.put((1u64 << pad) - 1, pad);
        while self.bits >= 8 {
            self.bits -= 8;
            let b = (self.acc >> self.bits) as u8;
            // SAFETY: at most three times; inside SPARE (see the struct's note).
            unsafe { self.byte(b) };
        }
    }
}

impl Sink for Writer<'_> {
    #[inline(always)]
    fn symbol(&mut self, t: usize, symbol: usize, bits: u32, nbits: u32) {
        let codes = &self.codes[t];
        self.missing |= (codes.size[symbol] == 0) as u32;
        // A code is at most 16 bits long, and so are the raw bits.
        self.put(((codes.code[symbol] as u64) << nbits) | bits as u64, codes.size[symbol] + nbits);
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
    fn room(&self, blocks: usize) -> bool {
        self.cap - self.pos >= blocks * BLOCK_BYTES + SPARE
    }
}

/// Counts the symbols instead: 4 x 256 counters.
pub struct Counter<'a> {
    pub freq: &'a mut [u64; 1024],
}

impl Sink for Counter<'_> {
    #[inline(always)]
    fn symbol(&mut self, t: usize, symbol: usize, _bits: u32, _nbits: u32) {
        let f = &mut self.freq[(t & 3) * 256 + (symbol & 255)];
        *f = f.wrapping_add(1);
    }
    fn restart(&mut self, _number: u32) {}
    fn finish(&mut self) {}
    #[inline(always)]
    fn room(&self, _blocks: usize) -> bool {
        true
    }
}

/// Which of the 64 values are not zero, as bits.
#[inline(always)]
fn nonzero_mask(zz: &[i16; 64]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is part of x86-64; the eight loads of 8 values cover `zz` exactly.
    unsafe {
        use std::arch::x86_64::*;
        let zero = _mm_setzero_si128();
        let mut mask = 0u64;
        for i in 0..4 {
            let a = _mm_loadu_si128(zz.as_ptr().add(i * 16) as *const __m128i);
            let b = _mm_loadu_si128(zz.as_ptr().add(i * 16 + 8) as *const __m128i);
            let eq = _mm_packs_epi16(_mm_cmpeq_epi16(a, zero), _mm_cmpeq_epi16(b, zero));
            mask |= ((!_mm_movemask_epi8(eq) as u32 & 0xFFFF) as u64) << (i * 16);
        }
        mask
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let mut mask = 0u64;
        for i in 0..64 {
            mask |= ((zz[i] != 0) as u64) << i;
        }
        mask
    }
}

/// How many bits `v` takes, and those bits (JPEG's way of writing a number).
/// `v` is within -65535..=65535, so at most 16 bits.
#[inline(always)]
fn magnitude(v: i32) -> (u32, u32) {
    let nbits = 32 - v.unsigned_abs().leading_zeros();
    let bits = (if v < 0 { v - 1 } else { v }) as u32 & ((1u32 << nbits) - 1);
    (nbits, bits)
}

/// Entropy-code one block (natural order) with tables `t` (DC) and `t + 1` (AC).
#[inline(always)]
pub fn code_block<S: Sink>(sink: &mut S, coef: &[i16; 64], last_dc: &mut i32, t: usize) {
    let mut zz = [0i16; 64];
    for i in 0..64 {
        zz[i] = coef[ZIGZAG[i]];
    }
    let dc = zz[0] as i32;
    // Real pictures stay within 11 bits here; the limit only keeps the
    // writer's promise (16 raw bits at most) whatever the numbers.
    let (nbits, bits) = magnitude((dc - *last_dc).clamp(-32767, 32767));
    *last_dc = dc;
    sink.symbol(t, nbits as usize, bits, nbits);

    let mut mask = nonzero_mask(&zz) & !1;
    let mut at = 1u32; // the next coefficient to code
    while mask != 0 {
        let k = mask.trailing_zeros();
        mask &= mask - 1;
        let mut run = k - at;
        while run > 15 {
            sink.symbol(t + 1, 0xF0, 0, 0);
            run -= 16;
        }
        let (nbits, bits) = magnitude(zz[k as usize] as i32);
        sink.symbol(t + 1, (((run << 4) | nbits) & 255) as usize, bits, nbits);
        at = k + 1;
    }
    if at < 64 {
        sink.symbol(t + 1, 0x00, 0, 0);
    }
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
