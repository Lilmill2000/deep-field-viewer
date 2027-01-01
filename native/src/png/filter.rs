//! PNG row filters for RGB and RGBA of 8 and 16 bits, written so that the
//! compiler vectorises them, plus the per-row choice by minimum sum of
//! absolute differences (the heuristic libpng uses).

use crate::cpu::Level;
use std::sync::atomic::{AtomicBool, Ordering};

pub const NONE: u8 = 0;
pub const SUB: u8 = 1;
pub const UP: u8 = 2;
pub const AVG: u8 = 3;
pub const PAETH: u8 = 4;
/// Pick per row by minimum sum of absolute differences.
pub const ADAPTIVE: u8 = 5;
/// Like ADAPTIVE, but judged on a quarter of each row (faster, almost the same choice).
pub const ADAPTIVE_FAST: u8 = 6;

/// What a row is made of. The filters see bytes only: how many a pixel has,
/// and those of a 16-bit sample in PNG's order, the high one first.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Pixels {
    Rgb8,
    Rgba8,
    /// Samples of 16 bits, as this computer holds them.
    Rgb16,
    Rgba16,
}

impl Pixels {
    /// Bytes per pixel.
    pub const fn size(self) -> usize {
        match self {
            Pixels::Rgb8 => 3,
            Pixels::Rgba8 => 4,
            Pixels::Rgb16 => 6,
            Pixels::Rgba16 => 8,
        }
    }

    /// Bits per sample and colour type, as IHDR has them.
    pub const fn header(self) -> [u8; 2] {
        match self {
            Pixels::Rgb8 => [8, 2],
            Pixels::Rgba8 => [8, 6],
            Pixels::Rgb16 => [16, 2],
            Pixels::Rgba16 => [16, 6],
        }
    }

    fn wide(self) -> bool {
        matches!(self, Pixels::Rgb16 | Pixels::Rgba16)
    }
}

// In all of these BPP is the bytes per pixel, fixed when the loop is built.

#[inline(always)]
fn sub<const BPP: usize>(cur: &[u8], out: &mut [u8]) {
    let n = cur.len();
    out[..BPP].copy_from_slice(&cur[..BPP]);
    for ((o, &c), &a) in out[BPP..].iter_mut().zip(&cur[BPP..]).zip(&cur[..n - BPP]) {
        *o = c.wrapping_sub(a);
    }
}

#[inline(always)]
fn up(cur: &[u8], prev: &[u8], out: &mut [u8]) {
    for ((o, &c), &b) in out.iter_mut().zip(cur).zip(prev) {
        *o = c.wrapping_sub(b);
    }
}

#[inline(always)]
fn avg<const BPP: usize>(cur: &[u8], prev: &[u8], out: &mut [u8]) {
    let n = cur.len();
    for i in 0..BPP {
        out[i] = cur[i].wrapping_sub(prev[i] >> 1);
    }
    for (((o, &c), &a), &b) in out[BPP..].iter_mut().zip(&cur[BPP..]).zip(&cur[..n - BPP]).zip(&prev[BPP..]) {
        // floor((a + b) / 2) without leaving 8 bits
        *o = c.wrapping_sub((a & b).wrapping_add((a ^ b) >> 1));
    }
}

#[inline(always)]
fn paeth<const BPP: usize>(cur: &[u8], prev: &[u8], out: &mut [u8]) {
    let n = cur.len();
    for i in 0..BPP {
        out[i] = cur[i].wrapping_sub(prev[i]);
    }
    for ((((o, &x), &a), &b), &c) in out[BPP..]
        .iter_mut()
        .zip(&cur[BPP..])
        .zip(&cur[..n - BPP])
        .zip(&prev[BPP..])
        .zip(&prev[..n - BPP])
    {
        let (ia, ib, ic) = (a as i16, b as i16, c as i16);
        let pa = (ib - ic).abs();
        let pb = (ia - ic).abs();
        let pc = (ia + ib - 2 * ic).abs();
        let pred = if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c };
        *o = x.wrapping_sub(pred);
    }
}

/// Sum of |v| with each byte read as signed.
#[inline(always)]
fn sad(buf: &[u8]) -> u64 {
    let mut total = 0u64;
    for chunk in buf.chunks(128) {
        let mut s = 0u16;
        for &v in chunk {
            s += v.min(v.wrapping_neg()) as u16;
        }
        total += s as u64;
    }
    total
}

/// Reusable row buffers.
pub struct Scratch {
    /// For the adaptive choice.
    rows: [Vec<u8>; 4],
    /// This row and the one above it in PNG's byte order (16-bit samples only).
    turned: [Vec<u8>; 2],
}

