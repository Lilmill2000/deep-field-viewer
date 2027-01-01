//! TIFF LZW (compression 5), decoded as imagecodecs' `lzw_decode(data, out=n)`
//! decodes it for tifffile (checked against imagecodecs 2026.11.11):
//!
//! - codes are MSB-first, 9 to 12 bits wide; 256 clears the table and 257
//!   ends the data; the width steps up one code early (when the next free
//!   code reaches 511, 1023 and 2047);
//! - the data must start with a clear code; a code above the next free one
//!   (or above 255 straight after a clear) is damage;
//! - the data may end without an end code, even inside a code: what was
//!   decoded until then is the answer;
//! - output past `out.len()` is dropped without an error;
//! - once the table is full (4096 codes) codes go on being read without
//!   new entries until the next clear.
//!
//! "Old-style" LZW, written before TIFF 6, is told apart as libtiff and
//! imagecodecs tell it (`old_style`: a first byte of 0 and a second byte
//! with its low bit set) and decoded as they decode it (libtiff's
//! `LZWDecodeCompat`; P5-7, PHASE5_DESIGN 4.8): codes LSB-first, and the
//! width steps up one code later, when the next free code reaches 512, 1024
//! and 2048 (found on imagecodecs 2026.11.11: of the step points one code
//! either side, only this one decodes an encoder's stream). The other rules
//! are the same.
//!
//! Every string the table holds was written to the output once already. One
//! of up to 7 bytes is kept in its entry all the same (P6-R5y): most of a
//! photograph's are that short, and writing one is a store of 8 bytes, with
//! nothing read back that was written a moment ago. Of a longer one the entry
//! says where that copy starts and how long it is.

/// Why LZW data could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LzwError {
    /// The data does not start with a clear code (imagecodecs' IMCD_LZW_INVALID).
    NoClear,
    /// A code that is not in the table yet (IMCD_LZW_CORRUPT).
    Corrupt,
    /// `decode_until` was told to stop.
    Stopped,
    /// A `Stream` found no room.
    Memory,
}

impl std::fmt::Display for LzwError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            LzwError::NoClear => "the LZW data does not start with a clear code",
            LzwError::Corrupt => "the LZW data uses a code not yet in its table",
            LzwError::Stopped => "stopped",
            LzwError::Memory => super::jpeg::NO_ROOM,
        })
    }
}

const CLEAR: usize = 256;
const EOI: usize = 257;
const FIRST: usize = 258;
const TABLE: usize = 4096;

/// Whether `data` is old-style (LSB-first) LZW.
pub fn old_style(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0 && data[1] & 1 != 0
}

/// Decode `data` into `out`; the answer is how many bytes were written. What
/// lies in `out` behind them is anything.
pub fn decode(data: &[u8], out: &mut [u8]) -> Result<usize, LzwError> {
    decode_until(data, out, || false)
}

/// The same, asking `stop` whenever the table starts anew: every 4,096 codes or so.
pub(super) fn decode_until(data: &[u8], out: &mut [u8], stop: impl Fn() -> bool) -> Result<usize, LzwError> {
    if data.is_empty() {
        return Ok(0);
    }
    if data.len() == 1 {
        // Too short to hold a clear code: imagecodecs' IMCD_LZW_INVALID
        // (found by the piece-by-piece comparison in tests/tiff.rs, 2026-12-21).
        return Err(LzwError::NoClear);
    }
    let (mut codes, mut pos) = (Codes::new(data), 0);
    loop {
        match codes.run(data, out, &mut pos, usize::MAX)? {
            Pause::Clear if stop() => return Err(LzwError::Stopped),
            Pause::Clear => {}
            Pause::Full => return Ok(out.len()),
            Pause::End | Pause::Until => return Ok(pos),
        }
    }
}

// An entry of the table, with a string of up to 7 bytes: the string from the
// lowest byte on, zeros behind it, and in the top byte its length. A longer
// one: its first byte, then from bit 8 on where it starts in the output (from
// where the table started anew: at most 3,838 strings, each one byte longer
// than any before, are 7.4 million bytes), from bit 36 on its length, bits 48
// to 55 are anything, and the top bit is set.
const ONE: u64 = 1 << 56;
const SEVEN: u64 = 7 * ONE;
const LONG: u64 = 1 << 63;
/// The entry of the codes that stand for no string.
const NONE: u64 = u64::MAX;

