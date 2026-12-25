//! Writing a JPEG-LS scan of one component, without loss, a row at a time.
//!
//! The writer knows all neighbours of a row's samples before: their surroundings
//! and the guesses are worked out for the whole row first (`Writer::look`), many
//! at once. What is left is a loop that corrects a guess, writes the error and
//! learns from it.

use super::coding::{new_cpu, Coding, Context, CONTEXTS, JUMP, RUNS};
use crate::error::Error;
use crate::room;
use std::hint::select_unpredictable as unforeseen;

/// The bits that make no 32 yet, in the lowest of `held`.
#[derive(Clone, Copy)]
struct Bits {
    held: u64,
    n: u32,
    /// The last byte written is an 0xFF: the next one has only seven bits.
    full: bool,
}

/// Bytes put one behind the other, into room that is there.
#[derive(Clone, Copy)]
struct Out(*mut u8);

impl Bits {
    /// Write the lowest `len` bits of `v`, which has no others: 32 at most.
    ///
    /// # Safety
    /// There is room for 8 bytes more.
    #[inline(always)]
    unsafe fn put(&mut self, out: &mut Out, v: u32, len: u32) {
        self.held = self.held << len | v as u64;
        self.n += len;
        if self.n >= 32 {
            let four = (self.held >> (self.n - 32)) as u32;
            let any_full = four & (four & 0x7F7F_7F7F).wrapping_add(0x0101_0101) & 0x8080_8080;
            if self.full || any_full != 0 {
                (*self, *out) = self.stuff(*out);
                return;
            }
            out.0.cast::<[u8; 4]>().write_unaligned(four.to_be_bytes());
            out.0 = out.0.add(4);
            self.n -= 32;
        }
    }

    /// Write whole bytes, one by one, and after each 0xFF a bit of 0.
    #[cold]
    #[inline(never)]
    unsafe fn stuff(mut self, mut out: Out) -> (Bits, Out) {
        while self.n >= 8 {
            self.n -= 8 - self.full as u32;
            let byte = (self.held >> self.n) as u8 & if self.full { 0x7F } else { 0xFF };
            self.full = byte == 0xFF;
            out.0.write(byte);
            out.0 = out.0.add(1);
        }
        (self, out)
    }

