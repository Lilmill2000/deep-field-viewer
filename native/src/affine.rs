//! Affine resample with a bicubic (Catmull-Rom) kernel: the turn of a turned
//! crop, done after the area around the box has been resized to the output
//! scale. Edge pixels repeat outside the image.
//!
//! Positions are 32.32 fixed point and the kernel is tabulated at 1024
//! sub-pixel phases, so every output pixel costs a 4x4 block of source
//! pixels and no floating point. The SSE4.1 version and the plain one do
//! the same integer arithmetic in the same order and give the same bytes.

use std::ffi::c_void;
use std::sync::atomic::AtomicI32;
use std::sync::OnceLock;

use fast_image_resize::pixels::U8x3;

use crate::cpu::{self, Level};
use crate::pool::{self, Hooks, Progress};
use crate::resize::Strided;
use crate::{check_image, guard, Fail, OK};

/// dfv_affine_rgb8 flag: output pixels whose centre falls outside the source
/// are black (what libvips' affine does) instead of the edge colour.
pub const FLAG_BLACK_OUTSIDE: u32 = 2;

const PHASES: usize = 1024; // sub-pixel positions the weights are tabulated at
const WBITS: i32 = 14;

fn cubic_table() -> &'static [[i16; 4]] {
    static T: OnceLock<Vec<[i16; 4]>> = OnceLock::new();
    T.get_or_init(|| {
        let mut t = Vec::with_capacity(PHASES);
        for i in 0..PHASES {
            let x = i as f64 / PHASES as f64;
            // Catmull-Rom (a = -0.5), the same curve as libvips' "bicubic".
            let w = [
                ((-0.5 * x + 1.0) * x - 0.5) * x,
                (1.5 * x - 2.5) * x * x + 1.0,
                ((-1.5 * x + 2.0) * x + 0.5) * x,
                (0.5 * x - 0.5) * x * x,
            ];
            let one = (1 << WBITS) as f64;
            let mut q = [0i16; 4];
            let mut sum = 0i32;
            for k in 0..4 {
                q[k] = (w[k] * one).round() as i16;
                sum += q[k] as i32;
            }
            // Make the four add up to exactly one: flat areas stay flat.
            let big = if x < 0.5 { 1 } else { 2 };
            q[big] += ((1 << WBITS) - sum) as i16;
            t.push(q);
        }
        t
    })
}

/// One output pixel from four rows: down the rows first (weights `wy`), then
/// along (weights `wx`). `xs` are the byte offsets of the four pixels in each row.
#[inline(always)]
unsafe fn cubic_plain(rows: [*const u8; 4], xs: [usize; 4], wx: &[i16; 4], wy: &[i16; 4], out: *mut u8) {
    for c in 0..3 {
        let mut acc = 0i32;
        for k in 0..4 {
            let at = xs[k] + c;
            let down = wy[0] as i32 * *rows[0].add(at) as i32
                + wy[1] as i32 * *rows[1].add(at) as i32
                + wy[2] as i32 * *rows[2].add(at) as i32
                + wy[3] as i32 * *rows[3].add(at) as i32;
            acc += wx[k] as i32 * ((down + 128) >> 8);
        }
        *out.add(c) = ((acc + (1 << 19)) >> 20).clamp(0, 255) as u8;
    }
}

