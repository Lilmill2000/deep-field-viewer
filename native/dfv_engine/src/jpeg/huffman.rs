//! Stage one of the two-stage JPEG decoder (design §5.1 "Two-stage
//! decoder"): the Huffman decode of a baseline scan into coefficients, on
//! one thread.
//!
//! As the design asks, this is `dfv_core`'s damage check (`native/src/jpeg/
//! check.rs`: its `Table` and `Bits`) extended to give the coefficients
//! instead of only walking them. Two things make it faster than the check
//! and than zune-jpeg's own decode (measured on photo.jpg, T16):
//! - the bit reader takes 8 bytes at a time when none of them is `FF`, and
//!   takes stuffing (`FF 00`) out as it goes rather than copying the scan;
//! - the lookup table gives a whole AC coefficient (run, size and value) in
//!   one step when its code and its bits fit in [`LOOK`] bits, as
//!   libjpeg-turbo's does.
//!
//! It decodes what zune-jpeg decodes (the tests hold its coefficients
//! against zune's own Huffman decode, `zune_jpeg::dfv`, on every fixture),
//! but only clean data: a code in no table, a coefficient past the 63rd, a
//! DC difference over 11 bits, data that runs out, a restart marker that is
//! not where it must be: each is an error, and the caller leaves the file to
//! zune, which draws such data its own way.

use zune_jpeg::dfv::{CoeffLayout, CoeffRows};

use crate::jpeg::segments::segments;

/// Bits looked up in one step; longer codes are found length by length.
pub const LOOK: u32 = 10;

/// Entry flags and fields of [`Table::fast`].
const FULL: u32 = 0x100;

/// Zigzag position to natural position (the JPEG standard's Figure A.6).
const NATURAL: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21,
    28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61,
    54, 47, 55, 62, 63,
];

/// A Huffman table, for DC (`ac == false`) or AC.
pub struct Table {
    /// By the next [`LOOK`] bits (0: a longer code). Bits 0-7: bits used.
    /// With [`FULL`]: the code and the value's bits are both in the LOOK
    /// bits; bits 12-15 the run (AC), bits 16-31 the value (as `i16`).
    /// Without: bits 16-23 the code's symbol, bits 0-7 its length.
    fast: Box<[u32; 1 << LOOK]>,
    /// By length: the largest code of that length (-1: none), the smallest,
    /// and where that one's value is in `vals` (check.rs).
    max: [i32; 17],
    min: [i32; 17],
    first: [i32; 17],
    vals: [u8; 256],
}

/// `huff_extend`: `bits` (of `size` bits) as the signed value they stand for.
#[inline(always)]
fn extend(bits: i32, size: u32) -> i32 {
    if size == 0 {
        0
    } else if bits < 1 << (size - 1) {
        bits - (1 << size) + 1
    } else {
        bits
    }
}

impl Table {
    /// From a DHT segment's sixteen counts and the values after them (as
    /// check.rs). None for more codes than a length has.
    pub fn new(counts: &[u8], vals: &[u8], ac: bool) -> Option<Table> {
        let mut t = Table { fast: Box::new([0; 1 << LOOK]), max: [-1; 17], min: [0; 17], first: [0; 17], vals: [0; 256] };
        if counts.len() != 16 || vals.len() > 256 {
            return None;
        }
        t.vals[..vals.len()].copy_from_slice(vals);
        let (mut code, mut k) = (0i32, 0usize);
        for len in 1..=16usize {
            let n = counts[len - 1] as usize;
            t.min[len] = code;
            t.first[len] = k as i32;
            if n > 0 {
                if code + n as i32 > 1 << len || k + n > vals.len() {
                    return None;
                }
                t.max[len] = code + n as i32 - 1;
                if len as u32 <= LOOK {
                    for i in 0..n {
                        let sym = t.vals[k + i];
                        let spare = LOOK as usize - len;
                        let from = (code as usize + i) << spare;
                        for idx in from..from + (1 << spare) {
                            t.fast[idx] = entry(sym, len as u32, idx as u32, ac);
                        }
                    }
                }
            }
            code = (code + n as i32) << 1;
            k += n;
        }
        Some(t)
    }
}

