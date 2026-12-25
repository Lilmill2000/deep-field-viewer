//! Reading a JPEG-LS scan, a row at a time.
//!
//! Every sample is guessed from its neighbours, and what the file has is the
//! error of the guess, in as few bits as the errors in the same surroundings
//! (`Context`) have taken before. So nothing can be read before what lies in
//! front of it, and the time goes into one chain: a sample gives the next one's
//! surroundings, those the number of its bits, and they the sample. That chain
//! is kept short here: how the row above goes on is graded for the whole row
//! before (`grade_row`), and how the next error in a context is coded is worked
//! out when the context learns.

use super::coding::{new_cpu, Coding, Context, CONTEXTS, JUMP, LONG, RUNS};
use crate::error::Error;
use crate::room;
use std::hint::select_unpredictable as unforeseen;
use std::sync::OnceLock;

/// What is wrong with the data of a scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// It ends before the last row.
    Short,
    /// It holds what no writer puts there.
    Wrong,
}

/// How the components of a scan are mixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mixed {
    /// A row of one, then a row of the next. (Or there is only one.)
    ByLine,
    /// A sample of each.
    BySample,
}

/// The bits of a scan, first bit highest.
#[derive(Clone, Copy)]
struct Bits {
    held: u64,
    /// Of `held`: so many are to be read. (Below them are some that come again.)
    have: u32,
    /// The next byte in `Far::plain`.
    at: usize,
}

/// So many bytes are made ready at once.
const PLAIN: usize = 4096;

/// Where the bits come from.
///
/// After a byte 0xFF the next one has only seven bits, for the data never to look
/// like a marker. That is undone here, some KB at a time: then all bytes that are
/// read are alike.
#[derive(Clone)]
struct Far {
    bits: Bits,
    /// The next byte of the file.
    at: usize,
    plain: Box<[u8; PLAIN + 16]>,
    /// The bits in `plain`.
    len: usize,
    /// The scan has ended, and so many zeros have been put behind it.
    ended: bool,
    over: usize,
}

impl Far {
    fn new(at: usize) -> Far {
        let bits = Bits { held: 0, have: 0, at: PLAIN };
        Far { bits, at, plain: Box::new([0; PLAIN + 16]), len: PLAIN * 8, ended: false, over: 0 }
    }

    /// Fill `plain` again, but for its last 8 bytes, or less.
    #[cold]
    #[inline(never)]
    fn more(&mut self, data: &[u8]) {
        let from = self.bits.at;
        self.plain.copy_within(from..self.len.div_ceil(8), 0);
        self.len -= from * 8;
        self.bits.at = 0;
        if !self.ended {
            self.unstuff(data);
        }
        if self.ended {
            self.plain[self.len.div_ceil(8)..].fill(0);
            self.over += PLAIN * 8 - self.len;
            self.len = PLAIN * 8;
        }
    }

    /// Put the file's next bytes behind those in `plain`.
    fn unstuff(&mut self, data: &[u8]) {
        const HIGH: u64 = 0x8080_8080_8080_8080;
        // The next byte's place, and the bits in front of it that make no whole one.
        let (mut out, mut odd) = (self.len / 8, self.len as u32 % 8);
        let mut held = self.plain[out] as u64 >> (8 - odd);
        while out < PLAIN - 8 {
            let left = data.get(self.at..).unwrap_or(&[]);
            let next = match left.first_chunk() {
                Some(eight) => u64::from_be_bytes(*eight),
                None => left.iter().rev().fold(0, |v, &b| v >> 8 | (b as u64) << 56),
            };
            // (A set bit for each byte that is 0xFF.)
            let full = next & (next & !HIGH).wrapping_add(!HIGH / 127) & HIGH;
            let before = (full.leading_zeros() / 8).min(left.len() as u32).min(7);
            let (bytes, n) = if before > 0 {
                held = held << (8 * before) | next >> (64 - 8 * before);
                (before, 8 * before)
            } else if let [0xFF, b @ 0..0x80, ..] = *left {
                held = held << 15 | 0xFF << 7 | b as u64;
                (2, 15)
            } else {
                // (0xFF and a byte from 0x80 on are a marker.)
                self.ended = true;
                break;
            };
            self.at += bytes as usize;
            odd += n;
            self.plain[out..out + 8].copy_from_slice(&(held << (64 - odd)).to_be_bytes());
            out += odd as usize / 8;
            odd %= 8;
            held &= (1 << odd) - 1;
        }
        self.len = out * 8 + odd as usize;
    }

