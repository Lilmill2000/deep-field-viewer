//! A look at a JPEG's compressed data without making pixels of it.
//!
//! A JPEG has no checksums. What can be told without decoding is whether
//! each restart interval is what it must be: its Huffman codes, read with
//! the file's own tables, give exactly the MCUs the interval stands for and
//! use exactly its bytes (up to seven padding bits). A decoder draws what it
//! can of a damaged interval and says nothing, so jpeg_parallel.py asks here
//! about each run of intervals it decodes.
//!
//! What this finds is what libjpeg itself would warn about (a code that is
//! in no table, data that ends early, bytes left over before the marker)
//! and a little more (a coefficient past the 63rd, left-over bits). That is
//! most damage of dozens of bytes but only about one flipped bit in five:
//! Huffman codes fall back into step within a few symbols, and a bit that
//! only changes a coefficient's value leaves no trace at all. Measured on
//! Pillow's files (300 damaged copies each): one bit 17-31 %, one byte
//! 28-45 %, 64 random bytes 86-100 %; libjpeg's own warnings 16-24 %,
//! 25-34 % and 73-97 % of the same copies, every one of them found here too.
//!
//! Baseline and extended sequential Huffman files with one scan that holds
//! every component: what jpeg_parallel.py decodes. A table 0 or 1 that the
//! file does not bring is the standard one, as it is to libjpeg-turbo (which
//! reads Motion JPEG frames that way): a file that has lost a table segment
//! is drawn with the wrong codes, and is found here by them.

use crate::{Fail, NoMemory, ERR_DATA, ERR_MEMORY};

/// Bits looked up in one step; longer codes are found length by length.
const LOOK: u32 = 9;

struct Table {
    /// By the next LOOK bits: the code's length << 8 | its value; 0: longer.
    look: Box<[u16; 1 << LOOK]>,
    /// By length: the largest code of that length (-1: none), the smallest,
    /// and where that one's value is in `vals`.
    max: [i32; 17],
    min: [i32; 17],
    first: [i32; 17],
    vals: [u8; 256],
}

impl Table {
    /// From a DHT segment's sixteen counts and the values after them.
    fn new(counts: &[u8], vals: &[u8]) -> Option<Table> {
        let mut t = Table { look: Box::new([0; 1 << LOOK]), max: [-1; 17], min: [0; 17], first: [0; 17], vals: [0; 256] };
        t.vals[..vals.len()].copy_from_slice(vals);
        let (mut code, mut k) = (0i32, 0usize);
        for len in 1..=16usize {
            let n = counts[len - 1] as usize;
            t.min[len] = code;
            t.first[len] = k as i32;
            if n > 0 {
                if code + n as i32 > 1 << len {
                    return None; // more codes than the length has
                }
                t.max[len] = code + n as i32 - 1;
                if len as u32 <= LOOK {
                    for i in 0..n {
                        let from = ((code as usize + i) << (LOOK as usize - len)) as usize;
                        t.look[from..from + (1 << (LOOK as usize - len))].fill(((len as u16) << 8) | t.vals[k + i] as u16);
                    }
                }
            }
            code = (code + n as i32) << 1;
            k += n;
        }
        Some(t)
    }
}