fn length(e: u64) -> usize {
    (if e < LONG { e >> 56 } else { e >> 36 & 0xFFF }) as usize
}

fn start(e: u64) -> usize {
    (e >> 8 & 0xFF_FFFF) as usize
}

/// The entry of `e`'s string, written `at` bytes behind the table's start, and
/// a byte more, which is still to be put in at the bit told.
fn longer(e: u64, at: usize) -> (u64, u32) {
    if e < SEVEN {
        (e + ONE, (e >> 53) as u32)
    } else {
        (LONG | (length(e) as u64 + 1) << 36 | (at as u64) << 8 | e & 0xFF, 48)
    }
}

/// The next byte `b` in the entry that `longer` began.
#[inline(always)]
fn and_byte((e, bit): (u64, u32), b: u64) -> u64 {
    e | (b & 0xFF) << bit
}

/// Why `Codes::run` came back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pause {
    /// A clear code was read: the table has started anew.
    Clear,
    /// The data ends, or its end code was read.
    End,
    /// The output is full, and there is more.
    Full,
    /// As many bytes are there as were asked for.
    Until,
}

/// Where the decoding is.
struct Codes {
    old: bool,
    /// Bits read.
    bit: u64,
    width: u32,
    /// The code of the next entry.
    next: usize,
    table: [u64; TABLE],
    /// The next entry without its last byte (`longer`); None straight after a clear.
    begun: Option<(u64, u32)>,
    /// Where in the output the table started anew.
    base: usize,
    /// How far from there the table's strings go, once it is full.
    kept: usize,
    first: bool,
}

impl Codes {
    fn new(data: &[u8]) -> Codes {
        let mut table = [0; TABLE];
        for (b, e) in table[..256].iter_mut().enumerate() {
            *e = ONE | b as u64;
        }
        table[CLEAR..FIRST].fill(NONE);
        Codes { old: old_style(data), bit: 0, width: 9, next: FIRST, table, begun: None, base: 0, kept: 0, first: true }
    }

    /// The next free code at which codes of `width` bits end: the table is
    /// full there, or they get longer.
    fn border(&self, width: u32) -> usize {
        // (The step up comes one code early, but in old-style data.)
        if width == 12 { TABLE } else { (1 << width) - usize::from(!self.old) }
    }

    /// The next code, if the data has all its bits.
    fn code(&self, data: &[u8]) -> Option<usize> {
        let (at, off) = ((self.bit >> 3) as usize, (self.bit & 7) as u32);
        if (data.len() - at) as u64 * 8 < (off + self.width) as u64 {
            return None;
        }
        let b = |k: usize| data.get(at + k).map_or(0, |&b| b as u32);
        let code = if self.old { (b(0) | b(1) << 8 | b(2) << 16) >> off } else { (b(0) << 16 | b(1) << 8 | b(2)) >> (24 - off - self.width) };
        Some(code as usize & ((1 << self.width) - 1))
    }

    /// Decodes to `out[*pos..]` until there is a reason not to go on (`Pause`);
    /// once `until` is reached no code is read any more.
    fn run(&mut self, data: &[u8], out: &mut [u8], pos: &mut usize, until: usize) -> Result<Pause, LzwError> {
        loop {
            // All but a few codes are read there; what it has no answer to it leaves
            // to the lines below, a code at a time.
            if self.begun.is_some() {
                self.quick(data, out, pos, until);
            }
            if *pos >= until {
                return Ok(Pause::Until);
            }
            let Some(code) = self.code(data) else { return Ok(Pause::End) };
            self.bit += self.width as u64;
            if std::mem::take(&mut self.first) && code != CLEAR {
                return Err(LzwError::NoClear);
            }
            if code == EOI {
                return Ok(Pause::End);
            }
            if code == CLEAR {
                (self.width, self.next, self.begun, self.base) = (9, FIRST, None, *pos);
                return Ok(Pause::Clear);
            }
            let again = code == self.next && self.next < TABLE;
            let e = match self.begun {
                // Straight after a clear: a literal byte only.
                None if code > 255 => return Err(LzwError::Corrupt),
                // (The last string and its own first byte.)
                Some(begun) if again => and_byte(begun, begun.0),
                _ if code >= self.next => return Err(LzwError::Corrupt),
                _ => self.table[code],
            };
            if let (Some(begun), true) = (self.begun, self.next < TABLE) {
                self.table[self.next] = and_byte(begun, e);
                self.next += 1;
                self.at_border(*pos);
            }
            let (len, room) = (length(e), out.len() - *pos);
            let n = len.min(room);
            if e < LONG {
                out[*pos..*pos + n].copy_from_slice(&e.to_le_bytes()[..n]);
            } else {
                let from = self.base + start(e);
                out.copy_within(from..from + n.min(len - 1), *pos);
                if n == len {
                    // (Of the last string and its own first byte that one is only there now.)
                    out[*pos + len - 1] = if again { e as u8 } else { out[from + len - 1] };
                }
            }
            if n < len {
                return Ok(Pause::Full);
            }
            self.begun = Some(longer(e, *pos - self.base));
            *pos += len;
        }
    }

