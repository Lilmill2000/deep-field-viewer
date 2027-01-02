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
//!   one step when its code fits in [`LOOK`] bits, and the next one, or the
//!   block's end, with it where there is room for its code too ([`Pair`]).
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

/// In a DC entry of [`Table::fast`]: it holds the value too.
const FULL: u32 = 0x100;

/// An AC entry of [`Table::fast`] that isn't a code with its value's bits after it.
pub(super) const OTHER: u32 = 1 << 31;

/// Zigzag position to natural position (the JPEG standard's Figure A.6), and
/// for a run past the last (which is told afterwards) the last.
pub(crate) const NATURAL: [u8; 128] = {
    let places: [u8; 64] = [
        0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14,
        21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60,
        61, 54, 47, 55, 62, 63,
    ];
    let (mut all, mut i) = ([63; 128], 0);
    while i < 64 {
        all[i] = places[i];
        i += 1;
    }
    all
};

/// A Huffman table, for DC (`ac == false`) or AC.
pub struct Table {
    /// By the next [`LOOK`] bits. DC (0: a longer code): bits 0-7 the bits used;
    /// with [`FULL`] the code and the value's bits are both in the LOOK bits, and
    /// bits 16-31 are the value (as `i16`); without, bits 16-23 are the code's
    /// symbol, bits 0-7 its length.
    ///
    /// AC, a code whose value has 1 to 10 bits: bits 0-7 the bits of both, 8-15
    /// those of the code, 16-23 those of the value, 24-30 the run and 1. Any
    /// other: [`OTHER`], and as DC without [`FULL`] (all else 0: a longer code).
    pub(super) fast: Box<[u32; 1 << LOOK]>,
    /// By length: the largest code of that length (-1: none), the smallest,
    /// and where that one's value is in `vals` (check.rs).
    max: [i32; 17],
    min: [i32; 17],
    first: [i32; 17],
    vals: [u8; 256],
    /// AC, of a baseline scan ([`parse_scan`]): two in one step.
    two: Option<Box<[Pair; 1 << LOOK]>>,
}

/// What the next [`LOOK`] bits say of a block's next one or two AC coefficients,
/// from the lowest bits up, 8 of each (0: a longer code, or a value of over 10 bits):
///
/// - the bits of all that is said here, 20 at most;
/// - of the first: the bits of its code, 63 less those of its value, how many
///   places it is on (its run and 1);
/// - of the second: where its value starts, 63 less its bits, places on (0 and
///   no value: there is none);
/// - the bits of the first alone.
///
/// A run of 16 zeros is a coefficient that is 0, and so is a block's end, [`END`] places on.
type Pair = u64;

/// Places on, for a block's end: past any run, and (less 128) still at
/// [`NATURAL`]'s last place, which nothing has written then.
const END: usize = 192;

/// The [`Pair`] by `idx`, from `fast`.
fn pair(fast: &[u32; 1 << LOOK], idx: usize) -> Pair {
    // (its code's bits, its value's, places on)
    let one = |e: u32| {
        let len = e & 0xFF;
        match ((e >> 20) & 15, (e >> 16) & 15) {
            _ if e & OTHER == 0 => Some((e >> 8 & 0xFF, e >> 16 & 0xFF, (e >> 24) as usize)),
            _ if len == 0 => None,
            (15, 0) => Some((len, 0, 16)),
            (_, 0) => Some((len, 0, END)),
            _ => None,
        }
    };
    let Some((code, size, on)) = one(fast[idx]) else { return 0 };
    let used = code + size;
    let first = (code | (63 - size) << 8) as u64 | (on as u64) << 16;
    let next = if used < LOOK && on != END { one(fast[(idx << used) & ((1 << LOOK) - 1)]) } else { None };
    // (The bits after `used` are zeros put there: only a code that ends before them is told.)
    let (at, size2, on2) = match next {
        Some((code2, size2, on2)) if used + code2 <= LOOK => (used + code2, size2, on2),
        _ => (used, 0, 0),
    };
    let second = (at | (63 - size2) << 8) as u64 | (on2 as u64) << 16;
    (at + size2) as u64 | first << 8 | second << 32 | (used as u64) << 56
}

/// Bits looked up in one step of [`Bits::first`].
const WALK: u32 = 12;

