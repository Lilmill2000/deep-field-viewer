//! Undoing TIFF's horizontal predictor (2): every sample is stored as its
//! difference from the same sample of the pixel before (P6-R5y).
//!
//! A pixel waits for the one before it, so one at a time costs a cycle or two
//! each whatever the processor. Here as many as 16 bytes hold are summed among
//! themselves first, by halves (x, then x and the one before, then the two
//! before those), which waits for nothing, and only then the last pixel before
//! them is added to all. SSSE3 or NEON, for pixels of up to 8 bytes in samples of 8
//! and 16 bits; the plain loops do the rest, and all of it on other machines.

/// Undo the predictor on samples of `size` bytes (machine order), in place:
/// `rows` rows of `cols` pixels of `spp` samples, packed. The sums wrap, as
/// numpy's whole numbers do.
pub fn undo(buf: &mut [u8], rows: usize, cols: usize, spp: usize, size: usize) {
    undo_at(dfv_core::api::cpu_level(), buf, rows, cols, spp, size)
}

fn undo_at(level: i32, buf: &mut [u8], rows: usize, cols: usize, spp: usize, size: usize) {
    let row = cols * spp * size;
    if row == 0 {
        return;
    }
    for r in buf.chunks_exact_mut(row).take(rows) {
        let done = by_16(level, r, spp, size);
        match size {
            1 => plain::<1>(r, done, spp, |a, b| [a[0].wrapping_add(b[0])]),
            2 => plain::<2>(r, done, spp, |a, b| u16::from_le_bytes(a).wrapping_add(u16::from_le_bytes(b)).to_le_bytes()),
            4 => plain::<4>(r, done, spp, |a, b| u32::from_le_bytes(a).wrapping_add(u32::from_le_bytes(b)).to_le_bytes()),
            _ => plain::<8>(r, done, spp, |a, b| u64::from_le_bytes(a).wrapping_add(u64::from_le_bytes(b)).to_le_bytes()),
        }
    }
}

/// The row from byte `done` on, a pixel's start.
#[inline(always)]
fn plain<const S: usize>(r: &mut [u8], done: usize, spp: usize, add: impl Fn([u8; S], [u8; S]) -> [u8; S]) {
    let (samples, _) = r.as_chunks_mut::<S>();
    // (With the pixel in registers, for those there are most of.)
    #[inline(always)]
    fn pixels<const S: usize, const N: usize>(samples: &mut [[u8; S]], add: impl Fn([u8; S], [u8; S]) -> [u8; S]) {
        let mut last = [[0; S]; N];
        for px in samples.as_chunks_mut::<N>().0 {
            for (l, p) in last.iter_mut().zip(px) {
                *l = add(*l, *p);
                *p = *l;
            }
        }
    }
    match (done, spp) {
        (0, 1) => pixels::<S, 1>(samples, add),
        (0, 3) => pixels::<S, 3>(samples, add),
        _ => {
            for i in (done / S).max(spp)..samples.len() {
                samples[i] = add(samples[i - spp], samples[i]);
            }
        }
    }
}