    /// `Bits::code`, for any there is.
    #[cold]
    #[inline(never)]
    fn code(&mut self, data: &[u8], k: u32, top: u32, bits: u32) -> u32 {
        let mut b = self.bits;
        b.fill(data, self);
        let zeros = b.held.leading_zeros();
        if zeros > top {
            // (Taken: `short` sees then whether they are those behind the end.)
            b.skip(48);
            self.bits = b;
            return u32::MAX;
        }
        // (56 bits are sure to be there. More zeros than that, 57, stand in front where
        // there are few errors for the most of 16 bits: 7 bits' worth, with a large NEAR.)
        let first = zeros.min(48);
        b.skip(first);
        b.fill(data, self);
        b.skip(zeros + 1 - first);
        b.fill(data, self);
        let n = if zeros < top { k } else { bits };
        let low = b.take(n) as u32;
        self.bits = b;
        if zeros < top { zeros << k | low } else { low + 1 }
    }

    /// The bits that are ready and not read; below 0: more has been read than there was.
    fn left(&self) -> isize {
        // (Those in `Bits::held` may have stood in front of what `plain` holds now.)
        (self.len + self.bits.have as usize) as isize - (self.over + self.bits.at * 8) as isize
    }

    /// There are more than 8 bytes behind what has been read.
    fn more_behind(&self, data: &[u8]) -> bool {
        // (Not ended: `plain` is full, or the marker comes at once.)
        let behind = data.get(self.at..).unwrap_or(&[]);
        self.left() > 64 || !self.ended && behind.len() > 8 && !behind[..8].windows(2).any(|two| two[0] == 0xFF && two[1] >= 0x80)
    }

    /// More has been read than there was.
    fn short(&self) -> bool {
        self.left() < 0
    }
}

impl Bits {
    /// Have at least 56 bits, zeros behind the end.
    #[inline(always)]
    fn fill(&mut self, data: &[u8], far: &mut Far) {
        if self.at >= PLAIN - 16 {
            far.bits = *self;
            far.more(data);
            *self = far.bits;
        }
        // SAFETY: 8 bytes from 16 or more before the end of `plain`.
        let next = u64::from_be(unsafe { far.plain.as_ptr().add(self.at).cast::<u64>().read_unaligned() });
        self.held |= next >> self.have;
        self.at += ((63 ^ self.have) >> 3) as usize;
        self.have |= 56;
    }

    #[inline(always)]
    fn skip(&mut self, n: u32) {
        debug_assert!(n <= self.have);
        self.held <<= n;
        self.have -= n;
    }

    /// The next `n` bits, 0 to 32.
    #[inline(always)]
    fn take(&mut self, n: u32) -> usize {
        let v = self.held >> 1 >> (63 - n);
        self.skip(n);
        v as usize
    }

    /// The code of an error (A.5.3) with `k` low bits: `top` zeros at most, else
    /// what follows is the number itself, less one, in `bits` bits.
    ///
    /// `k` comes last of all that is known here, so as little as can be is done
    /// with it.
    #[inline(always)]
    fn code(&mut self, data: &[u8], far: &mut Far, k: u32, top: u32, bits: u32) -> u32 {
        let zeros = self.held.leading_zeros();
        // (The one before the low bits comes along: it is taken off again.)
        let from_one = self.held << (zeros & 63);
        if zeros >= top || zeros + 1 + k > self.have {
            far.bits = *self;
            let code = far.code(data, k, top, bits);
            *self = far.bits;
            return code;
        }
        self.held = from_one << 1 << k;
        self.have -= zeros + 1 + k;
        ((from_one >> (63 - k)) as u32).wrapping_add(zeros.wrapping_sub(1) << k)
    }
}