/// The fast entry for a code of `len` bits with symbol `sym`, looked up by
/// `idx` (the LOOK bits, the code first).
fn entry(sym: u8, len: u32, idx: u32, ac: bool) -> u32 {
    let (run, size) = if ac { ((sym >> 4) as u32, (sym & 15) as u32) } else { (0, sym as u32) };
    // An end of block or a run of 16 zeros (AC, size 0) has no value; nor
    // does a DC size over 11, which is an error, found on the slow road.
    let has_value = if ac { size > 0 } else { size <= 11 };
    if has_value && len + size <= LOOK {
        let bits = (idx >> (LOOK - len - size)) & ((1 << size) - 1);
        let value = extend(bits as i32, size) as i16;
        ((value as u16 as u32) << 16) | (run << 12) | FULL | (len + size)
    } else {
        ((sym as u32) << 16) | len
    }
}

/// Reads bits, first bit first, from a scan's bytes: stuffing taken out as
/// it goes; at a marker (or the end) it hands out zero bits, counted.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    hold: u64,
    /// Bits in `hold`, from the top.
    n: u32,
    /// Zero bits put into `hold` past a marker or the end (they are the
    /// last `pad` of the `n`, while `n >= pad`).
    pad: u32,
    /// The marker met: where the bytes after it start, and the marker byte.
    marker: Option<(usize, u8)>,
}