impl Scratch {
    /// For the tests: as try_new, sure of the memory.
    #[cfg(test)]
    pub fn new(px: Pixels, stride: usize) -> Scratch {
        Scratch::try_new(px, stride).expect("no memory")
    }

    /// Four rows of `stride` bytes (six for 16-bit samples), or NoMemory (a
    /// row of a very wide picture is not small).
    pub fn try_new(px: Pixels, stride: usize) -> Result<Scratch, crate::NoMemory> {
        let row = || crate::zeroed(stride);
        let turned = || crate::zeroed(if px.wide() { stride } else { 0 });
        Ok(Scratch { rows: [row()?, row()?, row()?, row()?], turned: [turned()?, turned()?] })
    }
}

/// Filter one row into `out` (1 + stride bytes: the filter type, then the data).
/// `prev` is None for a row that must not depend on the row above (the first
/// row of a slab): only None and Sub are considered there.
#[inline(always)]
fn filter_row<const BPP: usize>(mode: u8, cur: &[u8], prev: Option<&[u8]>, out: &mut [u8], rows: &mut [Vec<u8>; 4]) {
    let (kind, data) = out.split_first_mut().unwrap();
    let fixed = |f: u8, data: &mut [u8]| match (f, prev) {
        (NONE, _) => data.copy_from_slice(cur),
        (SUB, _) | (_, None) => sub::<BPP>(cur, data),
        (UP, Some(p)) => up(cur, p, data),
        (AVG, Some(p)) => avg::<BPP>(cur, p, data),
        (_, Some(p)) => paeth::<BPP>(cur, p, data),
    };
    if mode < ADAPTIVE {
        *kind = if prev.is_none() && mode != NONE { SUB } else { mode };
        fixed(*kind, data);
        return;
    }
    let n = cur.len();
    // The fast variant judges every filter on 4 short windows spread over the row.
    let (win, step) = if mode == ADAPTIVE_FAST && n >= 4096 { ((n / 16) & !63, n / 4) } else { (n, n) };
    let mut best = NONE;
    let mut best_cost = u64::MAX;
    let mut consider = |f: u8, cost: u64| {
        if cost < best_cost {
            best_cost = cost;
            best = f;
        }
    };
    if win == n {
        let [r_sub, r_up, r_avg, r_paeth] = rows;
        consider(NONE, sad(cur));
        sub::<BPP>(cur, r_sub);
        consider(SUB, sad(r_sub));
        if let Some(p) = prev {
            up(cur, p, r_up);
            consider(UP, sad(r_up));
            avg::<BPP>(cur, p, r_avg);
            consider(AVG, sad(r_avg));
            paeth::<BPP>(cur, p, r_paeth);
            consider(PAETH, sad(r_paeth));
        }
        *kind = best;
        match best {
            NONE => data.copy_from_slice(cur),
            SUB => data.copy_from_slice(r_sub),
            UP => data.copy_from_slice(r_up),
            AVG => data.copy_from_slice(r_avg),
            _ => data.copy_from_slice(r_paeth),
        }
    } else {
        let mut cost = [0u64; 5];
        let tmp = &mut rows[0][..win];
        let mut at = 0;
        while at + win <= n {
            let c = &cur[at..at + win];
            cost[0] += sad(c);
            sub::<BPP>(c, tmp);
            cost[1] += sad(&tmp[BPP..]);
            if let Some(p) = prev {
                let p = &p[at..at + win];
                up(c, p, tmp);
                cost[2] += sad(tmp);
                avg::<BPP>(c, p, tmp);
                cost[3] += sad(&tmp[BPP..]);
                paeth::<BPP>(c, p, tmp);
                cost[4] += sad(&tmp[BPP..]);
            }
            at += step;
        }
        let last = if prev.is_some() { 5 } else { 2 };
        for f in 0..last {
            consider(f as u8, cost[f]);
        }
        *kind = best;
        fixed(best, data);
    }
}

/// 16-bit samples as this computer holds them to PNG's order, the high byte first.
#[inline(always)]
fn high_byte_first(from: &[u8], to: &mut [u8]) {
    for (o, s) in to.chunks_exact_mut(2).zip(from.chunks_exact(2)) {
        o.copy_from_slice(&u16::from_ne_bytes([s[0], s[1]]).to_be_bytes());
    }
}

