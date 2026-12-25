//! What reading and writing a JPEG-LS scan have in common (ITU-T T.87, annex A):
//! its parameters, the 365 kinds of surroundings a sample can have (contexts),
//! and what is learnt of each of them on the way.

use std::hint::cold_path;

/// Contexts: 365 for single samples, then the two that end a run.
pub const CONTEXTS: usize = 367;
/// Of the two that end a run, the one after a jump (RItype 0); equal
/// neighbours have the next.
pub const JUMP: usize = 365;

/// How long a run a set bit stands for, as a power of two, by how the runs
/// before it went (A.2.1).
pub const RUNS: [u8; 32] =
    [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// What so many set bits stand for together, from the first of `RUNS` on.
pub const LONG: [u32; 32] = {
    let (mut long, mut i) = ([0; 32], 1);
    while i < 32 {
        long[i] = long[i - 1] + (1 << RUNS[i - 1]);
        i += 1;
    }
    long
};

/// The parameters of a scan. (All but `near` may be the file's own.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coding {
    /// The largest value of a sample, 1 to 65535.
    pub most: i32,
    /// How far a sample may be off. 0: lossless.
    pub near: i32,
    /// The steps between small and large differences.
    pub steps: [i32; 3],
    /// A context forgets half of what it has learnt after so many samples.
    pub reset: i32,
    /// How many different errors there are (RANGE), and the bits for them (qbpp).
    pub range: i32,
    pub bits: u32,
    /// The most bits a sample takes (LIMIT).
    pub limit: u32,
}

impl Coding {
    /// The parameters the standard has for samples up to `most` (C.2.4.1.1).
    pub fn new(most: i32, near: i32) -> Coding {
        let clamp = |v: i32, least: i32| if v > most || v < least { least } else { v };
        let steps = if most >= 128 {
            let f = (most.min(4095) + 128) >> 8;
            [f + 2 + 3 * near, 4 * f + 3 + 5 * near, 17 * f + 4 + 7 * near]
        } else {
            let f = 256 / (most + 1);
            [(3 / f + 3 * near).max(2), (7 / f + 5 * near).max(3), (21 / f + 7 * near).max(4)]
        };
        let t1 = clamp(steps[0], near + 1);
        let t2 = clamp(steps[1], t1);
        Coding { reset: 64, ..Coding::own(most, near, [t1, t2, clamp(steps[2], t2)], 64) }
    }

    /// With steps and a reset of the file's own.
    pub fn own(most: i32, near: i32, steps: [i32; 3], reset: i32) -> Coding {
        let wide = |v: i32| 32 - (v - 1).leading_zeros(); // (the bits for v different values)
        let range = (most + 2 * near) / (2 * near + 1) + 1;
        let deep = wide(most + 1).max(2);
        Coding { most, near, steps, reset, range, bits: wide(range), limit: 2 * (deep + deep.max(8)) }
    }

    /// Whether the values wrap around as those of so many bits do: then a sample
    /// is its guess and its error, and the bits above are dropped.
    pub fn wraps(&self) -> bool {
        self.near == 0 && self.range & (self.range - 1) == 0
    }

    /// -4 to 4 for a difference between two neighbours (A.3.3).
    #[inline(always)]
    pub fn grade(&self, d: i32) -> i32 {
        let [t1, t2, t3] = self.steps;
        let up = (d > self.near) as i32 + (d >= t1) as i32 + (d >= t2) as i32 + (d >= t3) as i32;
        up - ((d < -self.near) as i32 + (d <= -t1) as i32 + (d <= -t2) as i32 + (d <= -t3) as i32)
    }

    /// The same, with what is known of it when the program is built: 2 is the usual
    /// coding of 8 bits without loss, 1 any that `wraps`, 0 any.
    #[inline(always)]
    pub fn known<const KIND: u8>(self) -> Coding {
        match KIND {
            2 => Coding { most: 255, near: 0, reset: 64, range: 256, bits: 8, limit: 32, ..self },
            1 => Coding { near: 0, ..self },
            _ => self,
        }
    }

    /// The `KIND` it is of.
    pub fn kind(&self) -> u8 {
        let same = *self == Coding { steps: self.steps, ..Coding::new(255, 0) };
        if same { 2 } else { self.wraps() as u8 }
    }

    /// What nothing is known of yet (A.2.1).
    pub fn fresh(&self) -> [Context; CONTEXTS] {
        let a = ((self.range + 32) >> 6).max(2) as u32;
        // (The least k with 2^k >= a. Two times B is not below -N yet.)
        [Context { a, b: 0, c: 0, n: 1, k: (32 - (a - 1).leading_zeros()) as u8, less: 0 }; CONTEXTS]
    }