/// A scan that is being read. A copy of it goes on where it was.
///
/// Samples have 16 bits here, whatever the file's have: 8 were no faster, and all
/// this would be there twice.
#[derive(Clone)]
pub struct Scan {
    coding: Coding,
    /// Read by the code for new CPUs (`new_cpu`).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    newest: bool,
    mixed: Mixed,
    parts: usize,
    width: usize,
    far: Far,
    contexts: Box<[Context; CONTEXTS]>,
    /// How the runs went (RUNindex), by component.
    runs: [u32; 4],
    /// The row above and the one being read, for each component or, mixed by
    /// sample, together; a pixel longer on either side.
    above: Vec<u16>,
    here: Vec<u16>,
    /// Room for `grade_row`. (Taken with the first row, as is `above`.)
    marks: Vec<i16>,
    steps: Vec<i16>,
}

/// What is worked out once for a coding, and read by all that read by it.
pub struct Tables {
    coding: Coding,
    /// 16 times the grade of `corner - left`, by `left - corner`, which goes from
    /// -`most` to `most` + 1; then the same of the opposite.
    grades: Vec<i8>,
    /// `Coding::shares`.
    shares: Vec<u64>,
    shorts: &'static [i32],
}

/// The bits of the codes that are looked up.
const SHORT: u32 = 8;

/// For each `Context::k`, `less` and the next `SHORT` bits: the error, below it its
/// size and, lowest, the bits its code takes. 0 where that is longer.
fn short_codes() -> &'static [i32] {
    static CODES: OnceLock<Vec<i32>> = OnceLock::new();
    CODES.get_or_init(make_short_codes)
}

fn make_short_codes() -> Vec<i32> {
    let mut all = vec![0; 64 << SHORT];
    for (at, v) in all.iter_mut().enumerate().take(32 << SHORT) {
        let (k, less) = (at as u32 >> (SHORT + 1), at as u32 >> SHORT & 1);
        let next = (at as u32) << (32 - SHORT);
        let len = next.leading_zeros() + 1 + k;
        if len <= SHORT {
            let low = next << (len - k) >> 1 >> (31 - k);
            let (e, size) = error(next.leading_zeros() << k | low, less & (k == 0) as u32);
            *v = e << 16 | (size << 8 | len) as i32;
        }
    }
    all
}

/// The error a code stands for, and its size. `less`: 1 if those below 0 have the
/// shorter ones.
#[inline(always)]
fn error(code: u32, less: u32) -> (i32, u32) {
    let code = code ^ less;
    let sign = -((code & 1) as i32);
    // (-1 is 0 for them.)
    ((code >> 1) as i32 ^ sign, (code + 1) >> 1)
}

impl Tables {
    pub fn new(coding: Coding) -> Result<Tables, Error> {
        let (most, near, [t1, t2, t3]) = (coding.most, coding.near, coding.steps);
        let len = 2 * most as usize + 2;
        let mut grades = room::filled(2 * len)?;
        let (row, opposite) = grades.split_at_mut(len);
        let mut from = 0;
        // (The first difference of the next grade, from -4 on.)
        for (grade, next) in (-4..=4).zip([1 - t3, 1 - t2, 1 - t1, -near, near + 1, t1, t2, t3, most + 2]) {
            let to = ((next + most).max(0) as usize).clamp(from, len);
            row[from..to].fill(-16 * grade);
            opposite[from..to].fill(16 * grade);
            from = to;
        }
        Ok(Tables { coding, grades, shares: coding.shares(), shorts: short_codes() })
    }
}

