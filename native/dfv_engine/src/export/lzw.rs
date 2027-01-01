//! TIFF LZW, as `imagecodecs.lzw_encode` writes it (PHASE2_DESIGN §5.3),
//! and the horizontal predictor of `imagecodecs.delta_encode(axis=-2)`.
//!
//! The rules, checked against imagecodecs 2026.11.11 byte for byte (the
//! `lzw/` fixture of make_export.py, edges pack included):
//! - codes are written MSB-first, 9 bits wide to begin with;
//! - a ClearCode (256) comes first;
//! - each code written adds one entry to the table (258 on); when that makes
//!   the next free code pass the width's largest value (511, 1023, 2047)
//!   the width grows by one ("early change", as readers expect it);
//! - when the next free code reaches 4096 the table is full: a ClearCode is
//!   written at 12 bits and the table and width start again;
//! - every `CHECK_GAP` input bytes (counted from the stream's start, at
//!   the byte whose string was not in the table, when the table is not
//!   full) the compression ratio since the last ClearCode is checked:
//!   `(in << 8) / out` in whole bytes written (or `in / (out >> 8)` past
//!   0x7FFFFF bytes in); if it is no better than at the last check, a
//!   ClearCode is written at the current width and the table starts again
//!   (imagecodecs' `imcd_lzw_encode`, as libtiff's encoder does; found in
//!   the P2-8 verification, where long mixed streams differed);
//! - the last code also counts its entry (so the width can grow before the
//!   EOI), but a table it fills gets no ClearCode: EOI (257) follows at 12
//!   bits;
//! - the last byte is padded with zero bits, and a stream that ends on a
//!   byte boundary still gets one more zero byte.

const CLEAR: u32 = 256;
const EOI: u32 = 257;
const FIRST: u32 = 258;
/// The next free code at which the table is full.
const FULL: u32 = 4096;

/// Input bytes between compression-ratio checks (imagecodecs' `LZW_CHECK_GAP`).
const CHECK_GAP: u64 = 10_000;

/// Hash slots (a power of two; at most 3,838 entries live at once).
const SLOTS: usize = 1 << 13;

/// An LZW stream being written. `push` as many pieces as there are, then
/// `finish`. The table is kept between streams (`reset` by generation, so
/// starting a new one costs nothing).
pub struct Encoder {
    /// Per slot: generation << 32 | key << 12 | code, where key is
    /// prefix << 8 | byte (20 bits). A slot of another generation is empty.
    slots: Box<[u64]>,
    generation: u64,
    acc: u64,
    nacc: u32,
    nbits: u32,
    free: u32,
    /// The code of the string read so far; None at the start.
    ent: Option<u32>,
    /// Input bytes read and output bytes written in this stream.
    read: u64,
    written: u64,
    /// The ratio check: where the table last started (in and out), where
    /// the next check is, and the last ratio.
    in_base: u64,
    out_base: u64,
    checkpoint: u64,
    ratio: u64,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn slot_of(key: u32) -> usize {
    (key.wrapping_mul(0x9E37_79B1) >> (32 - 13)) as usize
}

impl Encoder {
    pub fn new() -> Encoder {
        Encoder {
            slots: vec![0u64; SLOTS].into_boxed_slice(),
            generation: 0,
            acc: 0,
            nacc: 0,
            nbits: 9,
            free: FIRST,
            ent: None,
            read: 0,
            written: 0,
            in_base: 0,
            out_base: 0,
            checkpoint: CHECK_GAP,
            ratio: 0,
        }
    }

    /// Start a stream: the ClearCode, into `out`.
    pub fn begin(&mut self, out: &mut Vec<u8>) {
        self.acc = 0;
        self.nacc = 0;
        self.nbits = 9;
        self.ent = None;
        self.read = 0;
        self.written = 0;
        self.clear_table();
        self.put(CLEAR, out);
        self.in_base = 0;
        self.out_base = self.written;
        self.checkpoint = CHECK_GAP;
        self.ratio = 0;
    }