    /// After an entry was made, with the string that starts at `last`.
    fn at_border(&mut self, last: usize) {
        if self.next == self.border(self.width) {
            if self.width < 12 {
                self.width += 1;
            } else {
                // (The last entry's string ends with the byte there.)
                self.kept = last + 1;
            }
        }
    }

    fn quick(&mut self, data: &[u8], out: &mut [u8], pos: &mut usize, until: usize) {
        let full = self.next == TABLE;
        match (self.width, self.old) {
            (9, false) => self.codes::<9, 6, false, false>(data, out, pos, until),
            (10, false) => self.codes::<10, 5, false, false>(data, out, pos, until),
            (11, false) => self.codes::<11, 5, false, false>(data, out, pos, until),
            (_, false) if full => self.codes::<12, 4, false, true>(data, out, pos, until),
            (_, false) => self.codes::<12, 4, false, false>(data, out, pos, until),
            (9, true) => self.codes::<9, 6, true, false>(data, out, pos, until),
            (10, true) => self.codes::<10, 5, true, false>(data, out, pos, until),
            (11, true) => self.codes::<11, 5, true, false>(data, out, pos, until),
            (_, true) if full => self.codes::<12, 4, true, true>(data, out, pos, until),
            (_, true) => self.codes::<12, 4, true, false>(data, out, pos, until),
        }
    }

    /// Codes of `W` bits, `K` at a time, as long as they stay as wide, the data has
    /// 8 bytes more and the output 64. It ends before a code that stands for no
    /// string, that the table hasn't got, or whose string might not fit.
    /// `FULL`: no entries are made any more.
    #[inline(never)]
    fn codes<const W: u32, const K: usize, const OLD: bool, const FULL: bool>(&mut self, data: &[u8], out: &mut [u8], pos: &mut usize, until: usize) {
        const { assert!(K as u32 * W <= 57 && K <= 6) };
        let Some((mut begun, mut byte)) = self.begun else { return };
        let (mut at, mut bit, mut next, mut last) = (*pos, self.bit, self.next, *pos);
        let border = self.border(W);
        let (data_to, room_to) = (data.len().saturating_sub(7) as u64 * 8, until.min(out.len().saturating_sub(63)));
        let (from, to, table) = (data.as_ptr(), out.as_mut_ptr(), self.table.as_mut_ptr());
        'all: while bit < data_to && at < room_to && (FULL || border - next >= K) {
            debug_assert!((bit >> 3) as usize + 8 <= data.len());
            // SAFETY: `bit < data_to`: 8 bytes are there.
            let eight = unsafe { (from.add((bit >> 3) as usize) as *const u64).read_unaligned() };
            let eight = if OLD { u64::from_le(eight) >> (bit & 7) } else { u64::from_be(eight) << (bit & 7) };
            for k in 0..K as u32 {
                let code = (if OLD { eight >> (W * k) } else { eight >> (64 - W * (k + 1)) }) as usize & ((1 << W) - 1);
                let again = !FULL && code == next;
                let e = if code < next {
                    // SAFETY: `next` is at most TABLE.
                    unsafe { *table.add(code) }
                } else if again {
                    and_byte((begun, byte), begun)
                } else {
                    bit += (k * W) as u64;
                    break 'all;
                };
                let len;
                debug_assert!(next < TABLE + usize::from(FULL) && (e >= LONG || at + 8 <= out.len()));
                if e < SEVEN {
                    // SAFETY: before the first of these codes 64 bytes were free, and after
                    // each long string; short ones take 6 of them at most, five times.
                    unsafe { (to.add(at) as *mut u64).write_unaligned(e.to_le()) };
                    len = (e >> 56) as usize;
                } else {
                    if e == NONE {
                        bit += (k * W) as u64;
                        break 'all;
                    }
                    len = length(e);
                    if e < LONG {
                        // SAFETY: as above.
                        unsafe { (to.add(at) as *mut u64).write_unaligned(e.to_le()) };
                    } else {
                        if out.len() - at < len + 16 {
                            bit += (k * W) as u64;
                            break 'all;
                        }
                        // SAFETY: the string starts before `at`, and 16 bytes at a time, the last of
                        // them begun before its end, it and its copy end where `out` does or before.
                        unsafe {
                            let (s, d) = (to.add(self.base + start(e)), to.add(at));
                            debug_assert!(self.base + start(e) + len <= at + usize::from(again));
                            let mut n = 0;
                            while n < len {
                                let some = (s.add(n) as *const [u8; 16]).read();
                                (d.add(n) as *mut [u8; 16]).write(some);
                                n += 16;
                            }
                            // (Of the last string and its own first byte that one wasn't there yet.)
                            if again {
                                *d.add(len - 1) = e as u8;
                            }
                        }
                    }
                }
                if !FULL {
                    // SAFETY: there was room for K entries.
                    unsafe { *table.add(next) = and_byte((begun, byte), e) };
                    next += 1;
                    (begun, byte) = longer(e, at - self.base);
                    last = at;
                }
                at += len;
                if e >= SEVEN && at >= room_to {
                    bit += ((k + 1) * W) as u64;
                    break 'all;
                }
            }
            bit += K as u64 * W as u64;
        }
        (*pos, self.bit) = (at, bit);
        if next > self.next {
            (self.next, self.begun) = (next, Some((begun, byte)));
            self.at_border(last);
        }
    }
}