/// Whether any byte of `w` is `FF`.
#[inline(always)]
fn has_ff(w: u64) -> bool {
    let x = !w;
    (x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080) != 0
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], pos: usize) -> Bits<'a> {
        Bits { data, pos, hold: 0, n: 0, pad: 0, marker: None }
    }

    /// At least 57 bits in hand.
    #[inline(always)]
    fn fill(&mut self) {
        if self.n > 56 {
            return;
        }
        if self.marker.is_none() && self.pos + 8 <= self.data.len() {
            let w = u64::from_be_bytes(self.data[self.pos..self.pos + 8].try_into().unwrap());
            if !has_ff(w) {
                let take = (64 - self.n) / 8; // 1..=8 whole bytes fit
                let bits = 8 * take;
                let top = if bits == 64 { w } else { w >> (64 - bits) };
                self.hold |= top << (64 - self.n - bits);
                self.n += bits;
                self.pos += take as usize;
                return;
            }
        }
        self.fill_slow();
    }

    #[cold]
    #[inline(never)]
    fn fill_slow(&mut self) {
        while self.n <= 56 {
            let mut byte = 0u8;
            let mut real = false;
            if self.marker.is_none() && self.pos < self.data.len() {
                let b = self.data[self.pos];
                if b != 0xFF {
                    byte = b;
                    self.pos += 1;
                    real = true;
                } else if self.data.get(self.pos + 1) == Some(&0) {
                    byte = 0xFF; // stuffing taken out
                    self.pos += 2;
                    real = true;
                } else {
                    self.marker = Some(self.marker_from(self.pos));
                }
            }
            if !real {
                self.pad += 8;
            }
            self.hold |= (byte as u64) << (56 - self.n);
            self.n += 8;
        }
    }

    /// The marker whose first `FF` is at `at` (after any fill bytes `FF`):
    /// where the bytes after it start, and the marker byte (0: the data
    /// ends there, or `FF 00` follows fill bytes).
    fn marker_from(&self, at: usize) -> (usize, u8) {
        let mut at = at + 1;
        while self.data.get(at) == Some(&0xFF) {
            at += 1;
        }
        match self.data.get(at) {
            Some(&m) => (at + 1, m),
            None => (at, 0),
        }
    }

    /// At the end of a restart interval: the restart marker that must come
    /// next, with only the last byte's padding bits (fewer than 8) left in
    /// hand. None if anything else is there.
    fn restart_marker(&self) -> Option<(usize, u8)> {
        if self.overread() || self.n - self.pad >= 8 {
            return None;
        }
        let m = match self.marker {
            Some(m) => m,
            None if self.data.get(self.pos) == Some(&0xFF) => self.marker_from(self.pos),
            None => return None,
        };
        (0xD0..=0xD7).contains(&m.1).then_some(m)
    }

    /// After the scan's last MCU: whether it ends as `jpeg_check` wants
    /// (fewer than 8 bits left in hand, then a marker that is not a restart
    /// marker, or the data's end), and where its data ends (the `FF` of that
    /// marker, or the data's end).
    fn last_end(&self) -> (bool, usize) {
        if self.overread() || self.n - self.pad >= 8 {
            return (false, self.data.len());
        }
        let (after, m) = match self.marker {
            Some(m) => m,
            None if self.pos >= self.data.len() => return (true, self.data.len()),
            None if self.data[self.pos] == 0xFF => self.marker_from(self.pos),
            // Whole bytes left before the marker: damage, or the check's to say.
            None => return (false, self.data.len()),
        };
        // (0: the data ends in fill bytes, or `FF 00` follows them: the check's to say.)
        if m == 0 || (0xD0..=0xD7).contains(&m) {
            return (false, self.data.len());
        }
        (true, after - 2)
    }

    #[inline(always)]
    fn peek(&self) -> usize {
        (self.hold >> (64 - LOOK)) as usize
    }

    #[inline(always)]
    fn skip(&mut self, bits: u32) {
        self.hold <<= bits;
        self.n -= bits;
    }

    #[inline(always)]
    fn get(&mut self, bits: u32) -> i32 {
        let v = (self.hold >> 32 >> (32 - bits)) as i32;
        self.skip(bits);
        v
    }

    /// A code longer than LOOK bits: its symbol, None if no code starts so.
    #[cold]
    fn long(&mut self, t: &Table) -> Option<u8> {
        for len in LOOK as usize + 1..=16 {
            let code = (self.hold >> (64 - len)) as i32;
            if code <= t.max[len] {
                self.skip(len as u32);
                return Some(t.vals[(t.first[len] + code - t.min[len]) as usize]);
            }
        }
        None
    }

    /// The next code's symbol (no value read), at least 32 bits in hand.
    #[inline(always)]
    fn symbol(&mut self, t: &Table, e: u32) -> Option<u8> {
        if e != 0 {
            self.skip(e & 0xFF);
            Some((e >> 16) as u8)
        } else {
            self.long(t)
        }
    }

    /// Whether bits were handed out from past the data's end (or a marker).
    fn overread(&self) -> bool {
        self.n < self.pad
    }

    /// One block: DC (added to `pred`) and AC coefficients, natural order,
    /// into `out` (zeroed by the caller). None on anything but clean data.
    #[inline(always)]
    fn block(&mut self, dc: &Table, ac: &Table, pred: &mut i32, out: &mut [i16; 64]) -> Option<()> {
        self.fill();
        let e = dc.fast[self.peek()];
        let diff = if e & FULL != 0 {
            self.skip(e & 0xFF);
            (e as i32) >> 16
        } else {
            let size = self.symbol(dc, e)? as u32;
            if size > 11 {
                return None;
            }
            let bits = self.get(size);
            extend(bits, size)
        };
        *pred = pred.wrapping_add(diff);
        out[0] = i16::try_from(*pred).ok()?;
        let mut k = 1usize;
        while k < 64 {
            if self.n < 32 {
                self.fill();
            }
            let e = ac.fast[self.peek()];
            if e & FULL != 0 {
                k += ((e >> 12) & 15) as usize;
                if k > 63 {
                    return None;
                }
                self.skip(e & 0xFF);
                out[NATURAL[k] as usize] = (e >> 16) as u16 as i16;
                k += 1;
            } else {
                let rs = self.symbol(ac, e)?;
                let (run, size) = ((rs >> 4) as usize, (rs & 15) as u32);
                if size == 0 {
                    if run != 15 {
                        break; // end of block
                    }
                    k += 16;
                    continue;
                }
                k += run;
                if k > 63 {
                    return None;
                }
                let bits = self.get(size);
                out[NATURAL[k] as usize] = extend(bits, size) as i16;
                k += 1;
            }
        }
        if k > 64 {
            return None; // a run of zeros past the block's last coefficient
        }
        Some(())
    }
}