/// What the next [`WALK`] bits say of a block's next AC coefficients, as many as have their
/// codes in them: bits 0-4 the bits of all of them with their values, 22 at most; [`ENDS`];
/// bits 8-13 how many places they are on. 0: a longer code, or a value of over 10 bits.
type Steps = [u16; 1 << WALK];

/// The block's end is the last of them.
const ENDS: u16 = 0x80;

/// The value that starts at the top of `bits`, `rest` 63 less the bits it has. No
/// branch, as nobody can guess it.
#[inline(always)]
fn value_at(bits: u64, rest: u32) -> i16 {
    // (One that begins with a 0 is below 0, all ones before it, and one more. So the
    // first bit, turned over, is its sign.)
    let signed = (bits as i64 >> 1) ^ i64::MIN;
    ((signed >> (rest & 63)) + (signed as u64 >> 63) as i64) as i16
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
        let mut t = Table { fast: Box::new([if ac { OTHER } else { 0 }; 1 << LOOK]), max: [-1; 17], min: [0; 17], first: [0; 17], vals: [0; 256], two: None };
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

    /// With two coefficients in one step, as [`Bits::block`] likes it (AC).
    fn paired(mut self) -> Table {
        let mut two = Box::new([0; 1 << LOOK]);
        for (i, p) in two.iter_mut().enumerate() {
            *p = pair(&self.fast, i);
        }
        self.two = Some(two);
        self
    }

    /// For who passes over the AC coefficients.
    fn steps(&self) -> Box<Steps> {
        let mut all = Box::new([0; 1 << WALK]);
        for (i, step) in all.iter_mut().enumerate() {
            let (mut used, mut on) = (0, 0);
            while used < WALK {
                let e = self.fast[((i << used) & ((1 << WALK) - 1)) >> (WALK - LOOK)];
                let (code, size, places) = match ((e >> 20) & 15, (e >> 16) & 15) {
                    _ if e & OTHER == 0 => (e >> 8 & 0xFF, e >> 16 & 0xFF, e >> 24),
                    _ if e & 0xFF == 0 => break,
                    (15, 0) => (e & 0xFF, 0, 16),
                    (_, 0) => (e & 0xFF, 0, 0),
                    _ => break,
                };
                // (The bits after the last of them are zeros put there.)
                if used + code > WALK || on + places > 63 {
                    break;
                }
                (used, on) = (used + code + size, on + places);
                if places == 0 {
                    used |= u32::from(ENDS);
                }
            }
            *step = (on << 8 | used) as u16;
        }
        all
    }
}

/// The fast entry for a code of `len` bits with symbol `sym`, looked up by
/// `idx` (the LOOK bits, the code first).
fn entry(sym: u8, len: u32, idx: u32, ac: bool) -> u32 {
    if ac {
        let (run, size) = ((sym >> 4) as u32, (sym & 15) as u32);
        // An end of block or a run of 16 zeros (size 0) has no value; one of
        // over 10 bits is no 8-bit picture's.
        return if (1..=10).contains(&size) {
            (run + 1) << 24 | size << 16 | len << 8 | (len + size)
        } else {
            OTHER | (sym as u32) << 16 | len
        };
    }
    // (A DC size over 11 is an error, found on the slow road.)
    let size = sym as u32;
    if size <= 11 && len + size <= LOOK {
        let bits = (idx >> (LOOK - len - size)) & ((1 << size) - 1);
        let value = extend(bits as i32, size) as i16;
        ((value as u16 as u32) << 16) | FULL | (len + size)
    } else {
        ((sym as u32) << 16) | len
    }
}

/// Reads bits, first bit first, from a scan's bytes: stuffing taken out as
/// it goes; at a marker (or the end) it hands out zero bits, counted.
#[derive(Clone)]
pub(super) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    pub(super) hold: u64,
    /// Bits in `hold`, from the top.
    n: u32,
    /// Zero bits put into `hold` past a marker or the end (they are the
    /// last `pad` of the `n`, while `n >= pad`).
    pad: u32,
    /// The marker met: where the bytes after it start, and the marker byte.
    marker: Option<(usize, u8)>,
}

/// Whether any byte of `w` is `FF`: the lowest one that is loses its top bit by one more.
#[inline(always)]
fn has_ff(w: u64) -> bool {
    (w & !w.wrapping_add(0x0101_0101_0101_0101) & 0x8080_8080_8080_8080) != 0
}