/// The tables of the JPEG standard's section K.3: class, number, how many
/// codes of each length, and the values in the order of their codes.
#[rustfmt::skip]
const STANDARD: [(usize, usize, [u8; 16], &[u8]); 4] = [
    (0, 0, [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
    (0, 1, [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]),
    (1, 0, [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7D], &[
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
        0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
        0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
        0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
        0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
        0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
        0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
        0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
        0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
        0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
        0xF9, 0xFA,
    ]),
    (1, 1, [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77], &[
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
        0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
        0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
        0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
        0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
        0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
        0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
        0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
        0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
        0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
        0xF9, 0xFA,
    ]),
];

/// What the header says about the scan.
struct Layout {
    tables: [[Option<Table>; 4]; 2],
    /// The blocks of one MCU in order: the DC and the AC table of each.
    blocks: Vec<(usize, usize)>,
}

fn unreadable() -> Fail {
    Fail::new(ERR_DATA, "JPEG: the header given to the check cannot be read")
}

impl Layout {
    fn parse(head: &[u8]) -> Result<Layout, Fail> {
        let mut tables: [[Option<Table>; 4]; 2] = Default::default();
        let mut frame: Vec<(u8, usize)> = Vec::new(); // component number, blocks in an MCU
        let mut at = 2usize;
        loop {
            // a marker, perhaps after fill bytes
            while head.get(at) == Some(&0xFF) && head.get(at + 1) == Some(&0xFF) {
                at += 1;
            }
            let (Some(&0xFF), Some(&marker)) = (head.get(at), head.get(at + 1)) else { return Err(unreadable()) };
            let size = match (head.get(at + 2), head.get(at + 3)) {
                (Some(&a), Some(&b)) => (a as usize) << 8 | b as usize,
                _ => return Err(unreadable()),
            };
            let payload = head.get(at + 4..at + 2 + size).ok_or_else(unreadable)?;
            at += 2 + size;
            match marker {
                0xC4 => {
                    let mut p = payload;
                    while !p.is_empty() {
                        let (class, id) = ((p[0] >> 4) as usize, (p[0] & 15) as usize);
                        let counts = p.get(1..17).ok_or_else(unreadable)?;
                        let n: usize = counts.iter().map(|&c| c as usize).sum();
                        let vals = p.get(17..17 + n).ok_or_else(unreadable)?;
                        if class > 1 || id > 3 || n > 256 {
                            return Err(unreadable());
                        }
                        tables[class][id] = Some(Table::new(counts, vals).ok_or_else(unreadable)?);
                        p = &p[17 + n..];
                    }
                }
                0xC0 | 0xC1 => {
                    let n = *payload.get(5).ok_or_else(unreadable)? as usize;
                    let comps = payload.get(6..6 + 3 * n).ok_or_else(unreadable)?;
                    frame = comps.chunks(3).map(|c| (c[0], if n == 1 { 1 } else { (c[1] >> 4) as usize * (c[1] & 15) as usize })).collect();
                }
                0xDA => {
                    let n = *payload.first().ok_or_else(unreadable)? as usize;
                    let comps = payload.get(1..1 + 2 * n).ok_or_else(unreadable)?;
                    if n == 0 || n != frame.len() {
                        return Err(unreadable());
                    }
                    for (class, id, counts, vals) in &STANDARD {
                        if tables[*class][*id].is_none() {
                            tables[*class][*id] = Table::new(counts, vals);
                        }
                    }
                    let mut blocks = Vec::new();
                    for c in comps.chunks(2) {
                        let &(_, count) = frame.iter().find(|f| f.0 == c[0]).ok_or_else(unreadable)?;
                        let (dc, ac) = ((c[1] >> 4) as usize, (c[1] & 15) as usize);
                        if dc > 3 || ac > 3 || tables[0][dc].is_none() || tables[1][ac].is_none() || count == 0 || count > 16 {
                            return Err(unreadable());
                        }
                        blocks.extend(std::iter::repeat_n((dc, ac), count));
                    }
                    return Ok(Layout { tables, blocks });
                }
                _ => {}
            }
        }
    }
}

/// Reads bits, first bit first, from bytes that have no stuffing left in them.
struct Bits<'a> {
    data: &'a [u8],
    /// Bytes taken into `hold`, counting the zeros handed out past the end.
    pos: usize,
    hold: u64,
    n: u32,
}

impl Bits<'_> {
    #[inline(always)]
    fn fill(&mut self) {
        while self.n <= 56 {
            let b = if self.pos < self.data.len() { self.data[self.pos] } else { 0 };
            self.hold |= (b as u64) << (56 - self.n);
            self.n += 8;
            self.pos += 1;
        }
    }
    #[inline(always)]
    fn skip(&mut self, bits: u32) {
        self.hold <<= bits;
        self.n -= bits;
    }
    /// The next code's value; None if no code starts like this. Leaves at
    /// least 40 bits in hand.
    #[inline(always)]
    fn value(&mut self, t: &Table) -> Option<u8> {
        self.fill();
        let e = t.look[(self.hold >> (64 - LOOK)) as usize];
        if e != 0 {
            self.skip((e >> 8) as u32);
            return Some(e as u8);
        }
        for len in LOOK as usize + 1..=16 {
            let code = (self.hold >> (64 - len)) as i32;
            if code <= t.max[len] {
                self.skip(len as u32);
                return Some(t.vals[(t.first[len] + code - t.min[len]) as usize]);
            }
        }
        None
    }
    fn used(&self) -> usize {
        self.pos * 8 - self.n as usize
    }
}