    /// Write the code of an error (A.5.3).
    ///
    /// # Safety
    /// There is room for 16 bytes more.
    #[inline(always)]
    unsafe fn code(&mut self, out: &mut Out, code: u32, k: u32, top: u32, bits: u32) {
        let zeros = code >> k;
        if zeros + k < 32 && zeros < top {
            self.put(out, 1 << k | code & ((1 << k) - 1), zeros + 1 + k);
        } else {
            (*self, *out) = self.long_code(*out, code, k, top, bits);
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn long_code(mut self, mut out: Out, code: u32, k: u32, top: u32, bits: u32) -> (Bits, Out) {
        let zeros = code >> k;
        let (zeros, low, n) = if zeros < top { (zeros, code & ((1 << k) - 1), k) } else { (top, code - 1, bits) };
        // (47 zeros at most, and 16 bits.)
        self.put(&mut out, 0, zeros / 2);
        self.put(&mut out, 0, zeros - zeros / 2);
        self.put(&mut out, 1 << n | low, n + 1);
        (self, out)
    }
}

/// A scan that is being written. (Samples of 16 bits, as in `Scan`.)
pub struct Writer {
    coding: Coding,
    /// Written by the code for new CPUs (`new_cpu`).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    newest: bool,
    contexts: Box<[Context; CONTEXTS]>,
    shares: Vec<u64>,
    /// How the runs went (RUNindex).
    run: u32,
    bits: Bits,
    /// The row above and this one, a sample longer on either side.
    above: Vec<u16>,
    here: Vec<u16>,
    /// 16 times the context of each sample of this row, and the sign; the guesses.
    places: Vec<i16>,
    guesses: Vec<u16>,
}

impl Writer {
    /// For rows of `width` samples up to `most`, which is a power of two less one.
    pub fn new(most: i32, width: usize) -> Result<Writer, Error> {
        let coding = Coding::new(most, 0);
        debug_assert!(coding.wraps());
        Ok(Writer {
            coding,
            newest: new_cpu(),
            contexts: Box::new(coding.fresh()),
            shares: coding.shares(),
            run: 0,
            bits: Bits { held: 0, n: 0, full: false },
            above: room::filled(width + 2)?,
            here: room::filled(width + 2)?,
            places: room::filled(width)?,
            guesses: room::filled(width)?,
        })
    }

    #[cfg(test)]
    pub fn for_old_cpus(self) -> Writer {
        Writer { newest: false, ..self }
    }

    /// Write the next row, which `fill` puts down, to the end of `out`.
    pub fn row(&mut self, out: &mut Vec<u8>, fill: &dyn Fn(&mut [u16])) -> Result<(), Error> {
        let w = self.places.len();
        std::mem::swap(&mut self.above, &mut self.here);
        fill(&mut self.here[1..=w]);
        self.above[w + 1] = self.above[w];
        self.here[0] = self.above[1];
        // (A sample takes 64 bits at most, with a run's end before it 80, and
        // each byte may bring one of the bits a byte more.)
        room::more(out, w * 12 + 64)?;
        #[cfg(target_arch = "x86_64")]
        if self.newest {
            #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt")]
            unsafe fn new(writer: &mut Writer, out: &mut Vec<u8>) {
                writer.codes(out)
            }
            // SAFETY: the CPU has all that (`new_cpu`).
            unsafe { new(self, out) };
            return Ok(());
        }
        self.codes(out);
        Ok(())
    }

    /// The contexts of a row's samples and their guesses.
    #[inline(always)]
    fn look(&mut self) {
        let w = self.places.len();
        let (above, here) = (&self.above[..w + 2], &self.here[..w + 2]);
        let coding = self.coding;
        let rows = above.iter().zip(&above[1..]).zip(&above[2..]).zip(here);
        for (((place, guess), (((&c, &b), &d), &a)), _) in self.places.iter_mut().zip(&mut self.guesses).zip(rows).zip(0..w) {
            let [a, b, c, d] = [a, b, c, d].map(i32::from);
            *place = (16 * (81 * coding.grade(d - b) + 9 * coding.grade(b - c) + coding.grade(c - a))) as i16;
            *guess = (a + b - c).max(a.min(b)).min(a.max(b)) as u16;
        }
    }

    #[inline(always)]
    fn codes(&mut self, out: &mut Vec<u8>) {
        self.look();
        let coding = self.coding.known::<1>();
        let w = self.places.len();
        let (places, guesses, here, shares) = (&self.places[..w], &self.guesses[..w], &self.here[..w + 2], &self.shares[..]);
        assert!(shares.len() > coding.reset as usize);
        let (mut bits, mut run) = (self.bits, self.run);
        let contexts: *mut Context = self.contexts.as_mut_ptr();
        let top = coding.limit - coding.bits - 1;
        let mut end = Out(out.spare_capacity_mut().as_mut_ptr().cast());
        let begin = end.0;
        let mut x = 0;
        while x < w {
            // SAFETY: x < w. The places are 16 times 1 to 364, or 0; nobody else
            // has the contexts. The room in `out` was made for the whole row.
            unsafe {
                let place = *places.get_unchecked(x) as i32;
                if place == 0 {
                    (bits, end, x) = self::run(&self.coding, &mut *contexts.cast(), bits, end, &mut run, &self.above, here, x);
                    continue;
                }
                let sign = place >> 31;
                let context = &mut *contexts.cast::<u8>().offset(((place ^ sign) - sign) as isize).cast::<Context>();
                let guess = *guesses.get_unchecked(x) as i32 + ((context.c as i32 ^ sign) - sign);
                let guess = unforeseen(guess < 0, 0, guess);
                let guess = unforeseen(guess > coding.most, coding.most, guess);
                let e = *here.get_unchecked(x + 1) as i32 - guess;
                let e = around(&coding, (e ^ sign) - sign);
                let k = context.k as u32;
                let less = context.less as u32 & (k == 0) as u32;
                let twice = ((e << 1) ^ (e >> 31)) as u32;
                bits.code(&mut end, twice ^ less, k, top, coding.bits);
                context.learn(shares, e, (twice + 1) >> 1, 1, coding.reset);
            }
            x += 1;
        }
        (self.bits, self.run) = (bits, run);
        // SAFETY: so many bytes have been written behind the end.
        unsafe { out.set_len(out.len() + end.0.offset_from(begin) as usize) };
    }

    /// The last bits.
    pub fn end(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        room::more(out, 16)?;
        let mut end = Out(out.spare_capacity_mut().as_mut_ptr().cast());
        let begin = end.0;
        // SAFETY: there is room for 16 bytes, and 6 are written at most.
        unsafe {
            (self.bits, end) = self.bits.stuff(end);
            // (No 0xFF in front of the marker that comes next.)
            if self.bits.n > 0 || self.bits.full {
                let n = 8 - self.bits.full as u32;
                let fill = if self.bits.n > n { 2 * n } else { n } - self.bits.n;
                self.bits.held <<= fill;
                self.bits.n += fill;
                while self.bits.n > 0 {
                    self.bits.n -= 8 - self.bits.full as u32;
                    let byte = (self.bits.held >> self.bits.n) as u8 & if self.bits.full { 0x7F } else { 0xFF };
                    self.bits.full = byte == 0xFF;
                    end.0.write(byte);
                    end.0 = end.0.add(1);
                }
            }
            out.set_len(out.len() + end.0.offset_from(begin) as usize);
        }
        Ok(())
    }
}

/// An error as the nearest of those that lead to the same sample.
#[inline(always)]
fn around(coding: &Coding, e: i32) -> i32 {
    let free = 32 - coding.bits;
    e << free >> free
}

/// Write the run that begins at `x`, and the sample behind it (A.7): where the row
/// goes on.
///
/// # Safety
/// There is room for all of it in `out`.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
unsafe fn run(
    coding: &Coding,
    contexts: &mut [Context; CONTEXTS],
    mut bits: Bits,
    mut out: Out,
    run: &mut u32,
    above: &[u16],
    here: &[u16],
    x: usize,
) -> (Bits, Out, usize) {
    let row = &here[1..here.len() - 1];
    let left = here[x];
    let mut end = x;
    while row.get(end..end + 16).is_some_and(|next| next == [left; 16]) {
        end += 16;
    }
    while end < row.len() && row[end] == left {
        end += 1;
    }
    let mut n = end - x;
    while n >> RUNS[*run as usize] > 0 {
        bits.put(&mut out, 1, 1);
        n -= 1 << RUNS[*run as usize];
        *run = (*run + 1).min(31);
    }
    let j = RUNS[*run as usize] as u32;
    if end == row.len() {
        if n > 0 {
            bits.put(&mut out, 1, 1);
        }
        return (bits, out, end);
    }
    bits.put(&mut out, n as u32, j + 1);
    let (left, up) = (left as i32, above[end + 1] as i32);
    let equal = left == up;
    let e = row[end] as i32 - up;
    let e = around(coding, if left > up { -e } else { e });
    let context = &mut contexts[JUMP + equal as usize];
    let k = context.low_bits_after_run(equal);
    // (The error's sign goes along where it is not the expected one.)
    let less = 2 * context.b < context.n as i32;
    let odd = if e < 0 { k != 0 || !less } else { e > 0 && k == 0 && less };
    let m = 2 * e.abs() - equal as i32 - odd as i32;
    bits.code(&mut out, m as u32, k, coding.limit - j - 1 - coding.bits - 1, coding.bits);
    context.learn_after_run(e, m, equal, coding.reset);
    *run = run.saturating_sub(1);
    (bits, out, end + 1)
}