/// The 8 bytes at `pos`, the first on top; all `FF` where the end is nearer. (At a marker met
/// the first is `FF`, so no caller asks for it.)
#[inline(always)]
fn next8(data: &[u8], pos: usize) -> u64 {
    match data.get(pos..).and_then(|d| d.first_chunk()) {
        Some(eight) => u64::from_be_bytes(*eight),
        None => !0,
    }
}

impl<'a> Bits<'a> {
    pub(super) fn new(data: &'a [u8], pos: usize) -> Bits<'a> {
        Bits { data, pos, hold: 0, n: 0, pad: 0, marker: None }
    }

    /// At least 56 bits in hand. (`hold` may have more of the file's next bits
    /// below its `n`: they are the ones that come there.)
    #[inline(always)]
    pub(super) fn fill(&mut self) {
        let w = next8(self.data, self.pos);
        if has_ff(w) {
            return self.fill_slow();
        }
        self.hold |= w >> self.n;
        self.pos += ((63 - self.n) / 8) as usize;
        self.n |= 56;
    }

    /// [`Bits::fill`] where an `FF` is among the next bytes, or the end is near.
    #[cold]
    #[inline(never)]
    fn fill_slow(&mut self) {
        while self.n < 56 {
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
    pub(super) fn restart_marker(&self) -> Option<(usize, u8)> {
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
    pub(super) fn last_end(&self) -> (bool, usize) {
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
    pub(super) fn peek(&self) -> usize {
        (self.hold >> (64 - LOOK)) as usize
    }

    #[inline(always)]
    pub(super) fn skip(&mut self, bits: u32) {
        self.hold <<= bits;
        self.n -= bits;
    }

    #[inline(always)]
    pub(super) fn get(&mut self, bits: u32) -> i32 {
        let v = (self.hold >> 32 >> (32 - bits)) as i32;
        self.skip(bits);
        v
    }

    /// The next `bits` (0 to 63) as they are, with 32 bits or more in hand.
    #[inline(always)]
    pub(super) fn few(&mut self, bits: u32) -> u64 {
        if bits > 32 {
            return self.many(bits);
        }
        let v = self.hold >> 1 >> (63 - bits);
        self.skip(bits);
        v
    }

    #[cold]
    fn many(&mut self, bits: u32) -> u64 {
        let first = self.get(32) as u32 as u64;
        self.fill();
        first << (bits - 32) | self.few(bits - 32)
    }

    /// A code longer than LOOK bits: its symbol, None if no code starts so.
    #[cold]
    pub(super) fn long(&mut self, t: &Table) -> Option<u8> {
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
    pub(super) fn symbol(&mut self, t: &Table, e: u32) -> Option<u8> {
        if e != 0 {
            self.skip(e & 0xFF);
            Some((e >> 16) as u8)
        } else {
            self.long(t)
        }
    }

    /// Where the next byte is read, and the bits of those before it that are in hand.
    pub(super) fn at(&self) -> (usize, u32) {
        (self.pos, self.n)
    }

    /// Whether bits were handed out from past the data's end (or a marker).
    pub(super) fn overread(&self) -> bool {
        self.n < self.pad
    }

    /// A block's DC less the one before it, 32 bits or more in hand.
    #[inline]
    pub(super) fn difference(&mut self, dc: &Table) -> Option<i32> {
        let e = dc.fast[self.peek()];
        if e & FULL != 0 {
            self.skip(e & 0xFF);
            return Some((e as i32) >> 16);
        }
        let size = self.symbol(dc, e)? as u32;
        if size > 11 {
            return None;
        }
        let bits = self.get(size);
        Some(extend(bits, size))
    }

    /// One block: DC (added to `pred`) and AC coefficients, natural order,
    /// into `out` (zeroed by the caller). None on anything but clean data.
    #[inline(always)]
    pub(super) fn block(&mut self, dc: &Table, ac: &Table, pred: &mut i32, out: &mut [i16; 64]) -> Option<()> {
        let two = ac.two.as_deref()?;
        // (In registers: in `self` they would be written and read again at every step,
        // as others are handed it.)
        let data = self.data;
        let Bits { mut pos, mut hold, mut n, .. } = *self;
        macro_rules! by_self {
            ($e:expr) => {{
                (self.pos, self.hold, self.n) = (pos, hold, n);
                let e = $e;
                (pos, hold, n) = (self.pos, self.hold, self.n);
                e
            }};
        }
        macro_rules! fill {
            () => {
                let w = next8(data, pos);
                if has_ff(w) {
                    by_self!(self.fill_slow());
                } else {
                    pos += ((63 - n) / 8) as usize;
                    hold |= w >> (n & 63);
                    n |= 56;
                }
            };
        }
        fill!();
        let e = dc.fast[(hold >> (64 - LOOK)) as usize];
        let more = if e & FULL != 0 {
            hold <<= e & 63;
            n -= e & 0xFF;
            (e as i32) >> 16
        } else {
            by_self!(self.difference(dc))?
        };
        *pred = pred.wrapping_add(more);
        out[0] = i16::try_from(*pred).ok()?;
        // The place of the last one read (of a run of 16 zeros, its last zero).
        let mut k = 0usize;
        // One step takes 20 bits at most: there are two in the 56 of a filling. (And
        // after the DC's 27 at most there may be one.)
        let mut half = n >= 36;
        loop {
            if !half {
                fill!();
            }
            for _ in half as u32..2 {
                let e = two[(hold >> (64 - LOOK)) as usize];
                if e == 0 {
                    let value;
                    (k, value) = by_self!(self.odd(ac, k))?;
                    if k <= 63 {
                        out[NATURAL[k] as usize] = value;
                    }
                    if k >= 63 {
                        return Some(());
                    }
                    break;
                }
                let k1 = k + (e >> 24 & 0xFF) as usize;
                let k2 = k1 + (e >> 48 & 0xFF) as usize;
                // The second goes first: if there is none, the first takes its place.
                out[NATURAL[k2 & 127] as usize & 63] = value_at(hold << (e >> 32 & 63), (e >> 40) as u32);
                out[NATURAL[k1 & 127] as usize & 63] = value_at(hold << (e >> 8 & 63), (e >> 16) as u32);
                if k2 >= 63 {
                    // (The first was the last: what comes after it is another block's.)
                    let (k, used) = if k1 >= 63 { (k1, (e >> 56) as u32) } else { (k2, e as u32 & 0xFF) };
                    (self.pos, self.hold, self.n) = (pos, hold << used, n - used);
                    // (Over: a run of zeros past the block's last coefficient.)
                    return (k == 63 || k >= END).then_some(());
                }
                k = k2;
                hold <<= e & 63;
                n -= e as u32 & 0xFF;
            }
            half = false;
        }
    }

    /// [`Bits::block`] for who only wants the first coefficient: the others are passed over,
    /// and what is wrong with them is found all the same. `steps`: `ac`'s.
    #[inline(always)]
    fn first(&mut self, dc: &Table, ac: &Table, steps: &Steps, pred: &mut i32) -> Option<i16> {
        self.fill();
        *pred = pred.wrapping_add(self.difference(dc)?);
        let first = i16::try_from(*pred).ok()?;
        // (In registers, as there.)
        let Bits { mut pos, mut hold, mut n, .. } = *self;
        let mut k = 0usize;
        // (One step takes 22 bits at most. The DC has left 29.)
        let mut half = true;
        loop {
            if !half {
                let w = next8(self.data, pos);
                if has_ff(w) {
                    (self.pos, self.hold, self.n) = (pos, hold, n);
                    self.fill_slow();
                    (pos, hold, n) = (self.pos, self.hold, self.n);
                } else {
                    pos += ((63 - n) / 8) as usize;
                    hold |= w >> (n & 63);
                    n |= 56;
                }
            }
            for _ in half as u32..2 {
                let e = steps[(hold >> (64 - WALK)) as usize];
                let (used, next) = (u32::from(e & 31), k + usize::from(e >> 8));
                if e == 0 || e & ENDS != 0 || next >= 63 {
                    let ends = e & ENDS != 0;
                    if ends && next < 63 || !ends && next == 63 {
                        (self.pos, self.hold, self.n) = (pos, hold << used, n - used);
                        return Some(first);
                    }
                    // One by one: some of these may be the next block's.
                    (self.pos, self.hold, self.n) = (pos, hold, n);
                    k = self.odd(ac, k)?.0;
                    if k >= 63 {
                        return Some(first);
                    }
                    (pos, hold, n) = (self.pos, self.hold, self.n);
                    break;
                }
                k = next;
                hold <<= used;
                n -= used;
            }
            half = false;
        }
    }

    /// A step of [`Bits::block`] from the place `k` on that its table doesn't have: the
    /// next place ([`END`]: the block's end), none past the last, and the value there. It may
    /// take 31 bits.
    #[cold]
    #[inline(never)]
    fn odd(&mut self, ac: &Table, k: usize) -> Option<(usize, i16)> {
        self.fill();
        let e = ac.fast[self.peek()];
        if e & OTHER == 0 {
            let k = k + (e >> 24) as usize;
            return (k <= 63).then(|| (k, self.value(e)));
        }
        let rs = if e & 0xFF != 0 {
            self.skip(e & 0xFF);
            (e >> 16) as u8
        } else {
            self.long(ac)?
        };
        let (run, size) = ((rs >> 4) as usize, (rs & 15) as u32);
        let k = k + run + 1;
        if size == 0 && run != 15 {
            return Some((END, 0));
        }
        if k > 63 {
            return None;
        }
        let bits = self.get(size);
        Some((k, extend(bits, size) as i16))
    }

    /// The value after the code of `e` (an entry without [`OTHER`]), taken with
    /// the code. No branch, as nobody can guess it.
    #[inline(always)]
    pub(super) fn value(&mut self, e: u32) -> i16 {
        let bits = self.hold << ((e >> 8) & 63);
        self.skip(e & 0xFF);
        value_at(bits, 63u32.wrapping_sub(e >> 16))
    }
}

/// What a scan's header says: the tables and, in scan order, each
/// component's frame index and tables.
pub struct Scan {
    pub(super) dc: [Option<Table>; 4],
    pub(super) ac: [Option<Table>; 4],
    /// (frame index, DC table, AC table), in the scan's order.
    pub(crate) comps: Vec<(usize, usize, usize)>,
    /// MCUs to a restart interval (0: none).
    pub(super) restart: usize,
    /// Where the scan's data starts.
    pub(super) start: usize,
    /// By frame index: of its blocks only the first coefficients are wanted.
    firsts: [Option<Box<Steps>>; 4],
}

impl Scan {
    pub(crate) fn start(&self) -> usize {
        self.start
    }

    /// MCUs to a restart interval (0: none).
    pub(crate) fn restart(&self) -> usize {
        self.restart
    }

    /// Of the blocks of component `i` of the frame only the first coefficients are wanted: the
    /// others are left as they were.
    pub(crate) fn only_firsts(&mut self, i: usize) {
        let ac = self.comps.iter().find(|c| c.0 == i).and_then(|c| self.ac[c.2].as_ref());
        self.firsts[i] = ac.map(Table::steps);
    }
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
                        ac[id] = Some(t.paired());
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
                return Some(Scan { dc, ac, comps: out, restart, start: s.end, firsts: Default::default() });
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
#[derive(Clone, Copy, PartialEq, Eq)]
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
        Walk::from(scan, scan.start)
    }

    /// At the start of a restart interval's data, which is at `pos`.
    pub fn from(scan: &Scan, pos: usize) -> Walk {
        Walk { pos, hold: 0, n: 0, pad: 0, marker: None, preds: [0; 4], todo: scan.restart }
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
    let comps: Vec<(usize, &Table, &Table, Option<&Steps>, usize, usize)> = scan
        .comps
        .iter()
        .map(|&(i, d, a)| {
            let k = &layout.components[i];
            (i, scan.dc[d].as_ref().unwrap(), scan.ac[a].as_ref().unwrap(), scan.firsts[i].as_deref(), k.h, k.v)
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
            for &(i, dc, ac, steps, h, v) in &comps {
                let buf = &mut *out[i];
                for vs in 0..v {
                    for hs in 0..h {
                        let at = ((vs * h * mcu_x) + j * h + hs) * 64;
                        let block: &mut [i16; 64] = (&mut buf[at..at + 64]).try_into().unwrap();
                        if let Some(steps) = steps {
                            block[0] = bits.first(dc, ac, steps, &mut preds[i]).ok_or("the scan's data is damaged")?;
                            continue;
                        }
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
    use std::collections::HashMap;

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
        // What an entry says of its code, and the value read with it.
        let said = |bits: u32, n: u32| {
            let e = t.fast[(bits << (LOOK - n)) as usize];
            let mut b = Bits { data: &[], pos: 0, hold: (bits as u64) << (64 - n), n: 64, pad: 0, marker: None };
            (e >> 24, e & 0xFF, b.value(e), 64 - b.n)
        };
        // "00" is 0x01 (run 0, size 1); then 1 bit: 1 -> +1, 0 -> -1.
        assert_eq!(said(0b001, 3), (1, 3, 1, 3));
        assert_eq!(said(0b000, 3), (1, 3, -1, 3));
        // "11011" is 0x12 (run 1, size 2); then "10": +2, and "01": -2.
        assert_eq!(said(0b11011_10, 7), (2, 7, 2, 7));
        assert_eq!(said(0b11011_01, 7), (2, 7, -2, 7));
        // "1010" is 0x00, end of block: no value. A longer code: nothing.
        assert_eq!(t.fast[0b1010 << (LOOK - 4)], OTHER | 4);
        assert_eq!(t.fast[(1 << LOOK) - 1], OTHER);
        // Every size there is, from its first number to its last.
        for size in 1..=10u32 {
            let e = entry(size as u8, 2, 0, true);
            for bits in 0..1u64 << size {
                let mut b = Bits { data: &[], pos: 0, hold: bits << (62 - size), n: 64, pad: 0, marker: None };
                assert_eq!((b.value(e) as i32, 64 - b.n), (extend(bits as i32, size), 2 + size), "{size} bits: {bits}");
            }
        }
        assert!(Table::new(&[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[1, 2, 3], true).is_none());
    }

    /// Bits one by one, codes by their lengths: a block as the standard tells it.
    struct Slow<'a> {
        bits: Vec<bool>,
        at: usize,
        /// By (length, code).
        dc: &'a HashMap<(u32, u32), u8>,
        ac: &'a HashMap<(u32, u32), u8>,
    }

    impl Slow<'_> {
        fn get(&mut self, n: u32) -> i32 {
            (0..n).fold(0, |v, _| {
                self.at += 1;
                v << 1 | self.bits.get(self.at - 1).copied().unwrap_or(false) as i32
            })
        }

        fn symbol(&mut self, ac: bool) -> Option<u8> {
            let (from, table) = (self.at, if ac { self.ac } else { self.dc });
            for len in 1..=16 {
                self.at = from;
                let code = self.get(len) as u32;
                if let Some(&s) = table.get(&(len, code)) {
                    return Some(s);
                }
            }
            None
        }

        fn block(&mut self, pred: &mut i32, out: &mut [i16; 64]) -> Option<()> {
            let size = self.symbol(false)? as u32;
            if size > 11 {
                return None;
            }
            *pred += extend(self.get(size), size);
            out[0] = i16::try_from(*pred).ok()?;
            let mut k = 1;
            while k < 64 {
                let s = self.symbol(true)?;
                let (run, size) = ((s >> 4) as usize, (s & 15) as u32);
                if size == 0 && run != 15 {
                    return Some(());
                }
                k += run;
                if k > 63 {
                    return None;
                }
                out[NATURAL[k] as usize] = extend(self.get(size), size) as i16;
                k += 1;
            }
            Some(())
        }
    }

    /// Numbers that look random and are the same each time.
    struct Dice(u64);

    impl Dice {
        fn next(&mut self, below: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 20) as usize % below
        }
    }

    /// A table with codes of `from` to 16 bits, some left out, for symbols made by `sym`.
    fn some_table(d: &mut Dice, from: usize, ac: bool, sym: &dyn Fn(&mut Dice) -> u8) -> (Table, HashMap<(u32, u32), u8>) {
        let (mut counts, mut vals, mut by) = ([0u8; 16], Vec::new(), HashMap::new());
        let mut code = 0u32;
        for len in from..=16 {
            let room = (1u32 << len) - code;
            // (Of a length half of what there is room for, about, and now and then all.)
            let n = if len < 9 { d.next(room as usize / 2 + 2) as u32 } else { d.next(24) as u32 }.min(room).min(256 - vals.len() as u32);
            for _ in 0..n {
                vals.push(sym(d));
                by.insert((len as u32, code), *vals.last().unwrap());
                code += 1;
            }
            counts[len - 1] = n as u8;
            code <<= 1;
        }
        (Table::new(&counts, &vals, ac).unwrap(), by)
    }

    /// Whatever the tables and the data, `Bits::block` reads what the standard tells: the same
    /// coefficients to the same bit, and no more nor fewer blocks (P6-R5n).
    #[test]
    fn blocks_are_those_of_the_standard() {
        let mut d = Dice(0x9E37_79B9_7F4A_7C15);
        // (Blocks: whole, with a coefficient in the last place, refused.)
        let mut met = [0usize; 3];
        for round in 0..if cfg!(debug_assertions) { 300 } else { 3000 } {
            let (dc, dc_by) = some_table(&mut d, 2, false, &|d| if d.next(40) == 0 { 12 } else { d.next(12) as u8 });
            // Small sizes and short runs as in photos, or any; more or fewer block ends.
            let ends = [3, 12, 60][round % 3];
            let (ac, ac_by) = some_table(&mut d, 1 + round % 4, true, &|d| match d.next(ends * 4) {
                0 | 1 | 2 => 0x00,
                3 => 0xF0,
                4 => d.next(256) as u8,
                _ => (d.next(1 + ends / 8) << 4) as u8 | (1 + d.next(5)) as u8,
            });
            let ac = ac.paired();
            let steps = ac.steps();
            let mut data = Vec::new();
            for _ in 0..d.next(400) {
                let b = if d.next(30) == 0 { 0xFF } else { d.next(256) as u8 };
                data.push(b);
                if b == 0xFF {
                    data.push(0);
                }
            }
            let plain: Vec<u8> = (0..data.len()).filter(|&i| i == 0 || data[i] != 0 || data[i - 1] != 0xFF).map(|i| data[i]).collect();
            // The end of the file, or a marker with more after it.
            if round % 2 == 0 {
                data.extend([0xFF, 0xD9, 0xA5, 0x5A, 0xC3, 0x3C, 0x99, 0x66, 0x81, 0x18]);
            }
            let mut slow = Slow { bits: plain.iter().flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1)).collect(), at: 0, dc: &dc_by, ac: &ac_by };
            let mut bits = Bits::new(&data, 0);
            let mut preds = (0, 0);
            loop {
                let (mut a, mut b) = ([0i16; 64], [0i16; 64]);
                let (mut less, mut pred) = (bits.clone(), preds.1);
                let (want, got) = (slow.block(&mut preds.0, &mut a), bits.block(&dc, &ac, &mut preds.1, &mut b));
                let over = slow.at > slow.bits.len();
                assert_eq!(want, got, "round {round}");
                // The same with the first coefficient alone.
                assert_eq!(less.first(&dc, &ac, &steps, &mut pred), want.map(|()| a[0]), "round {round}");
                met[if want.is_none() { 2 } else { (a[63] != 0) as usize }] += 1;
                if want.is_none() {
                    break;
                }
                assert_eq!(less.at_bit(), bits.at_bit(), "round {round}");
                assert!(a == b && preds.0 == preds.1, "round {round}, bit {}: {a:?} {b:?}", slow.at);
                assert_eq!(over, bits.overread(), "round {round}");
                if over {
                    break;
                }
                assert_eq!((bits.n - bits.pad) as usize + 8 * plain_from(&data, bits.pos, bits.marker.is_some()), slow.bits.len() - slow.at, "round {round}");
            }
        }
        assert!(met.iter().all(|&n| n > if cfg!(debug_assertions) { 20 } else { 200 }), "{met:?}");
    }

    impl Bits<'_> {
        /// Where it stands: the same for two that were filled at other places before.
        fn at_bit(&self) -> (usize, u32, u32) {
            let mut all = self.clone();
            all.fill();
            (all.pos, all.n, all.pad)
        }
    }

    /// The bytes that are in the data from `at` on, up to a marker (`met`: it is there).
    fn plain_from(data: &[u8], at: usize, met: bool) -> usize {
        let (mut i, mut n) = (at, 0);
        while !met && i < data.len() {
            if data[i] == 0xFF {
                if data.get(i + 1) != Some(&0) {
                    break;
                }
                i += 1;
            }
            (i, n) = (i + 1, n + 1);
        }
        n
    }
}