/// Do these bytes hold exactly `mcus` MCUs?
fn walk(layout: &Layout, data: &[u8], mcus: usize) -> bool {
    let mut r = Bits { data, pos: 0, hold: 0, n: 0 };
    let total = data.len() * 8;
    for _ in 0..mcus {
        for &(dc, ac) in &layout.blocks {
            let (Some(dc), Some(ac)) = (&layout.tables[0][dc], &layout.tables[1][ac]) else { return false };
            match r.value(dc) {
                Some(size) if size <= 11 => r.skip(size as u32),
                _ => return false,
            }
            let mut k = 1usize;
            while k < 64 {
                let Some(rs) = r.value(ac) else { return false };
                let (run, size) = ((rs >> 4) as usize, (rs & 15) as u32);
                if size == 0 {
                    if run != 15 {
                        break; // end of block
                    }
                    k += 16;
                } else {
                    k += run + 1;
                    r.skip(size);
                }
                if k > 64 {
                    return false; // a coefficient past the block's last
                }
            }
        }
        if r.used() > total {
            return false; // the MCUs need more bits than there are
        }
    }
    total - r.used() < 8
}

/// Of the restart intervals in `data` (the compressed bytes of `mcus` MCUs,
/// `restart` to an interval, restart markers between them and nothing
/// after the last), how many are not what they must be?
pub fn check(head: &[u8], data: &[u8], restart: usize, mcus: u64) -> Result<u32, Fail> {
    let layout = Layout::parse(head)?;
    let no_memory = |_: NoMemory| Fail::new(ERR_MEMORY, "There is not enough free memory to check this JPEG file.");
    let mut clean: Vec<u8> = Vec::new();
    let (mut bad, mut at, mut left) = (0u64, 0usize, mcus);
    while left > 0 {
        let want = left.min(restart as u64) as usize;
        left -= want as u64;
        // The interval's bytes without their stuffing, up to the marker that ends it.
        clean.clear();
        let mut marker = None;
        while at < data.len() {
            let n = data[at..].iter().position(|&b| b == 0xFF).unwrap_or(data.len() - at);
            clean.try_reserve(n + 1).map_err(|_| no_memory(NoMemory))?;
            clean.extend_from_slice(&data[at..at + n]);
            at += n;
            match data.get(at + 1) {
                _ if at >= data.len() => {}
                Some(0) => {
                    clean.push(0xFF);
                    at += 2;
                }
                Some(0xFF) => at += 1, // a fill byte before a marker
                Some(&m) => {
                    marker = Some(m);
                    at += 2;
                    break;
                }
                None => at += 1, // the data ends in half a marker
            }
        }
        let ends_right = match marker {
            Some(m) => left > 0 && m & 0xF8 == 0xD0,
            None => left == 0,
        };
        if !(ends_right && walk(&layout, &clean, want)) {
            bad += 1;
        }
        if marker.is_none() || !ends_right {
            // nothing more can be told apart: what should follow is missing
            bad += left.div_ceil(restart as u64);
            break;
        }
    }
    Ok(bad.min(u32::MAX as u64) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DC: 0 -> "0", 1 -> "10", 9 -> "110". AC: end of block -> "0",
    /// one coefficient of one bit -> "10", sixteen zeros -> "110", and a
    /// twelve-bit code for (run 2, one bit): "111000000000".
    fn head(components: &[(u8, u8)]) -> Vec<u8> {
        let mut h = vec![0xFF, 0xD8];
        let mut seg = |m: u8, p: &[u8]| {
            h.extend_from_slice(&[0xFF, m, ((p.len() + 2) >> 8) as u8, (p.len() + 2) as u8]);
            h.extend_from_slice(p);
        };
        let mut dht = vec![0x00, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 9];
        dht.extend_from_slice(&[0x10, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0x00, 0x01, 0xF0, 0x21]);
        seg(0xC4, &dht);
        let mut sof = vec![8, 0, 16, 0, 16, components.len() as u8];
        let mut sos = vec![components.len() as u8];
        for &(id, hv) in components {
            sof.extend_from_slice(&[id, hv, 0]);
            sos.extend_from_slice(&[id, 0x00]);
        }
        sos.extend_from_slice(&[0, 63, 0]);
        seg(0xC0, &sof);
        seg(0xDD, &[0, 2]);
        seg(0xDA, &sos);
        h
    }

    /// Bits given as text, padded with ones to whole bytes, stuffed.
    fn bytes(bits: &str) -> Vec<u8> {
        let mut bits: Vec<u8> = bits.bytes().filter(|b| *b == b'0' || *b == b'1').map(|b| b - b'0').collect();
        while bits.len() % 8 != 0 {
            bits.push(1);
        }
        let mut out = Vec::new();
        for byte in bits.chunks(8) {
            let v = byte.iter().fold(0u8, |a, &b| a << 1 | b);
            out.push(v);
            if v == 0xFF {
                out.push(0);
            }
        }
        out
    }

    fn count(head: &[u8], data: &[u8], restart: usize, mcus: u64) -> u32 {
        check(head, data, restart, mcus).unwrap_or_else(|f| panic!("the check failed with code {}", f.code))
    }

    const FLAT: &str = "0 0"; // a block: DC 0, end of block
    const BUSY: &str = "110 101010101 10 1 110 110 111000000000 0 10 1 0"; // DC of nine bits, coefficients 1, 36 (the long code) and 37

    fn joined(intervals: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, bits) in intervals.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(&[0xFF, 0xD0 + (i as u8 - 1) % 8]);
            }
            out.extend_from_slice(&bytes(bits));
        }
        out
    }

    #[test]
    fn whole_intervals_pass_and_damaged_ones_are_counted() {
        let grey = head(&[(1, 0x11)]);
        let two = format!("{BUSY} {FLAT}");
        let good = joined(&[&two, &two, &two, BUSY]);
        assert_eq!(count(&grey, &good, 2, 7), 0);
        assert_eq!(count(&grey, &joined(&[&two]), 2, 2), 0);
        assert_eq!(count(&grey, &joined(&[&two]), 5, 2), 0);
        // a byte of ones in the data: its stuffing is undone
        let stuffed = format!("0 10 1 0  110 111111111 0");
        assert!(bytes(&stuffed).windows(2).any(|w| w == [0xFF, 0]));
        assert_eq!(count(&grey, &joined(&[&stuffed, &two]), 2, 4), 0);
        // fill bytes before a marker are allowed
        let mut filled = bytes(&two);
        filled.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xD0]);
        filled.extend_from_slice(&bytes(BUSY));
        assert_eq!(count(&grey, &filled, 2, 3), 0);

        // one MCU too few, one too many, a whole byte too many
        assert_eq!(count(&grey, &joined(&[&two, BUSY, &two, BUSY]), 2, 7), 1);
        assert_eq!(count(&grey, &joined(&[&two, &format!("{two} {BUSY} {BUSY} {BUSY}"), &two, BUSY]), 2, 7), 1);
        assert_eq!(count(&grey, &joined(&[&two, &format!("{two} 11111111"), &two, BUSY]), 2, 7), 1);
        // a code that is in no table; a coefficient past the last
        assert_eq!(count(&grey, &joined(&[&format!("0 1111111111110 {FLAT}"), &two]), 2, 4), 1);
        assert_eq!(count(&grey, &joined(&[&format!("0 110 110 110 110 0 {FLAT}"), &two]), 2, 4), 1);
        assert_eq!(count(&grey, &joined(&[&format!("0 110 110 110 111000000000 1 0 {FLAT}"), &two]), 2, 4), 0);
        // every single flipped bit in an interval of several blocks: nearly all are seen
        let long = format!("{BUSY} {BUSY} {FLAT} {BUSY}");
        let whole = joined(&[&long, &long]);
        assert_eq!(count(&grey, &whole, 4, 8), 0);
        let first = bytes(&long).len();
        let (mut seen, mut tried) = (0, 0);
        for bit in 0..first * 8 {
            let mut bad = whole.clone();
            bad[bit / 8] ^= 0x80 >> (bit % 8);
            if bad[bit / 8] == 0xFF {
                continue; // (would make a marker of the next byte)
            }
            tried += 1;
            let n = count(&grey, &bad, 4, 8);
            assert!(n <= 1);
            seen += n;
        }
        assert!(tried > 80 && seen * 10 >= tried * 6, "{seen} of {tried} flipped bits were seen");
        // the data ends early: the intervals that are not there count as bad
        assert_eq!(count(&grey, &joined(&[&two, &two]), 2, 7), 3);
        assert_eq!(count(&grey, &good[..good.len() - 1], 2, 7), 1);
        assert_eq!(count(&grey, &[], 2, 7), 4);
        assert_eq!(count(&grey, &[0xFF], 2, 3), 2);
        // something that is no restart marker where one must be; data after the end
        let mut other = good.clone();
        let at = other.iter().position(|&b| b == 0xFF).unwrap();
        other[at + 1] = 0xD9;
        assert_eq!(count(&grey, &other, 2, 7), 4);
        let mut more = good.clone();
        more.extend_from_slice(&[0xFF, 0xD3, 0x00]);
        assert_eq!(count(&grey, &more, 2, 7), 1);

        // colour, 2x2 luma blocks: six blocks to the MCU
        let colour = head(&[(1, 0x22), (2, 0x11), (3, 0x11)]);
        let mcu = format!("{BUSY} {FLAT} {FLAT} {BUSY} {FLAT} {BUSY}");
        assert_eq!(count(&colour, &joined(&[&mcu, &mcu, &mcu]), 1, 3), 0);
        assert_eq!(count(&colour, &joined(&[&mcu, &format!("{BUSY} {FLAT} {FLAT} {BUSY} {FLAT}"), &mcu]), 1, 3), 1);
        assert_eq!(count(&grey, &joined(&[&mcu, &mcu, &mcu]), 1, 3), 3);
    }

    #[test]
    fn a_header_that_cannot_be_read_is_an_error() {
        let grey = head(&[(1, 0x11)]);
        assert!(check(&grey, &[0x7F], 2, 1).is_ok());
        for cut in 0..grey.len() {
            assert_eq!(check(&grey[..cut], &[0x7F], 2, 1).err().map(|f| f.code), Some(ERR_DATA), "cut at {cut}");
        }
        // a scan that names a table or a component the file does not have
        // (tables 0 and 1 are never missing: see the next test)
        let n = grey.len();
        for (at, v) in [(n - 4, 0x20u8), (n - 4, 0x03), (n - 5, 9), (n - 6, 2)] {
            let mut bad = grey.clone();
            bad[at] = v;
            assert_eq!(check(&bad, &[0x7F], 2, 1).err().map(|f| f.code), Some(ERR_DATA), "byte {at} = {v}");
        }
        // a table with more codes than its lengths have
        let mut bad = grey.clone();
        let dht = bad.windows(2).position(|w| w == [0xFF, 0xC4]).unwrap();
        bad[dht + 5] = 3; // three codes of one bit
        assert_eq!(check(&bad, &[0x7F], 2, 1).err().map(|f| f.code), Some(ERR_DATA));
    }

    #[test]
    fn a_table_the_file_does_not_bring_is_the_standard_one() {
        // The standard tables are whole: every size of DC difference, and
        // for AC the end of block, the sixteen zeros and every run with
        // every size, each once; as many values as the lengths count.
        for (class, _, counts, vals) in &STANDARD {
            assert_eq!(counts.iter().map(|&c| c as usize).sum::<usize>(), vals.len());
            let mut want: Vec<u8> = if *class == 0 {
                (0..12).collect()
            } else {
                (0..16u8).flat_map(|run| (1..11u8).map(move |size| run << 4 | size)).chain([0x00, 0xF0]).collect()
            };
            let mut have = vals.to_vec();
            want.sort();
            have.sort();
            assert_eq!(have, want);
            assert!(Table::new(counts, vals).is_some());
        }
        // A grey header with no tables at all, then with its scan pointed at
        // tables 1. Luminance: DC size 0 is "00", size 2 "011"; AC end of
        // block "1010", (run 0, size 1) "00". Chrominance: DC size 0 "00",
        // size 2 "10"; AC end of block "00", (run 0, size 1) "01".
        let with = head(&[(1, 0x11)]);
        let dht = with.windows(2).position(|w| w == [0xFF, 0xC4]).unwrap();
        let size = (with[dht + 2] as usize) << 8 | with[dht + 3] as usize;
        let mut bare = with[..dht].to_vec();
        bare.extend_from_slice(&with[dht + 2 + size..]);
        let lum = "00 1010  011 11 00 1 1010";
        let chroma = "00 00  10 11 01 1 00";
        assert_eq!(count(&bare, &bytes(lum), 2, 2), 0);
        assert_eq!(count(&bare, &bytes(chroma), 2, 2), 1, "the other tables' codes do not fit");
        let n = bare.len();
        bare[n - 4] = 0x11;
        assert_eq!(count(&bare, &bytes(chroma), 2, 2), 0);
        assert_eq!(count(&bare, &bytes(lum), 2, 2), 1);
        // the file's own table goes before the standard one
        assert_eq!(count(&with, &bytes(lum), 2, 2), 1);
    }
}