/// The same for four neighbouring pixels (byte offsets 0, 3, 6, 9). Loads 16
/// bytes of each row; the caller keeps that inside the image.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1,ssse3")]
#[inline]
unsafe fn cubic_sse41(rows: [*const u8; 4], wx: &[i16; 4], wy: &[i16; 4], out: *mut u8) {
    use std::arch::x86_64::*;
    let r0 = _mm_loadu_si128(rows[0] as *const __m128i);
    let r1 = _mm_loadu_si128(rows[1] as *const __m128i);
    let r2 = _mm_loadu_si128(rows[2] as *const __m128i);
    let r3 = _mm_loadu_si128(rows[3] as *const __m128i);
    let w01 = _mm_set1_epi32(((wy[1] as u16 as i32) << 16) | (wy[0] as u16 as i32));
    let w23 = _mm_set1_epi32(((wy[3] as u16 as i32) << 16) | (wy[2] as u16 as i32));
    let (l0, l1, l2, l3) = (_mm_cvtepu8_epi16(r0), _mm_cvtepu8_epi16(r1), _mm_cvtepu8_epi16(r2), _mm_cvtepu8_epi16(r3));
    let (h0, h1, h2, h3) = (
        _mm_cvtepu8_epi16(_mm_srli_si128::<8>(r0)),
        _mm_cvtepu8_epi16(_mm_srli_si128::<8>(r1)),
        _mm_cvtepu8_epi16(_mm_srli_si128::<8>(r2)),
        _mm_cvtepu8_epi16(_mm_srli_si128::<8>(r3)),
    );
    // Down the four rows, for bytes 0-3, 4-7, 8-11.
    let va = _mm_add_epi32(_mm_madd_epi16(_mm_unpacklo_epi16(l0, l1), w01), _mm_madd_epi16(_mm_unpacklo_epi16(l2, l3), w23));
    let vb = _mm_add_epi32(_mm_madd_epi16(_mm_unpackhi_epi16(l0, l1), w01), _mm_madd_epi16(_mm_unpackhi_epi16(l2, l3), w23));
    let vc = _mm_add_epi32(_mm_madd_epi16(_mm_unpacklo_epi16(h0, h1), w01), _mm_madd_epi16(_mm_unpacklo_epi16(h2, h3), w23));
    let half = _mm_set1_epi32(128);
    let va = _mm_srai_epi32::<8>(_mm_add_epi32(va, half));
    let vb = _mm_srai_epi32::<8>(_mm_add_epi32(vb, half));
    let vc = _mm_srai_epi32::<8>(_mm_add_epi32(vc, half));
    // 16-bit lanes (the values fit: at most 255 * 1.125 * 64).
    // a: p0r p0g p0b p1r p1g p1b p2r p2g ; c: p1g p1b p2r p2g p2b p3r p3g p3b
    let a = _mm_packs_epi32(va, vb);
    let c = _mm_packs_epi32(vb, vc);
    // e: p0r p1r p0g p1g p0b p1b - - ; f: p2r p3r p2g p3g p2b p3b - -
    let e = _mm_shuffle_epi8(a, _mm_setr_epi8(0, 1, 6, 7, 2, 3, 8, 9, 4, 5, 10, 11, -1, -1, -1, -1));
    let f = _mm_shuffle_epi8(c, _mm_setr_epi8(4, 5, 10, 11, 6, 7, 12, 13, 8, 9, 14, 15, -1, -1, -1, -1));
    let x01 = _mm_set1_epi32(((wx[1] as u16 as i32) << 16) | (wx[0] as u16 as i32));
    let x23 = _mm_set1_epi32(((wx[3] as u16 as i32) << 16) | (wx[2] as u16 as i32));
    let s = _mm_add_epi32(_mm_madd_epi16(e, x01), _mm_madd_epi16(f, x23));
    let s = _mm_srai_epi32::<20>(_mm_add_epi32(s, _mm_set1_epi32(1 << 19)));
    let s = _mm_packus_epi16(_mm_packs_epi32(s, s), s);
    let v = _mm_cvtsi128_si32(s) as u32;
    *out = v as u8;
    *out.add(1) = (v >> 8) as u8;
    *out.add(2) = (v >> 16) as u8;
}