/// The start of the row with vectors; the answer is how many bytes are done.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
fn by_16(level: i32, r: &mut [u8], spp: usize, size: usize) -> usize {
    if cfg!(target_arch = "x86_64") && level < 2 {
        return 0;
    }
    // SAFETY: the CPU has SSSE3 (its level says so), or it is an Arm, which all have NEON.
    unsafe {
        match (spp, size) {
            (1, 1) => sums::<1, 1>(r),
            (2, 1) => sums::<2, 1>(r),
            (3, 1) => sums::<3, 1>(r),
            (4, 1) => sums::<4, 1>(r),
            (1, 2) => sums::<2, 2>(r),
            (2, 2) => sums::<4, 2>(r),
            (3, 2) => sums::<6, 2>(r),
            (4, 2) => sums::<8, 2>(r),
            _ => 0,
        }
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn by_16(_level: i32, _r: &mut [u8], _spp: usize, _size: usize) -> usize {
    0
}

/// Pixels of `PX` bytes in samples of `S`: as many at a time as 16 bytes hold.
///
/// # Safety
/// On x86-64 the CPU must have SSSE3.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "ssse3"))]
unsafe fn sums<const PX: usize, const S: usize>(r: &mut [u8]) -> usize {
    let some = 16 / PX * PX;
    if r.len() < 16 {
        return 0;
    }
    // The last pixel of these, once more for each of the next.
    let last: [u8; 16] = std::array::from_fn(|i| (some - PX + i % PX) as u8);
    let (p, n) = (r.as_mut_ptr(), r.len());
    let last = v::load(last.as_ptr());
    let (mut at, mut before, mut x) = (0, v::zero(), v::load(p));
    loop {
        let mut far = PX;
        while far < some {
            x = v::add::<S>(x, v::up(x, far));
            far *= 2;
        }
        let sum = v::add::<S>(x, before);
        before = v::pick(sum, last);
        // (Read before the store below, which goes up to 4 bytes too far.)
        let more = at + some + 16 <= n;
        if more {
            x = v::load(p.add(at + some));
        }
        if some == 16 {
            v::store(p.add(at), sum);
        } else {
            // Without more to come what was read past these has to stay.
            let mut bytes = [0u8; 16];
            if more {
                v::store(p.add(at), sum);
            } else {
                v::store(bytes.as_mut_ptr(), sum);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.add(at), some);
            }
        }
        at += some;
        if !more {
            return at;
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod v {
    //! # Safety
    //! `load` and `store`: 16 bytes at `p`. `pick`: the CPU has SSSE3.
    use std::arch::x86_64::*;

    #[inline(always)]
    pub unsafe fn load(p: *const u8) -> __m128i {
        _mm_loadu_si128(p as *const __m128i)
    }

    #[inline(always)]
    pub unsafe fn store(p: *mut u8, x: __m128i) {
        _mm_storeu_si128(p as *mut __m128i, x)
    }

    #[inline(always)]
    pub unsafe fn zero() -> __m128i {
        _mm_setzero_si128()
    }

    #[inline(always)]
    pub unsafe fn add<const S: usize>(a: __m128i, b: __m128i) -> __m128i {
        if S == 1 { _mm_add_epi8(a, b) } else { _mm_add_epi16(a, b) }
    }

    /// `x` moved `n` bytes up, zeros below. (Known when it is compiled.)
    #[inline(always)]
    pub unsafe fn up(x: __m128i, n: usize) -> __m128i {
        match n {
            1 => _mm_slli_si128::<1>(x),
            2 => _mm_slli_si128::<2>(x),
            3 => _mm_slli_si128::<3>(x),
            4 => _mm_slli_si128::<4>(x),
            6 => _mm_slli_si128::<6>(x),
            8 => _mm_slli_si128::<8>(x),
            12 => _mm_slli_si128::<12>(x),
            _ => unreachable!(),
        }
    }

    #[inline(always)]
    pub unsafe fn pick(x: __m128i, which: __m128i) -> __m128i {
        // (Inlined where SSSE3 is on; here it is not known.)
        #[target_feature(enable = "ssse3")]
        unsafe fn shuffle(x: __m128i, which: __m128i) -> __m128i {
            _mm_shuffle_epi8(x, which)
        }
        shuffle(x, which)
    }
}

#[cfg(target_arch = "aarch64")]
mod v {
    //! # Safety
    //! `load` and `store`: 16 bytes at `p`.
    use std::arch::aarch64::*;

    #[inline(always)]
    pub unsafe fn load(p: *const u8) -> uint8x16_t {
        vld1q_u8(p)
    }

    #[inline(always)]
    pub unsafe fn store(p: *mut u8, x: uint8x16_t) {
        vst1q_u8(p, x)
    }

    #[inline(always)]
    pub unsafe fn zero() -> uint8x16_t {
        vdupq_n_u8(0)
    }

    #[inline(always)]
    pub unsafe fn add<const S: usize>(a: uint8x16_t, b: uint8x16_t) -> uint8x16_t {
        if S == 1 { vaddq_u8(a, b) } else { vreinterpretq_u8_u16(vaddq_u16(vreinterpretq_u16_u8(a), vreinterpretq_u16_u8(b))) }
    }

    /// `x` moved `n` bytes up, zeros below. (Known when it is compiled.)
    #[inline(always)]
    pub unsafe fn up(x: uint8x16_t, n: usize) -> uint8x16_t {
        match n {
            1 => vextq_u8::<15>(zero(), x),
            2 => vextq_u8::<14>(zero(), x),
            3 => vextq_u8::<13>(zero(), x),
            4 => vextq_u8::<12>(zero(), x),
            6 => vextq_u8::<10>(zero(), x),
            8 => vextq_u8::<8>(zero(), x),
            12 => vextq_u8::<4>(zero(), x),
            _ => unreachable!(),
        }
    }

    #[inline(always)]
    pub unsafe fn pick(x: uint8x16_t, which: uint8x16_t) -> uint8x16_t {
        vqtbl1q_u8(x, which)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kind of row against a sum a sample at a time, at every level, with
    /// lengths around those of the vectors; no byte behind the rows is touched.
    #[test]
    fn as_a_sample_at_a_time() {
        let mut state = 5u32;
        let mut any = || {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 13) as u8
        };
        for size in [1, 2, 4, 8] {
            for spp in 1..=6 {
                for cols in (1..=40).chain([257]) {
                    let row = cols * spp * size;
                    let from: Vec<u8> = (0..3 * row + 7).map(|_| any()).collect();
                    let mut want = from.clone();
                    for r in want[..2 * row].chunks_exact_mut(row) {
                        for i in spp..cols * spp {
                            let number = |r: &[u8], i: usize| (0..size).fold(0u64, |v, b| v | (r[i * size + b] as u64) << (8 * b));
                            let sum = number(r, i).wrapping_add(number(r, i - spp)).to_le_bytes();
                            r[i * size..][..size].copy_from_slice(&sum[..size]);
                        }
                    }
                    for level in 1..=dfv_core::api::cpu_level() {
                        let mut got = from.clone();
                        undo_at(level, &mut got, 2, cols, spp, size);
                        assert!(got == want, "{spp} samples of {size}, {cols} pixels, level {level}");
                    }
                }
            }
        }
    }
}