/// How the row above goes on beside each sample: 16 times 81 D1 + 9 D2, for a row
/// below `above`, whose neighbours are `n` apart. `steps`: room for D1.
#[inline(never)]
fn grade_row(coding: &Coding, above: &[u16], n: usize, marks: &mut [i16], steps: &mut [i16]) {
    let steps = &mut steps[..marks.len() + n];
    let pairs = steps.iter_mut().zip(above[n..].iter().zip(above));
    if coding.steps[2] < i16::MAX as i32 {
        // (Differences beyond that count as that.)
        let (near, [t1, t2, t3]) = (coding.near as i16, coding.steps.map(|t| t as i16));
        for (s, (&b, &c)) in pairs {
            let d = ((b ^ 0x8000) as i16).saturating_sub((c ^ 0x8000) as i16);
            let up = (d > near) as i16 + (d >= t1) as i16 + (d >= t2) as i16 + (d >= t3) as i16;
            *s = up - ((d < -near) as i16 + (d <= -t1) as i16 + (d <= -t2) as i16 + (d <= -t3) as i16);
        }
    } else {
        pairs.for_each(|(s, (&b, &c))| *s = coding.grade(b as i32 - c as i32) as i16);
    }
    for ((m, &d1), &d2) in marks.iter_mut().zip(&steps[n..]).zip(&*steps) {
        *m = 16 * (81 * d1 + 9 * d2);
    }
}

impl Scan {
    /// The scan whose data begins at `at`.
    pub fn new(coding: Coding, mixed: Mixed, parts: usize, width: usize, at: usize) -> Result<Scan, Error> {
        Ok(Scan {
            coding,
            newest: new_cpu(),
            mixed,
            parts,
            width,
            far: Far::new(at),
            contexts: Box::new(coding.fresh()),
            runs: [0; 4],
            above: Vec::new(),
            here: room::filled(parts * (width + 2))?,
            marks: Vec::new(),
            steps: Vec::new(),
        })
    }

    /// Once more.
    pub fn copied(&self) -> Result<Scan, Error> {
        let Scan { coding, newest, mixed, parts, width, ref far, ref contexts, runs, ref above, ref here, ref marks, ref steps } = *self;
        let [above, here] = [room::copied(above)?, room::copied(here)?];
        let [marks, steps] = [room::copied(marks)?, room::copied(steps)?];
        Ok(Scan { coding, newest, mixed, parts, width, far: far.clone(), contexts: contexts.clone(), runs, above, here, marks, steps })
    }

    /// Room for what a row is worked out in, before the first and after `rest`.
    pub fn ready(&mut self) -> Result<(), Error> {
        let apart = if self.mixed == Mixed::BySample { self.parts } else { 1 };
        fn room<T: Copy + Default>(v: &mut Vec<T>, len: usize) -> Result<(), Error> {
            room::more(v, len.saturating_sub(v.len()))?;
            v.resize(len, T::default());
            Ok(())
        }
        room(&mut self.above, self.here.len())?;
        room(&mut self.marks, self.width * apart)?;
        room(&mut self.steps, (self.width + 1) * apart)
    }

    /// Begin anew at `at`, as after a restart marker.
    pub fn restart(&mut self, at: usize) {
        (self.far, *self.contexts, self.runs) = (Far::new(at), self.coding.fresh(), [0; 4]);
        self.here.fill(0);
    }

    #[cfg(test)]
    pub fn for_old_cpus(self) -> Scan {
        Scan { newest: false, ..self }
    }

    /// The bytes that a scan with these parameters holds.
    pub fn holds(parts: usize, width: usize) -> usize {
        8 * parts * width + 16 * CONTEXTS + PLAIN
    }

    /// Where in the file it has come to.
    pub fn at(&self) -> usize {
        self.far.at
    }

    /// Give back what it can go on without, a quarter of it is left (`big` holds many).
    pub fn rest(&mut self) {
        (self.above, self.marks, self.steps) = Default::default();
    }

    /// The next row of `data`, the whole file.
    pub fn row(&mut self, data: &[u8], tables: &Tables) -> Result<(), Broken> {
        let read = self.read_row(data, tables);
        // (Zeros stand behind the end, which are no code.)
        if self.far.short() { Err(Broken::Short) } else { read }
    }