#[derive(Clone, Copy)]
pub(crate) struct Job {
    pub src: Strided<U8x3>,
    pub dst: Strided<U8x3>,
    /// Output index -> source index: sx = m0*x + m1*y + m2, sy = m3*x + m4*y + m5.
    pub m: [f64; 6],
    pub black_outside: bool,
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1,ssse3")]
unsafe fn rows_sse41(job: &Job, y0: u32, y1: u32) {
    rows_impl(job, y0, y1, true)
}

/// Rows y0..y1 of the output with the code for `level`.
///
/// # Safety
/// The job's views must be valid, and the CPU must support `level`.
pub(crate) unsafe fn rows(level: Level, job: &Job, y0: u32, y1: u32) {
    #[cfg(target_arch = "x86_64")]
    if level >= Level::Sse41 {
        return rows_sse41(job, y0, y1);
    }
    let _ = level;
    rows_impl(job, y0, y1, false)
}

#[inline(always)]
unsafe fn rows_impl(job: &Job, y0: u32, y1: u32, simd: bool) {
    let tab = cubic_table();
    let (sw, sh) = (job.src.w as i64, job.src.h as i64);
    let m = &job.m;
    const F: f64 = 4294967296.0; // 2^32
    let dxx = (m[0] * F).round() as i64;
    let dyx = (m[3] * F).round() as i64;
    let half_phase = 1i64 << (32 - 10 - 1);
    const HALF: i64 = 1 << 31; // half a pixel
    for y in y0..y1 {
        let out = job.dst.row_ptr(y);
        let mut fx = ((m[1] * y as f64 + m[2]) * F).round() as i64 + half_phase;
        let mut fy = ((m[4] * y as f64 + m[5]) * F).round() as i64 + half_phase;
        for x in 0..job.dst.w as usize {
            let ix = fx >> 32;
            let iy = fy >> 32;
            let wx = &tab[((fx >> 22) & 1023) as usize];
            let wy = &tab[((fy >> 22) & 1023) as usize];
            let o = out.add(x * 3);
            // Inside: the 4x4 block, and the 16-byte loads, stay in the image.
            if ix >= 1 && iy >= 1 && ix + 5 < sw && iy + 2 < sh {
                let base = job.src.row_ptr((iy - 1) as u32).add((ix - 1) as usize * 3) as *const u8;
                let st = job.src.stride;
                let rows = [base, base.offset(st), base.offset(2 * st), base.offset(3 * st)];
                #[cfg(target_arch = "x86_64")]
                if simd {
                    cubic_sse41(rows, wx, wy, o);
                } else {
                    cubic_plain(rows, [0, 3, 6, 9], wx, wy, o);
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    let _ = simd;
                    cubic_plain(rows, [0, 3, 6, 9], wx, wy, o);
                }
            } else if job.black_outside && (fx < -HALF || fy < -HALF || fx >= (sw << 32) - HALF || fy >= (sh << 32) - HALF) {
                // The sample point is off the picture: black, as libvips' affine gives.
                *o = 0;
                *o.add(1) = 0;
                *o.add(2) = 0;
            } else {
                // Near or past an edge: repeat the edge pixels.
                let cx = |v: i64| (v.clamp(0, sw - 1) as usize) * 3;
                let cy = |v: i64| job.src.row_ptr(v.clamp(0, sh - 1) as u32) as *const u8;
                // Far outside, the fixed-point position has no meaning; clamp first.
                let ix = ix.clamp(-4, sw + 4);
                let iy = iy.clamp(-4, sh + 4);
                let rows = [cy(iy - 1), cy(iy), cy(iy + 1), cy(iy + 2)];
                cubic_plain(rows, [cx(ix - 1), cx(ix), cx(ix + 1), cx(ix + 2)], wx, wy, o);
            }
            fx += dxx;
            fy += dyx;
        }
    }
}

/// Rows of output a task takes at a time.
const BAND: u32 = 16;

pub(crate) fn affine(level: Level, job: &Job, threads: i32, hooks: &Hooks) -> Result<(), pool::Stop> {
    let bands = job.dst.h.div_ceil(BAND) as usize;
    pool::for_each(threads, bands, hooks, (0.0, 100.0), || (), |_, i| {
        let y0 = i as u32 * BAND;
        // SAFETY: the exported function checked the views, and `level` comes from cpu::level().
        unsafe { rows(level, job, y0, (y0 + BAND).min(job.dst.h)) };
        Ok(())
    })
}

/// Affine resample of an 8-bit RGB image with a bicubic (Catmull-Rom) kernel.
///
/// m[6] maps an output pixel index to a source pixel index (pixel k is
/// centred on k):  sx = m0*x + m1*y + m2 ;  sy = m3*x + m4*y + m5.
/// Outside the source, its edge pixels repeat. No prefiltering is done, so
/// the map should not shrink the picture (resize first, then turn).
/// flags: 2 = output pixels whose centre falls outside the source are black
/// (what libvips' affine does) instead of edge colour.
/// Other arguments and the return value as dfv_resize_rgb8.
///
/// # Safety
/// The pointers must describe readable / writable memory of the stated size; `m` six doubles.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_affine_rgb8(
    src: *const u8,
    src_stride: isize,
    src_w: i32,
    src_h: i32,
    dst: *mut u8,
    dst_stride: isize,
    dst_w: i32,
    dst_h: i32,
    m: *const f64,
    flags: u32,
    threads: i32,
    cancel: *const i32,
    progress: Option<Progress>,
    user: *mut c_void,
) -> i32 {
    guard(|| {
        let m = if m.is_null() { None } else { Some(&*(m as *const [f64; 6])) };
        let hooks = Hooks { cancel: cancel as *const AtomicI32, progress, user, told: None };
        checked((src, src_stride, src_w, src_h), (dst, dst_stride, dst_w, dst_h), m, flags, threads, &hooks)
    })
}

/// The resample that is asked for, once it is known to be one that can be done.
pub(crate) fn checked(
    (src, src_stride, src_w, src_h): (*const u8, isize, i32, i32),
    (dst, dst_stride, dst_w, dst_h): (*mut u8, isize, i32, i32),
    m: Option<&[f64; 6]>,
    flags: u32,
    threads: i32,
    hooks: &Hooks,
) -> Result<i32, Fail> {
    let (sw, sh) = check_image("affine: source", src, src_stride, src_w as i64, src_h as i64)?;
    let (dw, dh) = check_image("affine: output", dst, dst_stride, dst_w as i64, dst_h as i64)?;
    let Some(&m) = m.filter(|_| flags & !FLAG_BLACK_OUTSIDE == 0) else {
        return Err(Fail::args("affine: no matrix, or an unknown flag"));
    };
    // Fixed-point positions hold +-2^31 pixels; refuse maps that leave that
    // range (written so that a NaN or an infinity fails the test).
    let reach = |a: f64, b: f64, c: f64| a.abs() * dw as f64 + b.abs() * dh as f64 + c.abs();
    if !(reach(m[0], m[1], m[2]) <= 1.0e9 && reach(m[3], m[4], m[5]) <= 1.0e9) {
        return Err(Fail::args("affine: the matrix is not finite, or reaches too far"));
    }
    let job = Job {
        src: Strided::new(src as *mut u8, src_stride, sw as u32, sh as u32),
        dst: Strided::new(dst, dst_stride, dw as u32, dh as u32),
        m,
        black_outside: flags & FLAG_BLACK_OUTSIDE != 0,
    };
    affine(cpu::level(), &job, threads, hooks)?;
    Ok(OK)
}

#[cfg(test)]
mod tests;
