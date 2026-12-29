//! Undoing PNG's row filters.
//!
//! `out` is always a different row from `raw` and `prev`, so the previous
//! pixel is carried in registers rather than read back from memory. What
//! limits Sub, Average and Paeth is the chain from one pixel to the next, so
//! the work that does not depend on the pixel just decoded is done ahead of it.
//!
//! A row can be undone in parts, left to right (`row_part`), which is what
//! lets several threads work on consecutive rows at once, each a little
//! behind the one above it.
//!
//! The vector code is SSE2, which every x86-64 CPU has, with an SSE4.1 form
//! of Paeth where the CPU level allows it, and on 64-bit Arm NEON, which every
//! one has: the same loops, over the functions of unfilter_neon.rs. Other machines
//! get the plain loops.
use crate::cpu::Level;
#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

#[cfg(target_arch = "aarch64")]
#[path = "unfilter_neon.rs"]
mod neon;
#[cfg(target_arch = "aarch64")]
use neon::*;

/// The Paeth predictor as the PNG specification writes it.
#[inline(always)]
pub fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let pa = (b as i16 - c as i16).abs();
    let pb = (a as i16 - c as i16).abs();
    let pc = (a as i16 + b as i16 - 2 * c as i16).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Eight bytes at `p`, one to a 16-bit lane.
///
/// # Safety
/// `p[..8]` must be readable.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn lanes(p: *const u8) -> __m128i {
    _mm_unpacklo_epi8(_mm_loadl_epi64(p as *const __m128i), _mm_setzero_si128())
}

/// Lanes that are all zero.
///
/// # Safety
/// None is needed: SSE2 is part of x86-64.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn zeros() -> __m128i {
    _mm_setzero_si128()
}

/// The eight lanes, none above 255, as bytes to `p`.
///
/// # Safety
/// `p[..8]` must be writable.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn store(p: *mut u8, d: __m128i) {
    _mm_storel_epi64(p as *mut __m128i, _mm_packus_epi16(d, d))
}

/// One pixel of Average in 16-bit lanes: x + ((a + b) >> 1), in 8 bits.
///
/// # Safety
/// None is needed: SSE2 is part of x86-64.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn avg_step(a: __m128i, b: __m128i, x: __m128i) -> __m128i {
    _mm_add_epi8(x, _mm_srli_epi16(_mm_add_epi16(a, b), 1))
}

/// Paeth for pixels of BPP bytes from `start` up to `end`, one pixel a step
/// in 16-bit lanes. Reads and writes 8 bytes at a time (so up to 8 - BPP
/// bytes past `end`, never past `n`); stops where that no longer fits and
/// returns the index reached.
///
/// With b and c (the row above) known, the predictor is a simple function of
/// a, the pixel just decoded: with T = 3c - 2b and K = 3c - b,
///   a at or outside the interval between b and T  ->  a
///   otherwise b if a is on b's side of K / 2, else c.
/// So all that waits for a is three comparisons, one AND and two selections.
///
/// # Safety
/// `prev`, `raw` and `out` must be valid for `n` bytes, `start <= end <= n`,
/// both whole pixels, and with SSE41 the CPU must have SSE4.1. Every load and
/// store is 8 bytes at an index `i` with `i + 8 <= n`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[inline(always)]
unsafe fn paeth_part<const BPP: usize, const SSE41: bool>(
    prev: *const u8, raw: *const u8, out: *mut u8, n: usize, start: usize, end: usize,
) -> usize {
    let mut i = start;
    let (mut a, mut c) = if start == 0 {
        (zeros(), zeros())
    } else if start - BPP + 8 <= n {
        (lanes(out.add(start - BPP)), lanes(prev.add(start - BPP)))
    } else {
        return start;
    };
    while i < end && i + 8 <= n {
        let b = lanes(prev.add(i));
        let d = paeth_step::<SSE41>(a, b, c, lanes(raw.add(i)));
        store(out.add(i), d);
        c = b;
        a = d;
        i += BPP;
    }
    i
}