    /// A ClearCode at the current width, and the table starts again at
    /// input byte `at`.
    fn restart(&mut self, at: u64, out: &mut Vec<u8>) {
        self.put(CLEAR, out);
        self.clear_table();
        self.in_base = at;
        self.out_base = self.written;
        self.ratio = 0;
    }

    fn clear_table(&mut self) {
        self.free = FIRST;
        self.nbits = 9;
        self.generation += 1;
        if self.generation >= 1 << 32 {
            // (Never in practice: one generation per 3,836 codes.)
            self.slots.iter_mut().for_each(|s| *s = 0);
            self.generation = 1;
        }
    }

    #[inline]
    fn put(&mut self, code: u32, out: &mut Vec<u8>) {
        self.acc = (self.acc << self.nbits) | code as u64;
        self.nacc += self.nbits;
        while self.nacc >= 8 {
            self.nacc -= 8;
            out.push((self.acc >> self.nacc) as u8);
            self.written += 1;
        }
        self.acc &= (1u64 << self.nacc) - 1;
    }

    /// The bytes of `data`, the next part of the stream.
    pub fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        let mut it = data.iter();
        let mut ent = match self.ent {
            Some(e) => e,
            None => match it.next() {
                Some(&c) => {
                    self.read = 1;
                    c as u32
                }
                None => return,
            },
        };
        let mut gen_now = self.generation << 32;
        for &c in it {
            let at = self.read;
            self.read += 1;
            let key = (ent << 8) | c as u32;
            let mut i = slot_of(key);
            let found = loop {
                let s = self.slots[i];
                if s & !0xFFFF_FFFF != gen_now {
                    break None;
                }
                if (s >> 12) as u32 & 0xF_FFFF == key {
                    break Some((s & 0xFFF) as u32);
                }
                i = (i + 1) & (SLOTS - 1);
            };
            if let Some(code) = found {
                ent = code;
                continue;
            }
            self.put(ent, out);
            self.slots[i] = gen_now | (key as u64) << 12 | self.free as u64;
            self.free += 1;
            if self.free == FULL {
                self.restart(at, out);
                self.checkpoint = at + CHECK_GAP;
                gen_now = self.generation << 32;
            } else {
                if self.free > (1 << self.nbits) - 1 {
                    self.nbits += 1;
                }
                if at >= self.checkpoint {
                    self.checkpoint = at + CHECK_GAP;
                    let (inc, outc) = (at - self.in_base, self.written - self.out_base);
                    if outc > 0 {
                        let ratio = if inc > 0x7F_FFFF {
                            match outc >> 8 {
                                0 => 0x7FFF_FFFF,
                                r => inc / r,
                            }
                        } else {
                            (inc << 8) / outc
                        };
                        if ratio <= self.ratio {
                            self.restart(at, out);
                            gen_now = self.generation << 32;
                        } else {
                            self.ratio = ratio;
                        }
                    }
                }
            }
            ent = c as u32;
        }
        self.ent = Some(ent);
    }

    /// End the stream: the last code, EOI, the padding.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if let Some(ent) = self.ent.take() {
            self.put(ent, out);
            self.free += 1;
            if self.free < FULL && self.free > (1 << self.nbits) - 1 {
                self.nbits += 1;
            }
        }
        self.put(EOI, out);
        // A part byte, or a zero byte when the codes end on a byte boundary.
        out.push(((self.acc << (8 - self.nacc)) & 0xFF) as u8);
        self.acc = 0;
        self.nacc = 0;
    }
}

/// `imagecodecs.lzw_encode(data)`, appended to `out`.
pub fn encode(data: &[u8], out: &mut Vec<u8>) {
    let mut e = Encoder::new();
    e.begin(out);
    e.push(data, out);
    e.finish(out);
}

