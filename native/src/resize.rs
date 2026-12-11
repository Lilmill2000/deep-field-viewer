//! Lanczos resize of 8-bit RGB pixels that are already in memory, optionally
//! averaged in linear light.
//!
//! The convolution kernels are fast_image_resize's (AVX2 / SSE4.1 with a
//! plain fallback). The threading is ours: the output is cut into tiles and
//! each tile is resized by a task of the shared pool with a fractional crop
//! box, so a task's working set stays inside its CPU cache and no image-sized
//! temporary is ever allocated. The result is the same as one whole-image
//! call.

use std::marker::PhantomData;
use std::sync::OnceLock;

use fast_image_resize as fir;
use fir::pixels::{InnerPixel, U16x3, U8x3};
use fir::{FilterType, ImageView, ImageViewMut, ResizeAlg, ResizeOptions, Resizer};

use crate::cpu::{self, Level};
use crate::pool::{self, Hooks, Progress};
use crate::{check_image, guard, Fail, OK};
use std::ffi::c_void;
use std::sync::atomic::AtomicI32;

/// dfv_resize_rgb8 flag: average in linear light (sRGB transfer curve).
pub const FLAG_LINEAR: u32 = 1;

// ---------------------------------------------------------------------------
// A view of pixels reached through a pointer and a row stride.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Strided<P> {
    ptr: *mut u8,
    pub stride: isize,
    pub w: u32,
    pub h: u32,
    _p: PhantomData<P>,
}

// The exported functions' callers promise the memory stays valid and is not
// written by anyone else for the length of the call; tasks write disjoint
// parts of the output.
unsafe impl<P> Send for Strided<P> {}
unsafe impl<P> Sync for Strided<P> {}

impl<P: InnerPixel> Strided<P> {
    pub fn new(ptr: *mut u8, stride: isize, w: u32, h: u32) -> Self {
        Self { ptr, stride, w, h, _p: PhantomData }
    }

    /// The rectangle (x, y, w, h) of this view. The caller keeps it inside.
    fn sub(&self, x: u32, y: u32, w: u32, h: u32) -> Self {
        let ptr = unsafe { self.row_ptr(y).add(x as usize * std::mem::size_of::<P>()) };
        Self { ptr, stride: self.stride, w, h, _p: PhantomData }
    }

    #[inline(always)]
    pub fn row_ptr(&self, y: u32) -> *mut u8 {
        unsafe { self.ptr.offset(y as isize * self.stride) }
    }
}

unsafe impl<P: InnerPixel> ImageView for Strided<P> {
    type Pixel = P;

    fn width(&self) -> u32 {
        self.w
    }

    fn height(&self) -> u32 {
        self.h
    }

    fn iter_rows(&self, start_row: u32) -> impl Iterator<Item = &[P]> {
        let w = self.w as usize;
        (start_row..self.h).map(move |y| unsafe { std::slice::from_raw_parts(self.row_ptr(y) as *const P, w) })
    }
}

unsafe impl<P: InnerPixel> ImageViewMut for Strided<P> {
    fn iter_rows_mut(&mut self, start_row: u32) -> impl Iterator<Item = &mut [P]> {
        let w = self.w as usize;
        let me = *self;
        (start_row..self.h).map(move |y| unsafe { std::slice::from_raw_parts_mut(me.row_ptr(y) as *mut P, w) })
    }
}

// ---------------------------------------------------------------------------
// Kernels and look-up tables
// ---------------------------------------------------------------------------

// Lanczos3 from a table. The crate works its weights out again on every call
// (two sin() per weight), which is nothing for one whole-image call but was
// half the CPU time once the image is cut into tiles. Linear interpolation in
// 4096 steps a pixel is exact to 3e-8, far below the 16-bit weights' 1.5e-5.
const LZ_STEPS: f64 = 4096.0;

fn lanczos_table() -> &'static [f64] {
    static T: OnceLock<Vec<f64>> = OnceLock::new();
    T.get_or_init(|| {
        let n = (3.0 * LZ_STEPS) as usize;
        let mut t = Vec::with_capacity(n + 2);
        for i in 0..=n {
            let x = i as f64 / LZ_STEPS;
            let v = if i == 0 {
                1.0
            } else if i == n {
                0.0
            } else {
                let a = x * std::f64::consts::PI;
                let b = a / 3.0;
                (a.sin() / a) * (b.sin() / b)
            };
            t.push(v);
        }
        t.push(0.0);
        t
    })
}