/// One pixel of Paeth in 16-bit lanes: x + predictor(a, b, c).
///
/// # Safety
/// With SSE41 the CPU must have SSE4.1 (nothing else: no memory is touched).
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn paeth_step<const SSE41: bool>(a: __m128i, b: __m128i, c: __m128i, x: __m128i) -> __m128i {
    let one = _mm_set1_epi16(1);
    let c3 = _mm_add_epi16(_mm_add_epi16(c, c), c);
    let k = _mm_sub_epi16(c3, b);
    let t = _mm_sub_epi16(k, b);
    let lo = _mm_min_epi16(b, t);
    let hi = _mm_max_epi16(b, t);
    let s = _mm_cmpgt_epi16(c, b); // b < c
    // b >= c: b when a >= ceil(K / 2), i.e. a > (K - 1) >> 1
    // b <  c: b when a <= floor(K / 2), i.e. not a > K >> 1
    let q = _mm_srai_epi16(_mm_sub_epi16(_mm_sub_epi16(k, one), s), 1);
    // bytes add within their lanes, so the high halves stay zero
    let xb = _mm_add_epi8(x, b);
    let xc = _mm_add_epi8(x, c);
    if SSE41 {
        let above = _mm_blendv_epi8(xb, xc, s); // for a > q
        let below = _mm_blendv_epi8(xc, xb, s);
        // from here on everything waits for a
        let xa = _mm_add_epi8(x, a);
        let inside = _mm_and_si128(_mm_cmpgt_epi16(a, lo), _mm_cmpgt_epi16(hi, a));
        let bc = _mm_blendv_epi8(below, above, _mm_cmpgt_epi16(a, q));
        _mm_blendv_epi8(xa, bc, inside)
    } else {
        let above = _mm_or_si128(_mm_and_si128(s, xc), _mm_andnot_si128(s, xb));
        let below = _mm_or_si128(_mm_and_si128(s, xb), _mm_andnot_si128(s, xc));
        let xa = _mm_add_epi8(x, a);
        let inside = _mm_and_si128(_mm_cmpgt_epi16(a, lo), _mm_cmpgt_epi16(hi, a));
        let m = _mm_cmpgt_epi16(a, q);
        let bc = _mm_or_si128(_mm_and_si128(m, above), _mm_andnot_si128(m, below));
        _mm_or_si128(_mm_and_si128(inside, bc), _mm_andnot_si128(inside, xa))
    }
}

/// How far the second row of a pair runs behind the first, in bytes (whole
/// pixels for every pixel size). Far enough that what it reads of the first
/// row has long left the processor's store queue.
#[cfg_attr(not(any(target_arch = "x86_64", target_arch = "aarch64")), allow(dead_code))]
const PAIR_LAG: usize = 96;

/// Two consecutive Paeth rows in one loop. A single row is held back by the
/// chain from each pixel to the next, with the processor mostly idle; a
/// second row a little behind the first fills the gaps. `prev` is the row
/// above the first; the row above the second is `out0`.
///
/// # Safety
/// The five rows must be valid for `n` bytes, `n >= PAIR_LAG + 16`, and the
/// CPU must have SSE4.1. `out1` may be `prev`: the second row runs PAIR_LAG
/// bytes behind the first, so it only overwrites what was read long before.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "sse4.1"))]
unsafe fn paeth_pair<const BPP: usize>(prev: *const u8, raw0: *const u8, out0: *mut u8, raw1: *const u8, out1: *mut u8, n: usize) -> (usize, usize) {
    let mut i = paeth_part::<BPP, true>(prev, raw0, out0, n, 0, PAIR_LAG);
    debug_assert!(i == PAIR_LAG);
    let mut j = 0;
    let (mut a0, mut c0) = (lanes(out0.add(i - BPP)), lanes(prev.add(i - BPP)));
    let (mut a1, mut c1) = (zeros(), zeros());
    while i + 8 <= n {
        let b0 = lanes(prev.add(i));
        let d0 = paeth_step::<true>(a0, b0, c0, lanes(raw0.add(i)));
        store(out0.add(i), d0);
        c0 = b0;
        a0 = d0;
        let b1 = lanes(out0.add(j));
        let d1 = paeth_step::<true>(a1, b1, c1, lanes(raw1.add(j)));
        store(out1.add(j), d1);
        c1 = b1;
        a1 = d1;
        i += BPP;
        j += BPP;
    }
    (i, j)
}

