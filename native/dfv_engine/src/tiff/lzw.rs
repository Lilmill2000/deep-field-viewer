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
//! Every string the table holds was written to the output once already, so
//! an entry is kept as where that copy starts and how long it is, and a code
//! is decoded by copying from earlier in the output.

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

const CLEAR: u32 = 256;
const EOI: u32 = 257;
const FIRST: u32 = 258;
const TABLE: usize = 4096;

/// Whether `data` is old-style (LSB-first) LZW.
pub fn old_style(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0 && data[1] & 1 != 0
}

/// Decode `data` into `out`; the answer is how many bytes were written.
pub fn decode(data: &[u8], out: &mut [u8]) -> Result<usize, LzwError> {
    decode_until(data, out, || false)
}

/// The same, asking `stop` whenever the table starts anew: every 4,096 codes or so.
#[inline]
pub(super) fn decode_until(data: &[u8], out: &mut [u8], stop: impl Fn() -> bool) -> Result<usize, LzwError> {
    if data.is_empty() {
        return Ok(0);
    }
    if data.len() == 1 {
        // Too short to hold a clear code: imagecodecs' IMCD_LZW_INVALID
        // (found by the piece-by-piece comparison in tests/tiff.rs, 2026-12-21).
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
            if stop() {
                return Err(LzwError::Stopped);
            }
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

/// LZW data decoded a part at a time, to the same bytes and errors as
/// `decode`. The strings of its table lie in a room of its own: what `read`
/// gives is the caller's to change.
pub(super) struct Stream<'a> {
    data: &'a [u8],
    old: bool,
    acc: u64,
    bits: u32,
    at: usize,
    width: u32,
    next: u32,
    /// Where a code's string starts in `room`, and how long it is.
    start: [u32; TABLE],
    len: [u32; TABLE],
    prev: Option<(u32, u32)>,
    first: bool,
    /// The output since the table started anew: `made` bytes, `given` of them
    /// handed on. Once the table is full only the first `kept` are looked at again.
    room: Vec<u8>,
    made: usize,
    given: usize,
    kept: usize,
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
        Ok(Stream {
            data,
            old: old_style(data),
            acc: 0,
            bits: 0,
            at: 0,
            width: 9,
            next: FIRST,
            start: [0; TABLE],
            len: [0; TABLE],
            prev: None,
            first: true,
            room: Vec::new(),
            made: 0,
            given: 0,
            kept: 0,
            clear: false,
            ended: data.is_empty(),
        })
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
            (self.width, self.next, self.prev) = (9, FIRST, None);
            (self.made, self.given, self.kept) = (0, 0, 0);
        } else if self.next == TABLE as u32 {
            // Nothing is added to the table any more.
            (self.made, self.given) = (self.kept, self.kept);
        }
        let early = if self.old { 0 } else { 1 };
        let until = self.made + goal;
        // (A string is no longer than the table has codes.)
        if self.room.len() < until + 2 * TABLE {
            let n = (until + 2 * TABLE).max((self.room.len() * 2).min(Self::HOLDS as usize - 8 * TABLE));
            self.room.try_reserve_exact(n - self.room.len()).map_err(|_| LzwError::Memory)?;
            self.room.resize(n, 0);
        }
        let (data, room) = (self.data, &mut self.room[..]);
        let (mut acc, mut bits, mut at, mut width, mut next) = (self.acc, self.bits, self.at, self.width, self.next);
        let (mut pos, mut prev) = (self.made, self.prev);
        let done = loop {
            if pos >= until {
                break Ok(());
            }
            if bits < width {
                while bits <= 56 && at < data.len() {
                    if self.old {
                        acc |= (data[at] as u64) << bits;
                    } else {
                        acc = (acc << 8) | data[at] as u64;
                    }
                    at += 1;
                    bits += 8;
                }
                if bits < width {
                    self.ended = true;
                    break Ok(());
                }
            }
            let code = if self.old {
                let c = (acc & ((1u64 << width) - 1)) as u32;
                acc >>= width;
                c
            } else {
                ((acc >> (bits - width)) & ((1u64 << width) - 1)) as u32
            };
            bits -= width;
            if std::mem::take(&mut self.first) && code != CLEAR {
                break Err(LzwError::NoClear);
            }
            if code == EOI {
                self.ended = true;
                break Ok(());
            }
            if code == CLEAR {
                self.clear = true;
                break Ok(());
            }
            let Some((p_start, p_len)) = prev else {
                if code > 255 {
                    break Err(LzwError::Corrupt);
                }
                room[pos] = code as u8;
                prev = Some((pos as u32, 1));
                pos += 1;
                continue;
            };
            let (s_start, s_len) = if code < 256 {
                (0, 1)
            } else if code < next {
                (self.start[code as usize], self.len[code as usize])
            } else if code == next && next < TABLE as u32 {
                (p_start, p_len + 1)
            } else {
                break Err(LzwError::Corrupt);
            };
            if next < TABLE as u32 {
                self.start[next as usize] = p_start;
                self.len[next as usize] = p_len + 1;
                next += 1;
                if next + early == 1 << width && width < 12 {
                    width += 1;
                }
                // (The last entry's string ends with the byte after this.)
                if next == TABLE as u32 {
                    self.kept = pos + 1;
                }
            }
            if code < 256 {
                room[pos] = code as u8;
                prev = Some((pos as u32, 1));
                pos += 1;
                continue;
            }
            let (from, n) = (s_start as usize, s_len as usize);
            if n > 16 && from + n <= pos {
                room.copy_within(from..from + n, pos);
            } else {
                for k in 0..n {
                    room[pos + k] = room[from + k];
                }
            }
            prev = Some((pos as u32, s_len));
            pos += n;
        };
        (self.acc, self.bits, self.at, self.width, self.next) = (acc, bits, at, width, next);
        (self.made, self.prev) = (pos, prev);
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Codes in any order, a wrong one now and then: a part at a time comes
    /// what comes at once.
    #[test]
    fn a_part_at_a_time_is_the_same() {
        let mut state = 7u32;
        let mut any = move |n: u32| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 8) % n
        };
        let mut failed = 0;
        for round in 0..400 {
            let (mut codes, mut next, mut fresh) = (vec![CLEAR], FIRST, true);
            for _ in 0..[20, 700, 9000][round % 3] {
                let code = match any(1000) {
                    0 => CLEAR,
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
                assert!(n.is_err() || whole == parts, "round {round}");
            }
        }
        assert!((50..700).contains(&failed), "{failed} of 800 failed");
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