/// What a scan's header says: the tables and, in scan order, each
/// component's frame index and tables.
pub struct Scan {
    dc: [Option<Table>; 4],
    ac: [Option<Table>; 4],
    /// (frame index, DC table, AC table), in the scan's order.
    pub(crate) comps: Vec<(usize, usize, usize)>,
    /// MCUs to a restart interval (0: none).
    restart: usize,
    /// Where the scan's data starts.
    start: usize,
}

/// The tables and the scan of the header ending at the first scan's data,
/// from `data` (the whole file). None for anything unexpected (a table
/// missing or bad, components that do not match the frame): zune decides.
pub fn parse_scan(data: &[u8]) -> Option<Scan> {
    let segs = segments(data).ok()?;
    let mut dc: [Option<Table>; 4] = Default::default();
    let mut ac: [Option<Table>; 4] = Default::default();
    let mut frame: Vec<u8> = Vec::new();
    let mut restart = 0usize;
    for s in &segs {
        let p = &data[s.start..s.end];
        match s.marker {
            0xC4 => {
                let mut p = p;
                while !p.is_empty() {
                    let (class, id) = ((p[0] >> 4) as usize, (p[0] & 15) as usize);
                    let counts = p.get(1..17)?;
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    let vals = p.get(17..17 + n)?;
                    if class > 1 || id > 3 || n > 256 {
                        return None;
                    }
                    let t = Table::new(counts, vals, class == 1)?;
                    if class == 0 {
                        dc[id] = Some(t);
                    } else {
                        ac[id] = Some(t);
                    }
                    p = &p[17 + n..];
                }
            }
            0xC0 | 0xC1 => {
                let n = *p.get(5)? as usize;
                frame = p.get(6..6 + 3 * n)?.chunks(3).map(|c| c[0]).collect();
            }
            0xDD => restart = u16::from_be_bytes([*p.first()?, *p.get(1)?]) as usize,
            0xDA => {
                let n = *p.first()? as usize;
                let comps = p.get(1..1 + 2 * n)?;
                let mut out = Vec::with_capacity(n);
                for c in comps.chunks(2) {
                    let index = frame.iter().position(|&id| id == c[0])?;
                    let (d, a) = ((c[1] >> 4) as usize, (c[1] & 15) as usize);
                    if d > 3 || a > 3 || dc[d].is_none() || ac[a].is_none() {
                        return None;
                    }
                    out.push((index, d, a));
                }
                return Some(Scan { dc, ac, comps: out, restart, start: s.end });
            }
            _ => {}
        }
    }
    None
}

/// Why stage one gave up (the caller leaves the file to zune).
pub type Refused = &'static str;

/// How stage one's walk of the scan ended, for the damage verdict
/// (PHASE4_DESIGN 6.6, decision 21): the facts `dfv_core`'s `jpeg_check`
/// looks at, so a load needs no second Huffman walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct End {
    /// The last interval ends as `jpeg_check` wants it to: fewer than 8 bits
    /// left over, then a marker that is not a restart marker (or the end of
    /// the data). Every interval before it ended where it must, at its
    /// restart marker, with fewer than 8 bits left (`restart_marker`), or
    /// stage one would have refused the scan. False: `jpeg_check` decides.
    pub clean: bool,
    /// Where the scan's data ends when `clean`: the `FF` of the marker after
    /// it (fill bytes before that `FF` are the data's), or the data's end.
    pub at: usize,
    /// MCUs decoded, and MCUs to an interval (all of them without a DRI).
    pub mcus: u64,
    pub restart: u64,
    /// Where the scan's data starts.
    pub start: usize,
}

/// Stage one: the scan of `data` (laid out as zune's `layout` says) into
/// `rows`, an MCU row at a time.
///
/// Ok means every MCU was decoded from clean data: each restart interval
/// ended where it must, at a restart marker. [`End`] says how the last one
/// ended (the damage verdict, decision 21).
pub fn decode(data: &[u8], scan: &Scan, layout: &CoeffLayout, rows: &mut dyn CoeffRows) -> Result<End, Refused> {
    decode_rows(data, scan, layout, &mut Walk::new(scan), 0..layout.mcu_y, rows)
}