    /// Whether data is left where the scan, or the part up to a restart marker,
    /// should end.
    pub fn more_behind(&self, data: &[u8]) -> bool {
        self.far.more_behind(data)
    }

    fn read_row(&mut self, data: &[u8], tables: &Tables) -> Result<(), Broken> {
        assert!(tables.coding == self.coding);
        // (`ready` made them.)
        assert!(self.above.len() == self.here.len());
        std::mem::swap(&mut self.above, &mut self.here);
        let kind = self.coding.kind();
        if self.mixed == Mixed::BySample {
            let (n, w) = (self.parts, self.width * self.parts);
            self.above.copy_within(w..w + n, w + n);
            self.here[..n].copy_from_slice(&self.above[n..2 * n]);
            grade_row(&self.coding, &self.above, n, &mut self.marks, &mut self.steps);
            return match (n, kind) {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the CPU has all that is used (`new_cpu`).
                (3, 2) if self.newest => unsafe { self.new_pixels(data, tables) },
                (_, 1..) => self.pixels::<1>(data, tables, n),
                (_, 0) => self.pixels::<0>(data, tables, n),
            };
        }
        for part in 0..self.parts {
            let at = part * (self.width + 2);
            self.above[at + self.width + 1] = self.above[at + self.width];
            self.here[at] = self.above[at + 1];
            grade_row(&self.coding, &self.above[at..], 1, &mut self.marks, &mut self.steps);
            match kind {
                #[cfg(target_arch = "x86_64")]
                // SAFETY: as above.
                2 if self.newest => unsafe { self.new_line::<2>(data, tables, part)? },
                #[cfg(target_arch = "x86_64")]
                // SAFETY: as above.
                0 if self.newest => unsafe { self.new_line::<0>(data, tables, part)? },
                0 => self.line::<0>(data, tables, part)?,
                _ => self.line::<1>(data, tables, part)?,
            }
        }
        Ok(())
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
    unsafe fn new_line<const KIND: u8>(&mut self, data: &[u8], tables: &Tables, part: usize) -> Result<(), Broken> {
        self.line::<KIND>(data, tables, part)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
    unsafe fn new_pixels(&mut self, data: &[u8], tables: &Tables) -> Result<(), Broken> {
        self.pixels::<2>(data, tables, 3)
    }

    /// The samples of component `part` in the row just read, and how far apart
    /// they are.
    pub fn part(&self, part: usize) -> (&[u16], usize) {
        if self.mixed == Mixed::BySample {
            (&self.here[self.parts + part..self.here.len() - self.parts], self.parts)
        } else {
            (&self.here[part * (self.width + 2) + 1..][..self.width], 1)
        }
    }

    /// The next row of a component that is not mixed with others, once it is graded.
    #[inline(always)]
    fn line<const KIND: u8>(&mut self, data: &[u8], tables: &Tables, part: usize) -> Result<(), Broken> {
        let (w, coding, far) = (self.width, self.coding.known::<KIND>(), &mut self.far);
        let at = part * (w + 2)..(part + 1) * (w + 2);
        let (above, here) = (&self.above[at.clone()], &mut self.here[at]);
        let (grades, marks, shares, shorts) = (&tables.grades[..], &self.marks[..w], &tables.shares[..], tables.shorts);
        assert!(shorts.len() == 64 << SHORT);
        let most = coding.most;
        // The place of the difference 0, and from there to the opposite sign's.
        let (zero, other) = (most as isize, 2 * most as isize + 2);
        assert!(above.len() == w + 2 && here.len() == w + 2 && grades.len() == 2 * other as usize && shares.len() > coding.reset as usize);
        let top = coding.limit - coding.bits - 1;
        let mut bits = far.bits;
        let contexts: *mut Context = self.contexts.as_mut_ptr();
        let mut left = here[0] as i32;
        let mut x = 0;
        while x < w {
            bits.fill(data, far);
            // SAFETY: x < w, and the slices are as long as asserted. All samples
            // are 0..=most (`value`), so their differences are in the table. A mark
            // is 0 or 16 times 9 to 360 or less, a grade adds 4 at most: below CONTEXTS.
            let (mark, up, corner) = unsafe {
                (*marks.get_unchecked(x) as isize, *above.get_unchecked(x + 1) as i32, *above.get_unchecked(x) as i32)
            };
            let mut sign = mark >> 15;
            // (All that can be done before `left` is known.)
            let row = grades.as_ptr().wrapping_offset(zero + (other & sign) - corner as isize);
            let grade = unsafe { *row.offset(left as isize) } as isize;
            let mut place = (mark ^ sign) - sign + grade;
            if mark == 0 {
                if grade == 0 {
                    // SAFETY: as above; nobody else has the contexts.
                    let contexts = unsafe { &mut *contexts.cast::<[Context; CONTEXTS]>() };
                    let run = &mut self.runs[part];
                    if KIND == 1 {
                        (bits, x) = run_apart(&self.coding, contexts, bits, data, far, run, above, here, x, 1, false)?;
                    } else {
                        x = read_run(&coding, contexts, &mut bits, data, far, run, above, here, x, 1, false)?;
                    }
                    left = here[x] as i32;
                    continue;
                }
                sign = grade >> 7;
                place = (grade ^ sign) - sign;
            }
            // SAFETY: as above.
            let context = unsafe { &mut *contexts.cast::<u8>().offset(place).cast::<Context>() };
            left = unsafe { sample::<KIND>(&coding, context, shares, shorts, &mut bits, data, far, top, sign as i32, left, up, corner)? };
            // SAFETY: as above.
            unsafe { *here.get_unchecked_mut(x + 1) = left as u16 };
            x += 1;
        }
        far.bits = bits;
        Ok(())
    }

    /// The next row of `n` components mixed by sample, once it is graded.
    #[inline(always)]
    fn pixels<const KIND: u8>(&mut self, data: &[u8], tables: &Tables, n: usize) -> Result<(), Broken> {
        let (w, coding, far) = (self.width * n, self.coding.known::<KIND>(), &mut self.far);
        let (above, here) = (&self.above[..], &mut self.here[..]);
        let (grades, marks, shares, shorts) = (&tables.grades[..], &self.marks[..w], &tables.shares[..], tables.shorts);
        assert!(shorts.len() == 64 << SHORT);
        let zero = coding.most as isize;
        assert!((1..=4).contains(&n) && above.len() == w + 2 * n && here.len() == w + 2 * n && grades.len() == 4 * zero as usize + 4);
        assert!(shares.len() > coding.reset as usize);
        let top = coding.limit - coding.bits - 1;
        let mut bits = far.bits;
        let contexts: *mut Context = self.contexts.as_mut_ptr();
        let mut x = 0;
        while x < w {
            let mut places = [0i32; 4];
            let mut flat = 0;
            for i in 0..n {
                // SAFETY: as in `line`: x + i < w.
                unsafe {
                    let mark = *marks.get_unchecked(x + i) as i32;
                    let d = *here.get_unchecked(x + i) as i32 - *above.get_unchecked(x + i) as i32;
                    places[i] = mark + *grades.get_unchecked((zero + d as isize) as usize) as i32;
                }
                flat |= places[i];
            }
            bits.fill(data, far);
            if flat == 0 {
                // SAFETY: as in `line`.
                let contexts = unsafe { &mut *contexts.cast::<[Context; CONTEXTS]>() };
                (bits, x) = run_apart(&self.coding, contexts, bits, data, far, &mut self.runs[0], above, here, x, n, true)?;
                continue;
            }
            for (i, &place) in places[..n].iter().enumerate() {
                let sign = place >> 31;
                // SAFETY: as in `line`.
                unsafe {
                    let context = &mut *contexts.cast::<u8>().add(place.unsigned_abs() as usize).cast::<Context>();
                    let (left, up, corner) =
                        (*here.get_unchecked(x + i) as i32, *above.get_unchecked(x + i + n) as i32, *above.get_unchecked(x + i) as i32);
                    let v = sample::<KIND>(&coding, context, shares, shorts, &mut bits, data, far, top, sign, left, up, corner)?;
                    *here.get_unchecked_mut(x + i + n) = v as u16;
                }
            }
            x += n;
        }
        far.bits = bits;
        Ok(())
    }
}

/// Read the run of the `n` samples in front of `x`, and the pixel that ends it (A.7),
/// where the row goes on so long: the place behind them. `mixed`: by sample.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn read_run(
    coding: &Coding,
    contexts: &mut [Context; CONTEXTS],
    bits: &mut Bits,
    data: &[u8],
    far: &mut Far,
    run: &mut u32,
    above: &[u16],
    here: &mut [u16],
    x: usize,
    n: usize,
    mixed: bool,
) -> Result<usize, Broken> {
    // The samples still to come, and those of the run.
    let left = here.len() - 2 * n - x;
    // What the set bits in front stand for, all at once.
    let (from, ones) = (*run as usize & 31, bits.held.leading_ones());
    let to = from + ones as usize;
    let long = if to < 32 { (LONG[to] - LONG[from]) as usize * n } else { left };
    let len = if long < left {
        // (47 bits at most, and there are 56.)
        bits.skip(ones + 1);
        *run = to as u32;
        let len = long + bits.take(RUNS[to] as u32) * n;
        // (One that goes to the row's end says so with a set bit.)
        if len >= left {
            return Err(Broken::Wrong);
        }
        len
    } else {
        let len;
        (*bits, len) = run_to_the_end(*bits, data, far, run, left, n)?;
        len
    };
    if n == 1 {
        let same = here[x];
        // (Most are short. What is behind them comes only now.)
        match here[x + 1..].first_chunk_mut::<16>() {
            Some(some) if len <= 16 => *some = [same; 16],
            _ => here[x + 1..][..len].fill(same),
        }
    } else {
        for i in x + n..x + n + len {
            here[i] = here[i - n];
        }
    }
    let x = x + len;
    if len == left {
        return Ok(x);
    }
    for i in x..x + n {
        let v = end_of_run(coding, contexts, bits, data, far, RUNS[*run as usize] as u32, here[i] as i32, above[i + n] as i32, mixed)?;
        here[i + n] = v as u16;
    }
    *run = run.saturating_sub(1);
    Ok(x + n)
}

/// The length of a run whose set bits reach the row's end, `left` samples on, or
/// may do so.
#[cold]
#[inline(never)]
fn run_to_the_end(mut bits: Bits, data: &[u8], far: &mut Far, run: &mut u32, left: usize, n: usize) -> Result<(Bits, usize), Broken> {
    let mut long = 0;
    loop {
        // (There are 16 bits at least.)
        let j = RUNS[*run as usize] as u32;
        let set = (bits.held as i64) < 0;
        bits.skip(1);
        if !set {
            long += bits.take(j) * n;
            return if long < left { Ok((bits, long)) } else { Err(Broken::Wrong) };
        }
        long += n << j;
        if long <= left {
            *run = (*run + 1).min(31);
        }
        if long >= left {
            return Ok((bits, left));
        }
        bits.fill(data, far);
    }
}

/// `read_run`, there once for the kinds of scans in which runs are rarer.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn run_apart(
    coding: &Coding,
    contexts: &mut [Context; CONTEXTS],
    mut bits: Bits,
    data: &[u8],
    far: &mut Far,
    run: &mut u32,
    above: &[u16],
    here: &mut [u16],
    x: usize,
    n: usize,
    mixed: bool,
) -> Result<(Bits, usize), Broken> {
    let x = read_run(coding, contexts, &mut bits, data, far, run, above, here, x, n, mixed)?;
    Ok((bits, x))
}