fn lanczos3_fast(x: f64) -> f64 {
    let x = x.abs();
    // Also turns away NaN, which must not become a table index.
    if !(x < 3.0) {
        return 0.0;
    }
    let t = x * LZ_STEPS;
    let i = t as usize;
    let f = t - i as f64;
    let tab = lanczos_table();
    // i <= 3 * LZ_STEPS - 1 here, and the table has two more entries than that.
    tab[i] + (tab[i + 1] - tab[i]) * f
}

/// (algorithm, kernel support in source pixels at scale 1)
fn filter_of(code: i32) -> Option<(ResizeAlg, f64)> {
    Some(match code {
        0 => {
            let f = fir::Filter::new("Lanczos3 (table)", lanczos3_fast, 3.0).ok()?;
            (ResizeAlg::Convolution(FilterType::Custom(f)), 3.0)
        }
        1 => (ResizeAlg::Convolution(FilterType::CatmullRom), 2.0),
        2 => (ResizeAlg::Convolution(FilterType::Mitchell), 2.0),
        3 => (ResizeAlg::Convolution(FilterType::Bilinear), 1.0),
        4 => (ResizeAlg::Convolution(FilterType::Box), 0.5),
        5 => (ResizeAlg::Convolution(FilterType::Hamming), 1.0),
        6 => (ResizeAlg::Convolution(FilterType::Gaussian), 3.0),
        7 => (ResizeAlg::Nearest, 0.5),
        _ => return None,
    })
}

struct Luts {
    to_linear: [u16; 256],
    to_srgb: Vec<u8>, // 65536 entries
}

// Linear light is held in 16 bits with headroom on both sides: 0.0 sits at
// LIN_ZERO and 1.0 at LIN_ZERO + LIN_ONE. A Lanczos kernel undershoots black
// and overshoots white next to a bright star; without the headroom the first
// pass would clip that and the second pass could not cancel it (visible as
// errors of up to 10 levels in the dark pixels around stars).
const LIN_ZERO: f64 = 8192.0;
const LIN_ONE: f64 = 49152.0;

fn luts() -> &'static Luts {
    static L: OnceLock<Luts> = OnceLock::new();
    L.get_or_init(|| {
        let mut to_linear = [0u16; 256];
        for (i, v) in to_linear.iter_mut().enumerate() {
            let s = i as f64 / 255.0;
            let l = if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) };
            *v = (LIN_ZERO + l * LIN_ONE).round() as u16;
        }
        let mut to_srgb = vec![0u8; 65536];
        for (i, v) in to_srgb.iter_mut().enumerate() {
            let l = ((i as f64 - LIN_ZERO) / LIN_ONE).clamp(0.0, 1.0);
            let s = if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
            *v = (s * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        Luts { to_linear, to_srgb }
    })
}

/// A resizer held to `level` (which the CPU must support).
fn resizer(level: Level) -> Resizer {
    let mut rz = Resizer::new();
    #[cfg(target_arch = "x86_64")]
    {
        let want = match level {
            Level::Avx2 => fir::CpuExtensions::Avx2,
            Level::Sse41 => fir::CpuExtensions::Sse4_1,
            Level::Sse2 => fir::CpuExtensions::None,
        };
        if want.is_supported() {
            // SAFETY: only an extension the CPU reports is ever set.
            unsafe { rz.set_cpu_extensions(want) };
        }
    }
    let _ = level;
    rz
}

// ---------------------------------------------------------------------------
// Tiles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub(crate) struct Crop {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

struct Tile {
    x0: u32,
    x1: u32,
    y0: u32,
    y1: u32,
}

fn tiles(dst_w: u32, dst_h: u32, tile_w: u32, tile_h: u32) -> Vec<Tile> {
    let mut v = Vec::new();
    let mut y0 = 0;
    while y0 < dst_h {
        let y1 = y0.saturating_add(tile_h).min(dst_h);
        let mut x0 = 0;
        while x0 < dst_w {
            let x1 = x0.saturating_add(tile_w).min(dst_w);
            v.push(Tile { x0, x1, y0, y1 });
            x0 = x1;
        }
        y0 = y1;
    }
    v
}