/// # Safety
/// As `paeth_part`; the CPU must have SSE4.1.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn paeth_best<const BPP: usize>(prev: *const u8, raw: *const u8, out: *mut u8, n: usize, start: usize, end: usize) -> usize {
    paeth_part::<BPP, true>(prev, raw, out, n, start, end)
}

/// # Safety
/// As `paeth_part`.
#[cfg(target_arch = "aarch64")]
unsafe fn paeth_best<const BPP: usize>(prev: *const u8, raw: *const u8, out: *mut u8, n: usize, start: usize, end: usize) -> usize {
    paeth_part::<BPP, true>(prev, raw, out, n, start, end)
}

/// # Safety
/// As `paeth_part`.
#[cfg(target_arch = "x86_64")]
unsafe fn paeth_sse2<const BPP: usize>(prev: *const u8, raw: *const u8, out: *mut u8, n: usize, start: usize, end: usize) -> usize {
    paeth_part::<BPP, false>(prev, raw, out, n, start, end)
}

/// Average, the same way: `x + ((a + b) >> 1)`.
///
/// # Safety
/// As `paeth_part`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[inline(always)]
unsafe fn avg_part<const BPP: usize>(prev: *const u8, raw: *const u8, out: *mut u8, n: usize, start: usize, end: usize) -> usize {
    let mut i = start;
    let mut a = if start == 0 {
        zeros()
    } else if start - BPP + 8 <= n {
        lanes(out.add(start - BPP))
    } else {
        return start;
    };
    while i < end && i + 8 <= n {
        let b = lanes(prev.add(i));
        let d = avg_step(a, b, lanes(raw.add(i)));
        store(out.add(i), d);
        a = d;
        i += BPP;
    }
    i
}

/// Average with the running pixel in ordinary registers, one byte each.
/// For 3 bytes a pixel that is quicker than the vector form on processors
/// whose vector operations take two cycles when chained (AMD Zen 5).
///
/// # Safety
/// `prev`, `raw` and `out` must be valid for `end` bytes, and `start` must be
/// a whole number of pixels. Nothing at or past `end` is touched.
#[inline(always)]
unsafe fn avg_scalar<const BPP: usize>(prev: *const u8, raw: *const u8, out: *mut u8, start: usize, end: usize) -> usize {
    let mut a = [0u8; BPP];
    if start >= BPP {
        for (k, v) in a.iter_mut().enumerate() {
            *v = *out.add(start - BPP + k);
        }
    }
    let mut i = start;
    while i + BPP <= end {
        for (k, v) in a.iter_mut().enumerate() {
            *v = (*raw.add(i + k)).wrapping_add(((*v as u16 + *prev.add(i + k) as u16) >> 1) as u8);
        }
        std::ptr::copy_nonoverlapping(a.as_ptr(), out.add(i), BPP);
        i += BPP;
    }
    i
}

/// Sub with the running sums kept in registers.
///
/// # Safety
/// As `avg_scalar` (there is no row above here).
#[inline(always)]
unsafe fn sub_part<const BPP: usize>(raw: *const u8, out: *mut u8, start: usize, end: usize) -> usize {
    let mut acc = [0u8; BPP];
    if start >= BPP {
        for (k, v) in acc.iter_mut().enumerate() {
            *v = *out.add(start - BPP + k);
        }
    }
    let mut i = start;
    while i + BPP <= end {
        for (k, v) in acc.iter_mut().enumerate() {
            *v = v.wrapping_add(*raw.add(i + k));
        }
        std::ptr::copy_nonoverlapping(acc.as_ptr(), out.add(i), BPP);
        i += BPP;
    }
    i
}

#[derive(Clone, Copy)]
pub struct Unfilter {
    /// (Or NEON.)
    sse41: bool,
}