/// One row of `imagecodecs.delta_encode(rows, axis=-2)` for 3 samples a
/// pixel: each sample minus the same sample of the pixel to its left, mod
/// 256; the first pixel as it is.
pub fn predict_row(row: &[u8], out: &mut [u8]) {
    debug_assert_eq!(row.len(), out.len());
    debug_assert_eq!(row.len() % 3, 0);
    let n = row.len().min(3);
    out[..n].copy_from_slice(&row[..n]);
    for i in 3..row.len() {
        out[i] = row[i].wrapping_sub(row[i - 3]);
    }
}

/// `predict_row` for pixels of `n` samples.
pub fn predict_bytes(row: &[u8], n: usize, out: &mut [u8]) {
    let first = row.len().min(n);
    out[..first].copy_from_slice(&row[..first]);
    for ((o, v), left) in out[first..].iter_mut().zip(&row[first..]).zip(row) {
        *o = v.wrapping_sub(*left);
    }
}

/// The same for samples of 16 bits, little-endian: the differences are those
/// of the numbers.
pub fn predict_row16(row: &[u8], n: usize, out: &mut [u8]) {
    let first = row.len().min(n * 2);
    out[..first].copy_from_slice(&row[..first]);
    let of = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]);
    for ((o, v), left) in out[first..].chunks_exact_mut(2).zip(row[first..].chunks_exact(2)).zip(row.chunks_exact(2)) {
        o.copy_from_slice(&of(v).wrapping_sub(of(left)).to_le_bytes());
    }
}

/// A row of 32-bit floats for predictor 3 (Adobe's TIFF note 3): every
/// sample's highest byte, then every second one, and so on; and each of those
/// bytes minus the one `n` before it.
pub fn predict_floats(row: &[u8], n: usize, out: &mut [u8]) {
    let samples = row.len() / 4;
    for (byte, plane) in out.chunks_exact_mut(samples.max(1)).enumerate() {
        for (o, v) in plane.iter_mut().zip(row.chunks_exact(4)) {
            *o = v[3 - byte];
        }
    }
    for i in (n..out.len()).rev() {
        out[i] = out[i].wrapping_sub(out[i - n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_one_byte() {
        let mut v = Vec::new();
        encode(&[], &mut v);
        // 256 and 257 at 9 bits: 18 bits, padded to 3 bytes.
        assert_eq!(v, [0x80, 0x40, 0x40]);
        let mut v = Vec::new();
        encode(&[7], &mut v);
        // 256, 7, 257: 27 bits.
        assert_eq!(v.len(), 4);
        assert_eq!(v[0], 0x80);
    }

    #[test]
    fn pieces_equal_one_push() {
        let data: Vec<u8> = (0..20000u32).map(|i| (i * 7 % 13 + i / 300) as u8).collect();
        let mut one = Vec::new();
        encode(&data, &mut one);
        let mut e = Encoder::new();
        let mut parts = Vec::new();
        e.begin(&mut parts);
        for piece in data.chunks(777) {
            e.push(piece, &mut parts);
        }
        e.push(&[], &mut parts);
        e.finish(&mut parts);
        assert_eq!(one, parts);
        // The table is kept between streams: a second stream is the same.
        let mut again = Vec::new();
        e.begin(&mut again);
        e.push(&data, &mut again);
        e.finish(&mut again);
        assert_eq!(one, again);
    }

    #[test]
    fn predictor() {
        let row = [10u8, 20, 30, 5, 25, 40, 255, 0, 41];
        let mut out = [0u8; 9];
        predict_row(&row, &mut out);
        assert_eq!(out, [10, 20, 30, 251, 5, 10, 250, 231, 1]);
        predict_bytes(&row[..8], 4, &mut out[..8]);
        assert_eq!(out[..8], [10, 20, 30, 5, 15, 20, 225, 251]);
        predict_row16(&[0, 1, 5, 0, 255, 0, 4, 1], 2, &mut out[..8]);
        assert_eq!(out[..8], [0, 1, 5, 0, 255, 255, 255, 0]);
        predict_floats(&[1, 2, 3, 4, 5, 6, 7, 8], 1, &mut out[..8]);
        assert_eq!(out[..8], [4, 4, 251, 4, 251, 4, 251, 4]);
    }
}