/// The part of the crop box that one output tile is made from.
fn tile_crop(c: Crop, t: &Tile, dst_w: u32, dst_h: u32) -> Crop {
    let sx = c.w / dst_w as f64;
    let sy = c.h / dst_h as f64;
    let x0 = c.x + t.x0 as f64 * sx;
    let y0 = c.y + t.y0 as f64 * sy;
    let x1 = if t.x1 == dst_w { c.x + c.w } else { c.x + t.x1 as f64 * sx };
    let y1 = if t.y1 == dst_h { c.y + c.h } else { c.y + t.y1 as f64 * sy };
    Crop { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

/// Tiles are sized by the source pixels they read, so that a task's data
/// stays in its own cache whatever the scale: about 1024 x 256 source pixels
/// for the 8-bit path, 384 x 192 for linear light (whose 16-bit copy of those
/// pixels then fits a 1 MB L2). Measured on a 9950X3D: 3x faster than
/// 2048 x 64 output tiles for a 12x linear-light shrink.
fn default_tile(crop: Crop, dst_w: u32, dst_h: u32, linear: bool) -> (u32, u32) {
    let (sx, sy) = (crop.w / dst_w as f64, crop.h / dst_h as f64);
    let pick = |target: f64, scale: f64, lo: u32, hi: u32| ((target / scale).round() as u32).clamp(lo, hi);
    if linear {
        (pick(384.0, sx, 16, 1024), pick(192.0, sy, 8, 256))
    } else {
        (pick(1024.0, sx, 32, 2048), pick(256.0, sy, 16, 256))
    }
}

// ---------------------------------------------------------------------------
// Resize
// ---------------------------------------------------------------------------

pub(crate) struct Job {
    pub level: Level,
    pub filter: i32,
    pub linear: bool,
    pub threads: i32,
    /// Output tile size; 0 = pick.
    pub tile: (u32, u32),
}

struct Scratch {
    rz: Resizer,
    lin: Vec<u16>,
    out: Vec<u16>,
}

/// Resize the part of `src` inside `crop` to fill `dst`. The edge of `src`
/// is the edge of the picture: the kernels never read past it.
pub(crate) fn resize(src: Strided<U8x3>, crop: Crop, dst: Strided<U8x3>, job: &Job, hooks: &Hooks) -> Result<(), pool::Stop> {
    let (alg, support) = filter_of(job.filter).ok_or_else(|| pool::Stop::Failed("unknown resize filter".into()))?;
    let (dst_w, dst_h) = (dst.w, dst.h);
    let picked = default_tile(crop, dst_w, dst_h, job.linear);
    let tile_w = if job.tile.0 == 0 { picked.0 } else { job.tile.0 };
    let tile_h = if job.tile.1 == 0 { picked.1 } else { job.tile.1 };
    let tiles = tiles(dst_w, dst_h, tile_w, tile_h);
    let failed = |e: fir::ResizeError| format!("the resize failed: {e}");
    let init = || Scratch { rz: resizer(job.level), lin: Vec::new(), out: Vec::new() };

    if !job.linear {
        return pool::for_each(job.threads, tiles.len(), hooks, (0.0, 100.0), init, |sc, i| {
            let t = &tiles[i];
            let c = tile_crop(crop, t, dst_w, dst_h);
            let opt = ResizeOptions::new().resize_alg(alg).crop(c.x, c.y, c.w, c.h);
            let mut d = dst.sub(t.x0, t.y0, t.x1 - t.x0, t.y1 - t.y0);
            sc.rz.resize_typed(&src, &mut d, &opt).map_err(failed)
        });
    }

    let l = luts();
    let rx = support * (crop.w / dst_w as f64).max(1.0);
    let ry = support * (crop.h / dst_h as f64).max(1.0);
    pool::for_each(job.threads, tiles.len(), hooks, (0.0, 100.0), init, |sc, i| {
        let t = &tiles[i];
        let c = tile_crop(crop, t, dst_w, dst_h);
        // Source pixels this tile's kernels can reach, plus one for safety.
        let c0 = ((c.x - rx).floor() - 1.0).max(0.0) as u32;
        let r0 = ((c.y - ry).floor() - 1.0).max(0.0) as u32;
        let c1 = (((c.x + c.w + rx).ceil() + 1.0).min(src.w as f64)) as u32;
        let r1 = (((c.y + c.h + ry).ceil() + 1.0).min(src.h as f64)) as u32;
        let (w, h) = ((c1 - c0) as usize, (r1 - r0) as usize);
        let (tw, th) = ((t.x1 - t.x0) as usize, (t.y1 - t.y0) as usize);
        if sc.lin.len() < w * h * 3 {
            sc.lin.resize(w * h * 3, 0);
        }
        if sc.out.len() < tw * th * 3 {
            sc.out.resize(tw * th * 3, 0);
        }
        for y in 0..h {
            let s = unsafe { std::slice::from_raw_parts(src.row_ptr(r0 + y as u32).add(c0 as usize * 3), w * 3) };
            let row = &mut sc.lin[y * w * 3..(y + 1) * w * 3];
            for (o, i) in row.iter_mut().zip(s) {
                *o = l.to_linear[*i as usize];
            }
        }
        let sv = Strided::<U16x3>::new(sc.lin.as_mut_ptr() as *mut u8, (w * 6) as isize, w as u32, h as u32);
        let mut dv = Strided::<U16x3>::new(sc.out.as_mut_ptr() as *mut u8, (tw * 6) as isize, tw as u32, th as u32);
        let opt = ResizeOptions::new().resize_alg(alg).crop(
            c.x - c0 as f64,
            c.y - r0 as f64,
            c.w.min(w as f64 - (c.x - c0 as f64)),
            c.h.min(h as f64 - (c.y - r0 as f64)),
        );
        sc.rz.resize_typed(&sv, &mut dv, &opt).map_err(failed)?;
        for y in 0..th {
            let d = unsafe {
                std::slice::from_raw_parts_mut(dst.row_ptr(t.y0 + y as u32).add(t.x0 as usize * 3), tw * 3)
            };
            let row = &sc.out[y * tw * 3..(y + 1) * tw * 3];
            for (o, i) in d.iter_mut().zip(row) {
                *o = l.to_srgb[*i as usize];
            }
        }
        Ok(())
    })
}

/// Resize a crop of an 8-bit RGB image.
///
/// src, src_stride, src_w, src_h   the pixels the kernels may read (stride in
///                                 bytes between rows). The edge of this area
///                                 is treated as the edge of the picture.
/// crop_x, crop_y, crop_w, crop_h  the box inside it that becomes the output,
///                                 in source pixels (edges, so the whole image
///                                 is 0, 0, src_w, src_h; fractions allowed)
/// dst, dst_stride, dst_w, dst_h   where the result goes; must not overlap src
/// filter      0 Lanczos3, 1 Catmull-Rom, 2 Mitchell, 3 bilinear, 4 box,
///             5 Hamming, 6 Gaussian, 7 nearest
/// flags       1 = average in linear light
/// threads     most threads of the shared pool to use at once
/// tile_w/h    output tile size; 0 = pick
/// cancel      NULL, or an int the caller sets non-zero (from any thread) to stop
/// progress    NULL, or a callback run on the calling thread every 20 ms or
///             so with 0..100; non-zero from it also stops the work
/// Returns 0 done, 1 cancelled (the output is then unfinished), negative on
/// error (see dfv_last_error).
///
/// # Safety
/// The pointers must describe readable / writable memory of the stated size.
#[no_mangle]
pub unsafe extern "C" fn dfv_resize_rgb8(
    src: *const u8,
    src_stride: isize,
    src_w: i32,
    src_h: i32,
    crop_x: f64,
    crop_y: f64,
    crop_w: f64,
    crop_h: f64,
    dst: *mut u8,
    dst_stride: isize,
    dst_w: i32,
    dst_h: i32,
    filter: i32,
    flags: u32,
    threads: i32,
    tile_w: i32,
    tile_h: i32,
    cancel: *const i32,
    progress: Option<Progress>,
    user: *mut c_void,
) -> i32 {
    guard(|| {
        let (sw, sh) = check_image("resize: source", src, src_stride, src_w as i64, src_h as i64)?;
        let (dw, dh) = check_image("resize: output", dst, dst_stride, dst_w as i64, dst_h as i64)?;
        // Written so that a NaN anywhere fails the test.
        let inside = crop_w > 0.0
            && crop_h > 0.0
            && crop_x >= 0.0
            && crop_y >= 0.0
            && crop_x + crop_w <= sw as f64 + 1e-6
            && crop_y + crop_h <= sh as f64 + 1e-6;
        if !inside {
            return Err(Fail::args(format!(
                "resize: the box {crop_x}, {crop_y}, {crop_w} x {crop_h} is not inside the {sw} x {sh} source"
            )));
        }
        if filter_of(filter).is_none() || flags & !FLAG_LINEAR != 0 || tile_w < 0 || tile_h < 0 {
            return Err(Fail::args("resize: unknown filter or flag, or a negative tile size"));
        }
        let crop = Crop { x: crop_x, y: crop_y, w: crop_w.min(sw as f64 - crop_x), h: crop_h.min(sh as f64 - crop_y) };
        if !(crop.w > 0.0 && crop.h > 0.0) {
            return Err(Fail::args("resize: the box has no area inside the source"));
        }
        let job = Job {
            level: cpu::level(),
            filter,
            linear: flags & FLAG_LINEAR != 0,
            threads,
            tile: (tile_w as u32, tile_h as u32),
        };
        let s = Strided::<U8x3>::new(src as *mut u8, src_stride, sw as u32, sh as u32);
        let d = Strided::<U8x3>::new(dst, dst_stride, dw as u32, dh as u32);
        let hooks = Hooks { cancel: cancel as *const AtomicI32, progress, user };
        resize(s, crop, d, &job, &hooks)?;
        Ok(OK)
    })
}

#[cfg(test)]
mod tests;