/// LZW data decoded a part at a time, to the same bytes and errors as
/// `decode`. The strings of its table lie in a room of its own: what `read`
/// gives is the caller's to change.
pub(super) struct Stream<'a> {
    data: &'a [u8],
    codes: Codes,
    /// The output since the table started anew: `made` bytes, `given` of them
    /// handed on. Once the table is full only the first `kept` are looked at again.
    room: Vec<u8>,
    made: usize,
    given: usize,
    /// A clear code was read, and not all before it is handed on.
    clear: bool,
    ended: bool,
}

/// Bytes decoded between two looks at what was asked for.
const AHEAD: usize = 64 << 10;

impl<'a> Stream<'a> {
    /// The bytes that it holds at most: a table's strings, each one longer than
    /// the last, and `AHEAD`.
    pub(super) const HOLDS: u64 = ((TABLE * TABLE / 2 + AHEAD + 2 * TABLE) + 8 * TABLE) as u64;

    pub(super) fn new(data: &'a [u8]) -> Result<Stream<'a>, LzwError> {
        if data.len() == 1 {
            return Err(LzwError::NoClear);
        }
        Ok(Stream { data, codes: Codes::new(data), room: Vec::new(), made: 0, given: 0, clear: false, ended: data.is_empty() })
    }

    /// The next bytes, `out` full of them; fewer where the data ends.
    pub(super) fn read(&mut self, out: &mut [u8]) -> Result<usize, LzwError> {
        let mut n = 0;
        loop {
            let some = (self.made - self.given).min(out.len() - n);
            out[n..n + some].copy_from_slice(&self.room[self.given..self.given + some]);
            self.given += some;
            n += some;
            if n == out.len() || (self.ended && self.given == self.made) {
                return Ok(n);
            }
            self.more((out.len() - n).min(AHEAD))?;
        }
    }

    /// After the last `read`: the next code, which no byte is wanted of, is looked at.
    pub(super) fn end(mut self) -> Result<(), LzwError> {
        if self.given < self.made || self.ended {
            return Ok(());
        }
        self.read(&mut [0]).map(|_| ())
    }

    /// Decodes some `goal` bytes more, or up to where the table starts anew.
    /// All before was handed on.
    fn more(&mut self, goal: usize) -> Result<(), LzwError> {
        if std::mem::take(&mut self.clear) {
            (self.made, self.given, self.codes.base) = (0, 0, 0);
        } else if self.codes.next == TABLE {
            // Nothing is added to the table any more.
            (self.made, self.given) = (self.codes.kept, self.codes.kept);
        }
        let until = self.made + goal;
        // (A string is no longer than the table has codes.)
        if self.room.len() < until + 2 * TABLE {
            let n = (until + 2 * TABLE).max((self.room.len() * 2).min(Self::HOLDS as usize - 8 * TABLE));
            self.room.try_reserve_exact(n - self.room.len()).map_err(|_| LzwError::Memory)?;
            self.room.resize(n, 0);
        }
        match self.codes.run(self.data, &mut self.room, &mut self.made, until)? {
            Pause::Clear => self.clear = true,
            Pause::End => self.ended = true,
            // (There is always room for a string.)
            Pause::Until | Pause::Full => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAR: u32 = super::CLEAR as u32;
    const EOI: u32 = super::EOI as u32;
    const FIRST: u32 = super::FIRST as u32;

    /// Codes packed MSB-first, with the decoder's own widths.
    fn pack(codes: &[u32]) -> Vec<u8> {
        let (mut out, mut acc, mut bits) = (Vec::new(), 0u64, 0u32);
        let (mut width, mut next, mut fresh) = (9u32, FIRST, true);
        for &c in codes {
            acc = (acc << width) | c as u64;
            bits += width;
            while bits >= 8 {
                out.push((acc >> (bits - 8)) as u8);
                bits -= 8;
            }
            if c == CLEAR {
                width = 9;
                next = FIRST;
                fresh = true;
            } else if fresh {
                fresh = false;
            } else if next < 4096 {
                next += 1;
                if next + 1 == 1 << width && width < 12 {
                    width += 1;
                }
            }
        }
        if bits > 0 {
            out.push((acc << (8 - bits)) as u8);
        }
        out
    }

    fn run(codes: &[u32], cap: usize) -> Result<Vec<u8>, LzwError> {
        let mut out = vec![0u8; cap];
        let n = decode(&pack(codes), &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    #[test]
    fn literals_entries_and_kwkwk() {
        // A B AB(258) AB A? : 65 66 258 260 (260 = next at that point: "ABA")
        assert_eq!(run(&[256, 65, 66, 258, 260, 257], 100).unwrap(), b"ABABABA");
        assert_eq!(run(&[256, 65, 258, 257], 100).unwrap(), b"AAA");
    }

    #[test]
    fn imagecodecs_rules() {
        assert_eq!(decode(&[], &mut [0u8; 4]), Ok(0));
        assert_eq!(run(&[65, 66], 10), Err(LzwError::NoClear));
        for one in [0x14u8, 0x80, 0x00] {
            assert_eq!(decode(&[one], &mut [0u8; 8]), Err(LzwError::NoClear));
        }
        assert_eq!(decode(&[0x80, 0x00], &mut [0u8; 8]), Ok(0));
        assert_eq!(run(&[256, 258], 10), Err(LzwError::Corrupt));
        assert_eq!(run(&[256, 65, 260], 10), Err(LzwError::Corrupt));
        assert_eq!(run(&[256, 257, 65], 10).unwrap(), b"");
        // No end code, and output cut at the cap without an error.
        assert_eq!(run(&[256, 65, 66, 67], 10).unwrap(), b"ABC");
        assert_eq!(run(&[256, 65, 66, 258, 260], 4).unwrap(), b"ABAB");
        assert!(old_style(&[0, 1, 2]));
        assert!(!old_style(&[0x80, 0]));
        assert!(!old_style(&[0, 0]));
    }

    /// Codes packed LSB-first, the width stepping up one code later
    /// (old-style LZW).
    fn pack_old(codes: &[u32]) -> Vec<u8> {
        let (mut out, mut acc, mut bits) = (Vec::new(), 0u64, 0u32);
        let (mut width, mut next, mut fresh) = (9u32, FIRST, true);
        for &c in codes {
            acc |= (c as u64) << bits;
            bits += width;
            while bits >= 8 {
                out.push(acc as u8);
                acc >>= 8;
                bits -= 8;
            }
            if c == CLEAR {
                width = 9;
                next = FIRST;
                fresh = true;
            } else if fresh {
                fresh = false;
            } else if next < 4096 {
                next += 1;
                if next == 1 << width && width < 12 {
                    width += 1;
                }
            }
        }
        if bits > 0 {
            out.push(acc as u8);
        }
        out
    }

    #[test]
    fn old_style_codes_are_lsb_first_and_step_up_late() {
        let mut out = vec![0u8; 100];
        let data = pack_old(&[256, 65, 66, 258, 260, 257]);
        assert!(old_style(&data));
        assert_eq!(decode(&data, &mut out), Ok(7));
        assert_eq!(&out[..7], b"ABABABA");
        // Past 512 codes: 10-bit codes from the code after next reaches 512.
        let mut codes = vec![256u32];
        let mut want = Vec::new();
        for k in 0..1500 {
            let c = (k % 3) as u32 + 1;
            codes.push(c);
            want.push(c as u8);
        }
        codes.push(257);
        let mut out = vec![0u8; 2000];
        let data = pack_old(&codes);
        assert!(old_style(&data));
        assert_eq!(decode(&data, &mut out), Ok(want.len()));
        assert_eq!(&out[..want.len()], &want[..]);
    }

    #[test]
    fn widths_step_up_early_and_the_table_fills() {
        // 4000 literals after one clear: the table fills and decoding goes on.
        let mut codes = vec![256u32];
        let mut want = Vec::new();
        for k in 0..4000 {
            let c = if k % 2 == 1 { 66 } else { 65 };
            codes.push(c);
            want.push(c as u8);
        }
        assert_eq!(run(&codes, 100_000).unwrap(), want);
    }

    /// The decoder as it was until P6-R5y: a code at a time, and no byte written behind the answer's.
    fn by_the_book(data: &[u8], out: &mut [u8]) -> Result<usize, LzwError> {
        if data.is_empty() {
            return Ok(0);
        }
        if data.len() == 1 {
            return Err(LzwError::NoClear);
        }
        // (start in `out`, length) of codes FIRST..TABLE. Starts are full
        // output positions: a piece can be over 4 GiB, and a u32 start would
        // wrap there and copy the wrong bytes (lengths stay under 4097).
        let mut start = [0usize; TABLE];
        let mut len = [0u32; TABLE];
        let cap = out.len();
        let mut pos = 0usize;
        let old = old_style(data);
        // The step up comes when the next free code is this far below a power of two.
        let early = if old { 0 } else { 1 };
        // Bits not yet used: the top of `acc`'s low `bits` bits (MSB-first), or
        // its lowest `bits` bits (old-style, LSB-first).
        let (mut acc, mut bits, mut at) = (0u64, 0u32, 0usize);
        let mut width = 9u32;
        let mut next = FIRST;
        // The previous code's string in `out`, None straight after a clear.
        let mut prev: Option<(usize, usize)> = None;
        let mut first = true;
        loop {
            if bits < width {
                // Refill: whole bytes, up to 56 bits held.
                while bits <= 56 && at < data.len() {
                    if old {
                        acc |= (data[at] as u64) << bits;
                    } else {
                        acc = (acc << 8) | data[at] as u64;
                    }
                    at += 1;
                    bits += 8;
                }
                if bits < width {
                    break; // the data ends (inside a code, or between codes)
                }
            }
            let code = if old {
                let c = (acc & ((1u64 << width) - 1)) as u32;
                acc >>= width;
                c
            } else {
                ((acc >> (bits - width)) & ((1u64 << width) - 1)) as u32
            };
            bits -= width;
            if first {
                if code != CLEAR {
                    return Err(LzwError::NoClear);
                }
                first = false;
            }
            if code == EOI {
                break;
            }
            if code == CLEAR {
                width = 9;
                next = FIRST;
                prev = None;
                continue;
            }
            let Some((p_start, p_len)) = prev else {
                // Straight after a clear: a literal byte only.
                if code > 255 {
                    return Err(LzwError::Corrupt);
                }
                if pos >= cap {
                    return Ok(cap);
                }
                out[pos] = code as u8;
                prev = Some((pos, 1));
                pos += 1;
                continue;
            };
            // The string for `code`, as (where it starts in `out`, its length);
            // for code == next it is prev's string and prev's first byte.
            let (s_start, s_len) = if code < 256 {
                (usize::MAX, 1)
            } else if code < next {
                (start[code as usize], len[code as usize] as usize)
            } else if code == next && next < TABLE as u32 {
                (p_start, p_len + 1)
            } else if code == next {
                // The table is full and the code is past it.
                return Err(LzwError::Corrupt);
            } else {
                return Err(LzwError::Corrupt);
            };
            // A new entry: prev's string and the first byte of this one. Its
            // bytes are where prev's string was written, plus the byte after it.
            if next < TABLE as u32 {
                start[next as usize] = p_start;
                len[next as usize] = (p_len + 1) as u32;
                next += 1;
                if next + early == 1 << width && width < 12 {
                    width += 1;
                }
            }
            // Write the string.
            if code < 256 {
                if pos >= cap {
                    return Ok(cap);
                }
                out[pos] = code as u8;
                prev = Some((pos, 1));
                pos += 1;
                continue;
            }
            let room = cap - pos;
            let n = s_len.min(room);
            if s_start + s_len <= pos {
                // Written before: one copy.
                if n <= 16 {
                    for k in 0..n {
                        out[pos + k] = out[s_start + k];
                    }
                } else {
                    out.copy_within(s_start..s_start + n, pos);
                }
            } else {
                // code == next: the string ends with its own first byte, which
                // is written by the time it is read (a forward byte copy).
                for k in 0..n {
                    out[pos + k] = out[s_start + k];
                }
            }
            if n < s_len {
                return Ok(cap);
            }
            prev = Some((pos, s_len));
            pos += s_len;
        }
        Ok(pos)
    }

    /// Numbers that are the same each time.
    fn numbers(seed: u32) -> impl FnMut(u32) -> u32 {
        let mut state = seed as u64;
        move |n| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as u32 % n
        }
    }

    /// `decode` against the book's: the same answer and bytes, none written behind `room`.
    fn compare(data: &[u8], room: usize, what: &str) -> Result<usize, LzwError> {
        let (mut want, mut got) = (vec![0u8; room], vec![7u8; room + 80]);
        let n = by_the_book(data, &mut want);
        assert_eq!(decode(data, &mut got[..room]), n, "{what}");
        assert!(got[room..].iter().all(|&b| b == 7), "{what}: written behind the end");
        assert!(n.is_err() || got[..n.unwrap()] == want[..n.unwrap()], "{what}");
        n
    }

    /// Codes in any order, a wrong one now and then: what comes of them is the
    /// book's, at once and a part at a time, in rooms of any size.
    #[test]
    fn a_part_at_a_time_is_the_same() {
        let mut any = numbers(7);
        let mut failed = 0;
        for round in 0..400 {
            let (mut codes, mut next, mut fresh) = (vec![CLEAR], FIRST, true);
            for _ in 0..[20, 700, 9000][round % 3] {
                let code = match any(1000) {
                    0 if round % 4 != 0 => CLEAR,
                    1 if round % 5 == 0 => next + 1 + any(9),
                    2 if round % 7 == 0 => EOI,
                    k if fresh || k < 300 => any(256),
                    // (Long strings, by the newest ones.)
                    k if k < 600 => next.min(4095),
                    _ if next > FIRST => FIRST + any(next - FIRST),
                    _ => 65,
                };
                codes.push(code.min(4095));
                (next, fresh) = if code == CLEAR { (FIRST, true) } else if fresh { (next, false) } else { ((next + 1).min(4096), false) };
            }
            if round % 2 == 0 {
                codes.push(EOI);
            }
            for data in [pack(&codes), pack_old(&codes)] {
                let mut whole = vec![0u8; 1 + any(3_000_000) as usize];
                let n = decode(&data, &mut whole);
                assert_eq!(compare(&data, whole.len(), "all"), n, "round {round}");
                if let Ok(n) = n {
                    // (Just enough room, a little less, a little more.)
                    for room in [n, n.saturating_sub(1 + any(70) as usize), n + any(70) as usize] {
                        let _ = compare(&data, room, "to the end");
                    }
                }
                let mut parts = vec![0u8; whole.len()];
                let got = (|| {
                    let (mut s, mut at) = (Stream::new(&data)?, 0);
                    while at < parts.len() {
                        let some = (1 + any([10, 5000, 400_000][round % 3]) as usize).min(parts.len() - at);
                        let read = s.read(&mut parts[at..at + some])?;
                        assert!(s.room.len() as u64 + 8 * TABLE as u64 <= Stream::HOLDS);
                        at += read;
                        if read < some {
                            break;
                        }
                    }
                    s.end().map(|()| at)
                })();
                assert_eq!(got, n, "round {round}");
                failed += n.is_err() as u32;
                assert!(n.is_err() || whole[..n.unwrap()] == parts[..n.unwrap()], "round {round}");
            }
        }
        assert!((50..700).contains(&failed), "{failed} of 800 failed");
    }

    /// Streams with bytes changed, cut short, or never any LZW at all: the book's
    /// answer. `DFV_LZW_ROUNDS` for more of them (P6-R5y ran 18 million, with overflow and debug checks).
    #[test]
    fn damaged_data_as_by_the_book() {
        let rounds = std::env::var("DFV_LZW_ROUNDS").ok().and_then(|n| n.parse().ok()).unwrap_or(4000);
        let mut any = numbers(rounds);
        let mut sound = 0;
        for round in 0..rounds {
            // A picture of a kind: few colours or many, and runs.
            let (colours, runs) = ([2, 9, 256][round as usize % 3], 1 + any(40));
            let mut from = Vec::new();
            for _ in 0..1 + any(6000) / runs {
                let b = any(colours) as u8;
                from.resize(from.len() + 1 + any(runs) as usize, b);
            }
            let mut data = Vec::new();
            crate::export::lzw::encode(&from, &mut data);
            if round % 4 == 1 {
                data = codes_of(&data, &mut any);
            }
            for _ in 0..[0, 1, 3, 200][any(4) as usize] {
                let at = any(data.len() as u32) as usize;
                data[at] = any(256) as u8;
            }
            if any(3) == 0 {
                data.truncate(any(data.len() as u32 + 1) as usize);
            }
            if any(8) == 0 && data.len() > 1 {
                (data[0], data[1]) = (0, data[1] | 1); // (old-style, or taken for it)
            }
            let room = [from.len(), any(from.len() as u32 + 100) as usize, any(100_000) as usize][any(3) as usize];
            let n = compare(&data, room, &format!("round {round}"));
            sound += n.is_ok() as u32;
            let mut parts = vec![0u8; room];
            let got = Stream::new(&data).and_then(|mut s| s.read(&mut parts).and_then(|at| s.end().map(|()| at)));
            assert_eq!(got, if room == 0 && data.len() > 1 { got } else { n }, "round {round}");
        }
        assert!((rounds / 5..rounds).contains(&sound), "{sound} of {rounds} sound");
    }

    /// New-style data packed anew as old-style.
    fn codes_of(data: &[u8], any: &mut impl FnMut(u32) -> u32) -> Vec<u8> {
        let (mut codes, mut s) = (Vec::new(), Codes::new(data));
        let (mut next, mut fresh) = (FIRST as usize, true);
        while let Some(code) = s.code(data) {
            s.bit += s.width as u64;
            codes.push(code as u32);
            match code as u32 {
                EOI => break,
                CLEAR => (s.width, next, fresh) = (9, FIRST as usize, true),
                _ if fresh => fresh = false,
                _ => {
                    next += 1;
                    if next == s.border(s.width) && s.width < 12 {
                        s.width += 1;
                    }
                }
            }
        }
        // (Without its clear codes the table fills up, now and then.)
        if any(2) == 0 {
            codes.retain(|&c| c != CLEAR || any(3) > 0);
            codes.insert(0, CLEAR);
        }
        pack_old(&codes)
    }

    #[test]
    fn entries_made_past_4_gib_copy_from_the_right_place() {
        // 1165 cycles of zeros (clear, 0, then each new code once: 3,688,319
        // bytes a cycle) make Z = 4,296,891,635 zeros, past 2^32; then clear,
        // 1, 258, 258, end. Entry 258 is made at Z, so its second use must
        // copy from Z, not from Z - 2^32 (zeros). imagecodecs 2026.11.11's
        // lzw_decode(pack(codes), out=Z + 4096) on the same codes gives
        // Z + 5 bytes: Z zeros, then [1, 1, 1, 1, 1].
        const Z: usize = 4_296_891_635;
        if std::hint::black_box(&mut Vec::<u8>::new()).try_reserve_exact(Z + 4096).is_err() {
            println!("this machine doesn't give a program 4 GB at once: skipped");
            return;
        }
        let mut cycle = vec![256u32, 0, 258];
        cycle.extend(258..4095);
        let mut codes = Vec::with_capacity(cycle.len() * 1165 + 5);
        for _ in 0..1165 {
            codes.extend_from_slice(&cycle);
        }
        codes.extend_from_slice(&[256, 1, 258, 258, 257]);
        let mut out = vec![0u8; Z + 4096];
        assert_eq!(decode(&pack(&codes), &mut out), Ok(Z + 5));
        assert_eq!(out[Z - 2..Z + 5], [0, 0, 1, 1, 1, 1, 1]);
        assert!(out[..Z].iter().all(|&b| b == 0));
    }
}