/// Source rows: `rows` rows of `stride` bytes, `pitch` bytes apart, starting
/// at `ptr`. `WIDE`: they are samples of 16 bits.
#[inline(always)]
unsafe fn filter_slab_impl<const BPP: usize, const WIDE: bool>(
    mode: u8, ptr: *const u8, pitch: isize, stride: usize, rows: usize, out: &mut [u8], sc: &mut Scratch, stop: &AtomicBool,
) {
    let line = stride + 1;
    debug_assert!(out.len() == rows * line);
    if WIDE {
        let [above, this] = &mut sc.turned;
        let (mut above, mut this) = (&mut above[..stride], &mut this[..stride]);
        for (y, dst) in out.chunks_exact_mut(line).enumerate().take_while(|_| !stop.load(Ordering::Relaxed)) {
            std::mem::swap(&mut above, &mut this);
            high_byte_first(std::slice::from_raw_parts(ptr.offset(y as isize * pitch), stride), this);
            filter_row::<BPP>(mode, this, if y == 0 { None } else { Some(&*above) }, dst, &mut sc.rows);
        }
        return;
    }
    let mut prev: Option<&[u8]> = None;
    for (y, dst) in out.chunks_exact_mut(line).enumerate().take_while(|_| !stop.load(Ordering::Relaxed)) {
        let cur = std::slice::from_raw_parts(ptr.offset(y as isize * pitch), stride);
        filter_row::<BPP>(mode, cur, prev, dst, &mut sc.rows);
        prev = Some(cur);
    }
}

// The same loops built three times: for plain x86-64 (SSE2), SSE4.1 and
// AVX2. The compiler vectorises each to the width it is allowed; the bytes
// that come out are the same.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn filter_slab_avx2<const BPP: usize, const WIDE: bool>(
    mode: u8, ptr: *const u8, pitch: isize, stride: usize, rows: usize, out: &mut [u8], sc: &mut Scratch, stop: &AtomicBool,
) {
    filter_slab_impl::<BPP, WIDE>(mode, ptr, pitch, stride, rows, out, sc, stop)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1,ssse3")]
unsafe fn filter_slab_sse41<const BPP: usize, const WIDE: bool>(
    mode: u8, ptr: *const u8, pitch: isize, stride: usize, rows: usize, out: &mut [u8], sc: &mut Scratch, stop: &AtomicBool,
) {
    filter_slab_impl::<BPP, WIDE>(mode, ptr, pitch, stride, rows, out, sc, stop)
}

#[allow(clippy::too_many_arguments)]
unsafe fn filter_slab_at<const BPP: usize, const WIDE: bool>(
    level: Level, mode: u8, ptr: *const u8, pitch: isize, stride: usize, rows: usize, out: &mut [u8], sc: &mut Scratch, stop: &AtomicBool,
) {
    #[cfg(target_arch = "x86_64")]
    match level {
        Level::Avx2 => return filter_slab_avx2::<BPP, WIDE>(mode, ptr, pitch, stride, rows, out, sc, stop),
        Level::Sse41 => return filter_slab_sse41::<BPP, WIDE>(mode, ptr, pitch, stride, rows, out, sc, stop),
        Level::Sse2 => {}
    }
    let _ = level;
    filter_slab_impl::<BPP, WIDE>(mode, ptr, pitch, stride, rows, out, sc, stop)
}

/// Filter a slab whose first row does not depend on the row above it, with
/// the code built for `level`. `sc` was made for the same `px` and `stride`.
/// Once `stop` is set it ends at the next row: the slab is to be thrown away.
///
/// # Safety
/// `ptr` must point at `rows` readable rows of `stride` bytes, `pitch` bytes
/// apart, and the CPU must support `level`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn filter_slab(
    level: Level, px: Pixels, mode: u8, ptr: *const u8, pitch: isize, stride: usize, rows: usize, out: &mut [u8], sc: &mut Scratch, stop: &AtomicBool,
) {
    assert!(stride >= px.size() && stride % px.size() == 0 && out.len() == rows * (stride + 1));
    match px {
        Pixels::Rgb8 => filter_slab_at::<3, false>(level, mode, ptr, pitch, stride, rows, out, sc, stop),
        Pixels::Rgba8 => filter_slab_at::<4, false>(level, mode, ptr, pitch, stride, rows, out, sc, stop),
        Pixels::Rgb16 => filter_slab_at::<6, true>(level, mode, ptr, pitch, stride, rows, out, sc, stop),
        Pixels::Rgba16 => filter_slab_at::<8, true>(level, mode, ptr, pitch, stride, rows, out, sc, stop),
    }
}