/// How far a scan is read, between two MCU rows: all that the next goes by.
#[derive(Clone, Copy)]
pub(crate) struct Walk {
    /// (`Bits`, but for the data)
    pos: usize,
    hold: u64,
    n: u32,
    pad: u32,
    marker: Option<(usize, u8)>,
    preds: [i32; 4],
    /// MCUs left of the restart interval.
    todo: usize,
}

impl Walk {
    pub fn new(scan: &Scan) -> Walk {
        Walk { pos: scan.start, hold: 0, n: 0, pad: 0, marker: None, preds: [0; 4], todo: scan.restart }
    }

    /// The place in the file.
    pub fn at(&self) -> usize {
        self.pos
    }
}

/// `decode` for the MCU rows `which`, before the first of which `walk` stands;
/// it is taken past the last. ([`End`] is that of the scan if they are its last.)
pub(crate) fn decode_rows(
    data: &[u8],
    scan: &Scan,
    layout: &CoeffLayout,
    walk: &mut Walk,
    which: std::ops::Range<usize>,
    rows: &mut dyn CoeffRows,
) -> Result<End, Refused> {
    let n = layout.components.len();
    if scan.comps.len() != n || scan.comps.iter().any(|c| c.0 >= n) {
        return Err("the scan does not hold every component");
    }
    // Per scan component: frame index, tables, sampling.
    let comps: Vec<(usize, &Table, &Table, usize, usize)> = scan
        .comps
        .iter()
        .map(|&(i, d, a)| {
            let k = &layout.components[i];
            (i, scan.dc[d].as_ref().unwrap(), scan.ac[a].as_ref().unwrap(), k.h, k.v)
        })
        .collect();
    let Walk { pos, hold, n: held, pad, marker, mut preds, mut todo } = *walk;
    let mut bits = Bits { data, pos, hold, n: held, pad, marker };
    let (mcu_x, mcu_y) = (layout.mcu_x, layout.mcu_y);
    let total = mcu_x * mcu_y;
    let mut done = which.start * mcu_x;
    for row in which {
        let out = rows.begin(row);
        for (i, buf) in out.iter().enumerate().take(n) {
            if buf.len() != layout.row_len(i) {
                return Err("a coefficient row of the wrong size");
            }
        }
        for j in 0..mcu_x {
            for &(i, dc, ac, h, v) in &comps {
                let buf = &mut *out[i];
                for vs in 0..v {
                    for hs in 0..h {
                        let at = ((vs * h * mcu_x) + j * h + hs) * 64;
                        let block: &mut [i16; 64] = (&mut buf[at..at + 64]).try_into().unwrap();
                        block.fill(0);
                        bits.block(dc, ac, &mut preds[i], block).ok_or("the scan's data is damaged")?;
                    }
                }
            }
            done += 1;
            if scan.restart > 0 {
                todo -= 1;
                if todo == 0 && done < total {
                    // The interval must end here, at a restart marker.
                    let (after, _) = bits.restart_marker().ok_or("no restart marker where one must be")?;
                    bits = Bits::new(data, after);
                    preds = [0; 4];
                    todo = scan.restart;
                }
            }
        }
        drop(out);
        if bits.overread() {
            return Err("the scan's data runs out");
        }
        if !rows.end(row) {
            return Err("stopped");
        }
    }
    *walk = Walk { pos: bits.pos, hold: bits.hold, n: bits.n, pad: bits.pad, marker: bits.marker, preds, todo };
    let (clean, at) = bits.last_end();
    let restart = if scan.restart > 0 { scan.restart as u64 } else { total as u64 };
    Ok(End { clean, at, mcus: total as u64, restart, start: scan.start })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_as_libjpeg() {
        assert_eq!(extend(0, 0), 0);
        assert_eq!(extend(0, 1), -1);
        assert_eq!(extend(1, 1), 1);
        assert_eq!(extend(0b010, 3), -5);
        assert_eq!(extend(0b110, 3), 6);
        assert_eq!(extend(0, 11), -2047);
        assert_eq!(extend(2047, 11), 2047);
    }

    #[test]
    fn has_ff_finds_every_place() {
        assert!(!has_ff(0));
        assert!(!has_ff(0xFEFE_FEFE_FEFE_FEFE));
        for i in 0..8 {
            assert!(has_ff(0xFFu64 << (8 * i)), "byte {i}");
            assert!(has_ff(0x0102_0304_0506_0708 | 0xFFu64 << (8 * i)), "byte {i}");
        }
    }

    /// Bits through stuffing, a marker and the end.
    #[test]
    fn bits_take_out_stuffing_and_stop_at_markers() {
        let data = [0x12, 0xFF, 0x00, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0, 0x11, 0xFF, 0xD9];
        let mut b = Bits::new(&data, 0);
        let mut got = Vec::new();
        for _ in 0..13 {
            b.fill();
            got.push(b.get(8) as u8);
        }
        assert_eq!(got, [0x12, 0xFF, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0, 0x11, 0, 0, 0]);
        assert_eq!(b.marker, Some((13, 0xD9)));
        assert!(b.overread());
        // Fill bytes before the marker.
        let data = [0xAB, 0xFF, 0xFF, 0xD0, 0x01];
        let mut b = Bits::new(&data, 0);
        b.fill();
        assert_eq!(b.get(8), 0xAB);
        assert_eq!(b.marker, Some((4, 0xD0)));
        assert!(!b.overread());
        assert_eq!(b.restart_marker(), Some((4, 0xD0)));
        b.skip(8);
        assert!(b.overread());
        // The fast road, 8 bytes at a time, from any bit count.
        let data: Vec<u8> = (0..64u8).collect();
        let mut b = Bits::new(&data, 0);
        let mut got = Vec::new();
        for i in 0..200 {
            b.fill();
            let k = (i % 7 + 1) as u32;
            got.push((b.get(k) as u32, k));
        }
        let mut all = 0u128;
        let mut nbits = 0;
        let want: Vec<u32> = got
            .iter()
            .map(|&(_, k)| {
                // The k bits at `nbits` of the byte string.
                let mut v = 0u32;
                for _ in 0..k {
                    let byte = data.get(nbits / 8).copied().unwrap_or(0);
                    v = v << 1 | ((byte >> (7 - nbits % 8)) & 1) as u32;
                    nbits += 1;
                }
                all += 1;
                v
            })
            .collect();
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), want);
        assert!(all > 0);
    }

    /// The fast entries give what the codes and their bits give.
    #[test]
    fn fast_entries() {
        // The standard luminance AC table (K.5).
        let counts = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7D];
        let mut vals = vec![0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07];
        vals.resize(162, 0xFA); // the rest are long codes
        let t = Table::new(&counts, &vals, true).unwrap();
        // "00" is 0x01 (run 0, size 1); then 1 bit: 1 -> +1, 0 -> -1.
        let e = t.fast[0b001 << (LOOK - 3)];
        assert_eq!((e & FULL, e & 0xFF, (e >> 12) & 15, (e as i32) >> 16), (FULL, 3, 0, 1));
        let e = t.fast[0b000 << (LOOK - 3)];
        assert_eq!(((e & 0xFF), (e as i32) >> 16), (3, -1));
        // "1010" is 0x00, end of block: no value.
        let e = t.fast[0b1010 << (LOOK - 4)];
        assert_eq!((e & FULL, e & 0xFF, (e >> 16) & 0xFF), (0, 4, 0x00));
        // "11011" is 0x12 (run 1, size 2); then "10": +2.
        let e = t.fast[0b11011_10 << (LOOK - 7)];
        assert_eq!((e & FULL, e & 0xFF, (e >> 12) & 15, (e as i32) >> 16), (FULL, 7, 1, 2));
        // ... and "01": -2.
        let e = t.fast[0b11011_01 << (LOOK - 7)];
        assert_eq!((e & 0xFF, (e as i32) >> 16), (7, -2));
        assert!(Table::new(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[1, 2, 3], true).is_none());
    }
}