    /// 2^48 / `n`, a little less, for each `n` a context can have.
    pub fn shares(&self) -> Vec<u64> {
        (0..=self.reset as u64).map(|n| ((1 << 48) - 1) / n.max(1)).collect()
    }
}

/// Whether this CPU has AVX2 and the bit instructions: what goes through the
/// samples is there a second time for those, a third faster.
pub fn new_cpu() -> bool {
    #[cfg(target_arch = "x86_64")]
    return dfv_core::api::cpu_level() >= 3
        && is_x86_feature_detected!("bmi1")
        && is_x86_feature_detected!("bmi2")
        && is_x86_feature_detected!("lzcnt");
    #[cfg(not(target_arch = "x86_64"))]
    false
}

/// What has been learnt of a context (A, B, C and N of A.2), and what the next
/// error in it is coded by, worked out before it is needed.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct Context {
    /// The errors' sizes, summed up, and the errors. (For the two that end a run `b`
    /// is Nn: how many were below 0, up to 65,535.)
    pub a: u32,
    pub b: i32,
    /// What is added to a guess.
    pub c: i16,
    pub n: u16,
    /// The low bits of an error that are written as they are.
    pub k: u8,
    /// 1: more errors were below 0 than above. Those take the shorter codes then,
    /// where there are no low bits.
    pub less: u8,
}

impl Context {
    /// The bits written as they are for a mean error of `a / n`: the least `k` with
    /// `n * 2^k >= a`. `shares`: `Coding::shares`.
    ///
    /// # Safety
    /// `shares` has a place `n`.
    #[inline(always)]
    pub unsafe fn low_bits(shares: &[u64], n: u32, a: u32) -> u32 {
        // (Below a / n rounded up, and by less than one: `a` is less than 2^16 times
        // `n`. For the same reason this is 16 at most.)
        let whole = (a as u64).wrapping_mul(*shares.get_unchecked(n as usize)) >> 48;
        64 - whole.leading_zeros()
    }

    /// Take the error `e` of a sample into account (A.6), whose size is `size`.
    /// `width`: 2 near + 1.
    ///
    /// The next sample often has the same context, and waits for `k`.
    ///
    /// # Safety
    /// `shares` are those of the coding, whose reset is `reset`.
    #[inline(always)]
    pub unsafe fn learn(&mut self, shares: &[u64], e: i32, size: u32, width: i32, reset: i32) {
        let (mut a, mut b, mut n) = (self.a.wrapping_add(size), self.b + e * width, self.n as i32);
        if n == reset {
            cold_path();
            (a, b, n) = (a >> 1, b >> 1, n >> 1);
        }
        n += 1;
        self.k = Context::low_bits(shares, n as u32, a) as u8;
        // The guesses were too high, or too low, on average: C moves by one. (With
        // small errors that is rare, with large ones always so: one jump, and what
        // can't be foreseen without.)
        if (b + n - 1) as u32 >= n as u32 {
            let (low, high) = (b >> 31, !b >> 31);
            b += (n & low) - (n & high);
            // (B is 1 - N to 0 again.)
            b = (b & b >> 31) + n - 1;
            b = (b & !(b >> 31)) + 1 - n;
            self.c = (self.c as i32 + low - high).clamp(-128, 127) as i16;
        }
        (self.a, self.b, self.n) = (a, b, n as u16);
        if width == 1 {
            self.less = ((2 * b + n - 1) as u32 >> 31) as u8;
        }
    }

    /// The bits written as they are at the end of a run.
    #[inline(always)]
    pub fn low_bits_after_run(&self, equal: bool) -> u32 {
        // (The least k with n * 2^k >= a: where both have as many bits, or the next.)
        let (n, a) = (self.n as u64, self.a as u64 + if equal { self.n as u64 >> 1 } else { 0 });
        let k = n.leading_zeros().saturating_sub(a.leading_zeros());
        k + ((n << k) < a) as u32
    }

    /// Take the error `e` at the end of a run into account, which was coded as `m`
    /// (A.7.2.2).
    #[inline(always)]
    pub fn learn_after_run(&mut self, e: i32, m: i32, equal: bool, reset: i32) {
        self.b += (e < 0) as i32;
        self.a += ((m + 1 - equal as i32) >> 1) as u32;
        if self.n as i32 == reset {
            (self.a, self.n, self.b) = (self.a >> 1, self.n >> 1, self.b >> 1);
        }
        self.n += 1;
    }
}