/// The sample that has the error `e` against `guess`, the other way round for a
/// `sign` of -1: 0 to `most` whatever they are.
#[inline(always)]
fn value<const KIND: u8>(coding: &Coding, guess: i32, e: i32, sign: i32) -> i32 {
    if KIND > 0 {
        return (guess - sign + (e ^ sign)) & coding.most;
    }
    let width = 2 * coding.near + 1;
    let v = guess + ((e ^ sign) - sign) * width;
    let around = coding.range * width;
    let v = if v < -coding.near {
        v + around
    } else if v > coding.most + coding.near {
        v - around
    } else {
        v
    };
    v.clamp(0, coding.most)
}

/// The middle one of `left`, `up` and `left + up - corner`.
#[inline(always)]
fn guess(left: i32, up: i32, corner: i32) -> i32 {
    let (low, high) = (unforeseen(left < up, left, up), unforeseen(left < up, up, left));
    let flat = left + up - corner;
    let flat = unforeseen(flat < low, low, flat);
    unforeseen(flat > high, high, flat)
}

/// Read a sample whose neighbours are `left`, `up` and, between them, `corner`.
///
/// # Safety
/// As `Context::learn`.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn sample<const KIND: u8>(
    coding: &Coding,
    context: &mut Context,
    shares: &[u64],
    shorts: &[i32],
    bits: &mut Bits,
    data: &[u8],
    far: &mut Far,
    top: u32,
    sign: i32,
    left: i32,
    up: i32,
    corner: i32,
) -> Result<i32, Broken> {
    let guess = guess(left, up, corner) + ((context.c as i32 ^ sign) - sign);
    let guess = if guess as u32 <= coding.most as u32 { guess } else { clamped(guess, coding.most) };
    let (k, less) = (context.k as usize, context.less as usize);
    let short = if KIND == 2 { *shorts.get_unchecked(((2 * k + less) << SHORT) + (bits.held >> (64 - SHORT)) as usize) } else { 0 };
    let (e, size) = if short != 0 && short as u8 as u32 <= bits.have {
        bits.skip(short as u8 as u32);
        (short >> 16, (short >> 8) as u8 as u32)
    } else {
        let code = bits.code(data, far, k as u32, top, coding.bits);
        if code > coding.range as u32 {
            return Err(Broken::Wrong);
        }
        error(code, less as u32 & (k == 0) as u32)
    };
    context.learn(shares, e, size, 2 * coding.near + 1, coding.reset);
    Ok(value::<KIND>(coding, guess, e, sign))
}