/// The vector Average for pixels of `bpp` bytes; returns the index reached.
///
/// # Safety
/// As `Unfilter::row_part`.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[inline(always)]
unsafe fn avg_fast(bpp: usize, prev: *const u8, raw: *const u8, out: *mut u8, n: usize, start: usize, end: usize) -> usize {
    match bpp {
        1 => avg_part::<1>(prev, raw, out, n, start, end),
        2 => avg_part::<2>(prev, raw, out, n, start, end),
        3 => avg_scalar::<3>(prev, raw, out, start, end),
        4 => avg_part::<4>(prev, raw, out, n, start, end),
        6 => avg_part::<6>(prev, raw, out, n, start, end),
        8 => avg_part::<8>(prev, raw, out, n, start, end),
        _ => start,
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
unsafe fn avg_fast(bpp: usize, prev: *const u8, raw: *const u8, out: *mut u8, _n: usize, start: usize, end: usize) -> usize {
    match bpp {
        3 => avg_scalar::<3>(prev, raw, out, start, end),
        _ => start,
    }
}

/// The vector Paeth for pixels of `bpp` bytes; returns the index reached.
///
/// # Safety
/// As `Unfilter::row_part`; with `sse41` the CPU must have SSE4.1.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn paeth_fast(sse41: bool, bpp: usize, prev: *const u8, raw: *const u8, out: *mut u8, n: usize, start: usize, end: usize) -> usize {
    match (bpp, sse41) {
        (1, true) => paeth_best::<1>(prev, raw, out, n, start, end),
        (2, true) => paeth_best::<2>(prev, raw, out, n, start, end),
        (3, true) => paeth_best::<3>(prev, raw, out, n, start, end),
        (4, true) => paeth_best::<4>(prev, raw, out, n, start, end),
        (6, true) => paeth_best::<6>(prev, raw, out, n, start, end),
        (8, true) => paeth_best::<8>(prev, raw, out, n, start, end),
        #[cfg(target_arch = "x86_64")]
        (1, false) => paeth_sse2::<1>(prev, raw, out, n, start, end),
        #[cfg(target_arch = "x86_64")]
        (2, false) => paeth_sse2::<2>(prev, raw, out, n, start, end),
        #[cfg(target_arch = "x86_64")]
        (3, false) => paeth_sse2::<3>(prev, raw, out, n, start, end),
        #[cfg(target_arch = "x86_64")]
        (4, false) => paeth_sse2::<4>(prev, raw, out, n, start, end),
        #[cfg(target_arch = "x86_64")]
        (6, false) => paeth_sse2::<6>(prev, raw, out, n, start, end),
        #[cfg(target_arch = "x86_64")]
        (8, false) => paeth_sse2::<8>(prev, raw, out, n, start, end),
        _ => start,
    }
}

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
unsafe fn paeth_fast(_sse41: bool, _bpp: usize, _prev: *const u8, _raw: *const u8, _out: *mut u8, _n: usize, start: usize, _end: usize) -> usize {
    start
}

impl Unfilter {
    /// The routines for `level`, which must not be more than the CPU has
    /// (see cpu::level).
    pub fn new(level: Level) -> Unfilter {
        Unfilter { sse41: level >= Level::Sse41 || cfg!(target_arch = "aarch64") }
    }

    /// Undo filter `ft` for bytes `start..end` of a row of `n` bytes, the
    /// bytes before `start` being done already. `start` and `end` must be
    /// whole pixels. Returns false for an unknown filter type.
    ///
    /// # Safety
    /// `raw` and `out` must be valid for `n` bytes, and so must `prev` for
    /// the filter types that use it. Of the row above, bytes up to
    /// `min(end + READ_AHEAD, n)` are read; up to that many bytes of `out`
    /// are written (anything past `end` is scratch, to be written again).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn row_part(&self, ft: u8, bpp: usize, prev: *const u8, raw: *const u8, out: *mut u8, n: usize, start: usize, end: usize) -> bool {
        debug_assert!(start <= end && end <= n);
        match ft {
            0 => std::ptr::copy_nonoverlapping(raw.add(start), out.add(start), end - start),
            1 => {
                let at = match bpp {
                    1 => sub_part::<1>(raw, out, start, end),
                    2 => sub_part::<2>(raw, out, start, end),
                    3 => sub_part::<3>(raw, out, start, end),
                    4 => sub_part::<4>(raw, out, start, end),
                    6 => sub_part::<6>(raw, out, start, end),
                    8 => sub_part::<8>(raw, out, start, end),
                    _ => start,
                };
                for i in at..end {
                    *out.add(i) = (*raw.add(i)).wrapping_add(if i >= bpp { *out.add(i - bpp) } else { 0 });
                }
            }
            2 => {
                let len = end - start;
                let (o, r, p) = (
                    std::slice::from_raw_parts_mut(out.add(start), len),
                    std::slice::from_raw_parts(raw.add(start), len),
                    std::slice::from_raw_parts(prev.add(start), len),
                );
                for ((o, r), p) in o.iter_mut().zip(r).zip(p) {
                    *o = r.wrapping_add(*p);
                }
            }
            3 => {
                let at = avg_fast(bpp, prev, raw, out, n, start, end);
                for i in at..end {
                    let a = if i >= bpp { *out.add(i - bpp) } else { 0 };
                    *out.add(i) = (*raw.add(i)).wrapping_add(((a as u16 + *prev.add(i) as u16) >> 1) as u8);
                }
            }
            4 => {
                let at = paeth_fast(self.sse41, bpp, prev, raw, out, n, start, end);
                for i in at..end {
                    let (a, c) = if i >= bpp { (*out.add(i - bpp), *prev.add(i - bpp)) } else { (0, 0) };
                    *out.add(i) = (*raw.add(i)).wrapping_add(paeth(a, *prev.add(i), c));
                }
            }
            _ => return false,
        }
        true
    }

    /// Can `paeth_rows2` be used for rows of `n` bytes?
    #[inline]
    pub fn pairs(&self, bpp: usize, n: usize) -> bool {
        cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) && self.sse41 && matches!(bpp, 1 | 2 | 3 | 4 | 6 | 8) && n >= PAIR_LAG + 16
    }

    /// Undo the Paeth filter for two consecutive rows at once, which is
    /// nearly twice as fast as one after the other. Only when `pairs` says so.
    ///
    /// # Safety
    /// All five rows must be valid for `n` bytes. `out1` may be the same
    /// memory as `prev` (the row above the pair is overwritten only behind
    /// the point where it is still read); otherwise they must not overlap.
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn paeth_rows2(&self, bpp: usize, prev: *const u8, raw0: *const u8, out0: *mut u8, raw1: *const u8, out1: *mut u8, n: usize) {
        debug_assert!(self.pairs(bpp, n));
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let (i, j) = (0, 0);
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let (i, j) = match bpp {
            1 => paeth_pair::<1>(prev, raw0, out0, raw1, out1, n),
            2 => paeth_pair::<2>(prev, raw0, out0, raw1, out1, n),
            3 => paeth_pair::<3>(prev, raw0, out0, raw1, out1, n),
            4 => paeth_pair::<4>(prev, raw0, out0, raw1, out1, n),
            6 => paeth_pair::<6>(prev, raw0, out0, raw1, out1, n),
            _ => paeth_pair::<8>(prev, raw0, out0, raw1, out1, n),
        };
        // the first row's last few bytes, then the rest of the second
        self.row_part(4, bpp, prev, raw0, out0, n, i, n);
        self.row_part(4, bpp, out0, raw1, out1, n, j, n);
    }

    /// Undo filter `ft` for one whole row. `prev` is the row above (zeros for
    /// the first row). All three slices have the same length.
    #[inline]
    pub fn row(&self, ft: u8, bpp: usize, prev: &[u8], raw: &[u8], out: &mut [u8]) -> bool {
        let n = raw.len();
        assert!(prev.len() == n && out.len() == n);
        // SAFETY: three rows of `n` bytes, checked just above; `out` cannot
        // overlap the others (it is borrowed mutably); this object was made
        // for a level the CPU has.
        unsafe { self.row_part(ft, bpp, prev.as_ptr(), raw.as_ptr(), out.as_mut_ptr(), n, 0, n) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every (a, b, c) through the vector Paeth, both code paths.
    #[test]
    fn vector_paeth_is_paeth() {
        for u in crate::cpu::available().into_iter().filter(|l| *l <= Level::Sse41).map(Unfilter::new) {
            let mut prev = [0u8; 16];
            let mut raw = [0u8; 16];
            let mut out = [0u8; 16];
            for c in 0..=255u8 {
                for b in 0..=255u8 {
                    prev[1] = c;
                    prev[2] = b;
                    let p1 = |a0: u8| paeth(a0, c, 0);
                    for a in 0..=255u8 {
                        // out[0] = raw[0] (nothing to predict from); choose raw[1] so that out[1] = a
                        raw[0] = 7;
                        raw[1] = a.wrapping_sub(p1(7));
                        raw[2] = 100;
                        assert!(u.row(4, 1, &prev, &raw, &mut out));
                        assert_eq!(out[1], a);
                        assert_eq!(out[2], 100u8.wrapping_add(paeth(a, b, c)), "a {a} b {b} c {c}");
                    }
                }
            }
        }
    }

    /// Every filter, pixel size and code path against the definition, on
    /// rows of every length up to a few vectors, whole and in parts.
    #[test]
    fn rows_match_the_definition() {
        let mut seed = 0x2545f4914f6cdd1du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u8
        };
        for bpp in [1usize, 2, 3, 4, 6, 8] {
            for n in (0..70).chain([255, 256, 257, 1000]) {
                let n = n / bpp * bpp;
                let prev: Vec<u8> = (0..n).map(|_| rnd()).collect();
                // small steps as well as noise, so that ties in Paeth occur
                let raw: Vec<u8> = (0..n).map(|i| if i % 3 == 0 { rnd() % 3 } else { rnd() }).collect();
                for ft in 0..5u8 {
                    let mut want = vec![0u8; n];
                    for i in 0..n {
                        let a = if i >= bpp { want[i - bpp] } else { 0 };
                        let c = if i >= bpp { prev[i - bpp] } else { 0 };
                        let b = prev[i];
                        let p = match ft {
                            0 => 0,
                            1 => a,
                            2 => b,
                            3 => ((a as u16 + b as u16) >> 1) as u8,
                            _ => paeth(a, b, c),
                        };
                        want[i] = raw[i].wrapping_add(p);
                    }
                    for u in crate::cpu::available().into_iter().filter(|l| *l <= Level::Sse41).map(Unfilter::new) {
                        let mut got = vec![0xa5u8; n];
                        assert!(u.row(ft, bpp, &prev, &raw, &mut got));
                        assert_eq!(got, want, "filter {ft} bpp {bpp} n {n}");
                        for step in [bpp, 2 * bpp, 24, 48] {
                            let mut got = vec![0x5au8; n];
                            let mut s = 0;
                            while s < n {
                                let e = (s + step).min(n);
                                assert!(unsafe { u.row_part(ft, bpp, prev.as_ptr(), raw.as_ptr(), got.as_mut_ptr(), n, s, e) });
                                s = e;
                            }
                            assert_eq!(got, want, "filter {ft} bpp {bpp} n {n} in parts of {step}");
                        }
                    }
                }
            }
        }
        assert!(!Unfilter::new(Level::Sse2).row(5, 3, &[0; 3], &[0; 3], &mut [0; 3]));
    }

    #[test]
    fn pairs_match_single_rows() {
        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u8
        };
        let u = Unfilter::new(crate::cpu::detected());
        for bpp in [1usize, 2, 3, 4, 6, 8] {
            for n in (112..150).chain([200, 255, 256, 257, 1000, 4099]) {
                let n = n / bpp * bpp;
                if !u.pairs(bpp, n) {
                    continue;
                }
                let prev: Vec<u8> = (0..n).map(|_| rnd()).collect();
                let raw0: Vec<u8> = (0..n).map(|i| if i % 5 == 0 { rnd() % 3 } else { rnd() }).collect();
                let raw1: Vec<u8> = (0..n).map(|i| if i % 4 == 0 { rnd() % 2 } else { rnd() }).collect();
                let (mut w0, mut w1) = (vec![0u8; n], vec![0u8; n]);
                assert!(u.row(4, bpp, &prev, &raw0, &mut w0));
                assert!(u.row(4, bpp, &w0, &raw1, &mut w1));
                let (mut g0, mut g1) = (vec![1u8; n], vec![2u8; n]);
                unsafe { u.paeth_rows2(bpp, prev.as_ptr(), raw0.as_ptr(), g0.as_mut_ptr(), raw1.as_ptr(), g1.as_mut_ptr(), n) };
                assert_eq!((&g0, &g1), (&w0, &w1), "bpp {bpp} n {n}");
                // the second row written over the row above the pair
                let mut p = prev.clone();
                let mut g0 = vec![3u8; n];
                unsafe { u.paeth_rows2(bpp, p.as_ptr(), raw0.as_ptr(), g0.as_mut_ptr(), raw1.as_ptr(), p.as_mut_ptr(), n) };
                assert_eq!((&g0, &p), (&w0, &w1), "in place, bpp {bpp} n {n}");
            }
        }
    }
}