#[cold]
#[inline(never)]
fn clamped(guess: i32, most: i32) -> i32 {
    guess.clamp(0, most)
}

/// Read the sample that ends a run of `left`, below `up` (A.7.2). `mixed`: one of
/// several.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn end_of_run(
    coding: &Coding,
    contexts: &mut [Context; CONTEXTS],
    bits: &mut Bits,
    data: &[u8],
    far: &mut Far,
    j: u32,
    left: i32,
    up: i32,
    mixed: bool,
) -> Result<i32, Broken> {
    let equal = !mixed && (left - up).abs() <= coding.near;
    let context = &mut contexts[JUMP + equal as usize];
    let k = context.low_bits_after_run(equal);
    bits.fill(data, far);
    let m = bits.code(data, far, k, coding.limit - j - 1 - coding.bits - 1, coding.bits);
    if m > coding.range as u32 {
        return Err(Broken::Wrong);
    }
    let both = m as i32 + equal as i32;
    // (An odd one says that the error has the less likely sign.)
    let less = 2 * context.b < context.n as i32;
    let size = (both + 1) >> 1;
    let below = ((k != 0 || !less) as i32) == (both & 1);
    let e = if below { -size } else { size };
    context.learn_after_run(e, m as i32, equal, coding.reset);
    let (guess, sign) = (unforeseen(equal, left, up), -((!equal && left > up) as i32));
    Ok(value::<0>(coding, guess, e, sign))
}
