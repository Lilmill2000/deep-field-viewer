//! Where a crop comes from, and the calls dfv_core is given to resample and
//! turn it (PHASE2_DESIGN §4.8): ports of `imaging.is_level`, `box_extent`,
//! `axis_crop_pixels` (2032-2063), `_turn_area`, `_turn_shrink`,
//! `_turn_shrinks`, `_turn_copy_bytes` (2770-2825), and the arithmetic of
//! `_native_resized` (2749-2767) and `_native_turned` (2828-2859).
//!
//! Python's `round` is `round_half_even`, `math.floor`/`ceil` are
//! `f64::floor`/`ceil`, `math.nextafter(x, 0.0)` is `toward_zero`, and
//! every expression keeps Python's order of operations, so the numbers are
//! the same to the last bit. `math.cos` and `math.sin` are the UCRT's
//! (ucrtbase.dll), which CPython calls: the GNU toolchain's own (mingw-w64,
//! x87 `fcos`) were off by 3e-5 of the value at 90 degrees.

use std::sync::atomic::AtomicI32;

use dfv_core::api::{self, CoreError};

use super::progress::Told;
use crate::error::Error;
use crate::text::round_half_even;

/// A crop box: (centre x, centre y, width, height) in source pixels.
pub type CropBox = [f64; 4];

/// The refusal of `_turn_area` (imaging.py:2780-2782).
pub const OUTSIDE: &str =
    "The crop box lies outside the picture, so there is nothing to save. Move it back onto the picture.";

/// `imaging.is_level`.
pub fn is_level(angle: f64) -> bool {
    angle.abs() < 1e-6
}

/// Python's `math.radians`: `x * (pi / 180)`.
pub(super) fn radians(angle: f64) -> f64 {
    angle * (std::f64::consts::PI / 180.0)
}

/// The C runtime's `cos` and `sin`, as Python's `math` module calls them.
mod crt {
    use std::sync::OnceLock;

    type Fn1 = unsafe extern "C" fn(f64) -> f64;

    fn load() -> Option<(Fn1, Fn1)> {
        #[cfg(windows)]
        {
            use windows::core::{PCSTR, PCWSTR};
            use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
            let name: Vec<u16> = "ucrtbase.dll".encode_utf16().chain(Some(0)).collect();
            // SAFETY: a NUL-terminated name; the module stays loaded for the
            // life of the process (it is never freed), and `cos` and `sin`
            // have the C signature double(double).
            unsafe {
                let lib = LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
                let cos = GetProcAddress(lib, PCSTR(b"cos\0".as_ptr()))?;
                let sin = GetProcAddress(lib, PCSTR(b"sin\0".as_ptr()))?;
                Some((
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, Fn1>(cos),
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, Fn1>(sin),
                ))
            }
        }
        #[cfg(not(windows))]
        None
    }

    fn fns() -> Option<(Fn1, Fn1)> {
        static FNS: OnceLock<Option<(Fn1, Fn1)>> = OnceLock::new();
        *FNS.get_or_init(load)
    }

    pub fn cos(x: f64) -> f64 {
        match fns() {
            // SAFETY: the UCRT's cos, a pure function of one double.
            Some((cos, _)) => unsafe { cos(x) },
            None => x.cos(),
        }
    }

    pub fn sin(x: f64) -> f64 {
        match fns() {
            // SAFETY: the UCRT's sin, a pure function of one double.
            Some((_, sin)) => unsafe { sin(x) },
            None => x.sin(),
        }
    }
}

/// Python's `round(x)` of a float, as an int.
fn round_int(x: f64) -> i64 {
    round_half_even(x) as i64
}

/// The cosine and sine of an angle in degrees, as Python has them.
pub fn cos_sin(angle: f64) -> (f64, f64) {
    let t = radians(angle);
    (crt::cos(t), crt::sin(t))
}

/// `imaging.box_extent`: half width and half height of the upright
/// rectangle around a turned box.
pub fn box_extent(w: f64, h: f64, angle: f64) -> (f64, f64) {
    let (c, s) = cos_sin(angle);
    let (c, s) = (c.abs(), s.abs());
    ((w * c + h * s) / 2.0, (w * s + h * c) / 2.0)
}

/// `imaging.axis_crop_pixels`: a level box as whole source pixels
/// (x, y, w, h).
pub fn axis_crop_pixels(b: CropBox, sw: u32, sh: u32) -> (u32, u32, u32, u32) {
    let [cx, cy, w, h] = b;
    let (sw, sh) = (sw as i64, sh as i64);
    let wi = round_int(w).max(1).min(sw);
    let hi = round_int(h).max(1).min(sh);
    let xi = round_int(cx - w / 2.0).max(0).min(sw - wi);
    let yi = round_int(cy - h / 2.0).max(0).min(sh - hi);
    (xi as u32, yi as u32, wi as u32, hi as u32)
}

/// `imaging._turn_area`: the upright area (x0, y0, x1, y1) of an sw x sh
/// picture that a turned box is resampled from, or the refusal when the box
/// lies outside the picture.
pub fn turn_area(sw: u32, sh: u32, b: CropBox, angle: f64, scale: f64) -> Result<(i64, i64, i64, i64), Error> {
    let [cx, cy, w, h] = b;
    let (ex, ey) = box_extent(w, h, angle);
    let margin = 8f64.max((4.0 / scale).ceil());
    let x0 = (cx - ex - margin).floor().max(0.0) as i64;
    let y0 = (cy - ey - margin).floor().max(0.0) as i64;
    let x1 = (cx + ex + margin).ceil().min(sw as f64) as i64;
    let y1 = (cy + ey + margin).ceil().min(sh as f64) as i64;
    if x1 <= x0 || y1 <= y0 {
        return Err(Error::value(OUTSIDE));
    }
    Ok((x0, y0, x1, y1))
}

/// `math.nextafter(x, 0.0)`: one step toward zero (zero stays zero).
pub fn toward_zero(x: f64) -> f64 {
    if x == 0.0 || x.is_nan() {
        return 0.0f64.copysign(x);
    }
    f64::from_bits(x.to_bits() - 1)
}

/// What `_turn_shrink` says: the part (bx, by, bw, bh) of the area x0..x1,
/// y0..y1 is resized to mw x mh pixels, at exactly the scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TurnShrink {
    pub x0: i64,
    pub y0: i64,
    pub x1: i64,
    pub y1: i64,
    pub bx: f64,
    pub by: f64,
    pub bw: f64,
    pub bh: f64,
    pub mw: i64,
    pub mh: i64,
}

/// `_turn_shrink`'s `side`: (start, width, n) along one axis.
fn side(lo: i64, hi: i64, size: i64, scale: f64) -> (f64, f64, i64) {
    let span = (hi - lo) as f64;
    let n = ((span * scale + 1e-9).floor() as i64).max(1);
    let n_scaled = n as f64 / scale;
    let spare = 0.0f64.max(span - n_scaled);
    let start = if hi < size {
        0.0
    } else if lo > 0 {
        spare
    } else {
        spare / 2.0
    };
    let mut width = n_scaled.min(span - start);
    while start + width > span {
        width = toward_zero(width);
    }
    (start, width, n)
}

/// `imaging._turn_shrink`: how `native_turned` makes its working copy of a
/// box that is to be made smaller.
pub fn turn_shrink(sw: u32, sh: u32, b: CropBox, angle: f64, scale: f64) -> Result<TurnShrink, Error> {
    let (x0, y0, x1, y1) = turn_area(sw, sh, b, angle, scale)?;
    let (bx, bw, mw) = side(x0, x1, sw as i64, scale);
    let (by, bh, mh) = side(y0, y1, sh as i64, scale);
    Ok(TurnShrink { x0, y0, x1, y1, bx, by, bw, bh, mw, mh })
}

/// `imaging._turn_shrinks`: whether a turned box is made smaller in a step
/// of its own before it is turned.
pub fn turn_shrinks(box_w: f64, out_w: u32) -> bool {
    out_w as f64 <= box_w - 1.0
}

/// `imaging._turn_copy_bytes`: memory `native_turned` takes for its working
/// copy (none unless the box is made smaller).
pub fn turn_copy_bytes(sw: u32, sh: u32, b: CropBox, angle: f64, out_w: u32) -> Result<u64, Error> {
    if !turn_shrinks(b[2], out_w) {
        return Ok(0);
    }
    let t = turn_shrink(sw, sh, b, angle, out_w as f64 / b[2])?;
    Ok(t.mw as u64 * t.mh as u64 * 3)
}

/// A `dfv_resize_rgb8` call: the part `region` (x, y, w, h) of the picture
/// handed in, resized to `w` x `h` (Lanczos3), in linear light if `linear`,
/// from the box `crop` (bx, by, bw, bh) of that part when given.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResizeCall {
    pub region: [u32; 4],
    pub w: u32,
    pub h: u32,
    pub linear: bool,
    pub crop: Option<[f64; 4]>,
}

/// A `dfv_affine_rgb8` call: output pixel index -> pixel index in a source
/// of `src` (w, h) pixels (the resize's output when there is one, else the
/// picture handed in), bicubic, the edge's colour outside
/// (`black_outside=False`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AffineCall {
    pub src: (u32, u32),
    pub w: u32,
    pub h: u32,
    pub matrix: [f64; 6],
}

/// The calls `_native_resized` makes for a level crop of `w` x `h` made
/// `out_w` x `out_h`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResizedPlan {
    pub resize: Option<ResizeCall>,
    pub affine: Option<AffineCall>,
}

/// `imaging._native_resized`'s steps: the view (the crop, `w` x `h`) is
/// made smaller to `(min(out_w, w), min(out_h, h))` with Lanczos3 (linear
/// light when asked and `out_w < w`), then any side that grows is made
/// bigger by an affine step, pixel centres on pixel centres.
pub fn resized_plan(w: u32, h: u32, out_w: u32, out_h: u32, linear: bool) -> ResizedPlan {
    let (small_w, small_h) = (out_w.min(w), out_h.min(h));
    let grows = (small_w, small_h) != (out_w, out_h);
    let resize = ((small_w, small_h) != (w, h)).then_some(ResizeCall {
        region: [0, 0, w, h],
        w: small_w,
        h: small_h,
        linear: linear && out_w < w,
        crop: None,
    });
    let affine = grows.then(|| {
        let sx = small_w as f64 / out_w as f64;
        let sy = small_h as f64 / out_h as f64;
        AffineCall {
            src: (small_w, small_h),
            w: out_w,
            h: out_h,
            matrix: [sx, 0.0, (sx - 1.0) / 2.0, 0.0, sy, (sy - 1.0) / 2.0],
        }
    });
    ResizedPlan { resize, affine }
}

/// `resized_plan` for the level box `b` of a picture held smaller than it is
/// (`Header::full`), and the part of the frame it looks at. What is half a pixel there is
/// several of the picture, so the box isn't brought to whole ones as `axis_crop_pixels` does.
/// (The result is smaller than the box: `jpeg::scaled::SPARE`.)
pub fn smaller_plan([cx, cy, w, h]: CropBox, (sw, sh): (u32, u32), (out_w, out_h): (u32, u32), linear: bool) -> ((u32, u32, u32, u32), ResizedPlan) {
    // (Where it starts, and the whole pixels it lies in.)
    let side = |from: f64, to: f64, all: u32| {
        let (from, to) = (from.clamp(0.0, all as f64 - 1.0), to.min(all as f64));
        let first = from.floor();
        (first as u32, (to.ceil() - first) as u32, from - first, to - from)
    };
    let (x, rw, left, w) = side(cx - w / 2.0, cx + w / 2.0, sw);
    let (y, rh, top, h) = side(cy - h / 2.0, cy + h / 2.0, sh);
    let mut plan = resized_plan(rw, rh, out_w, out_h, linear);
    if let Some(call) = &mut plan.resize {
        call.crop = Some([left, top, w, h]);
    }
    ((x, y, rw, rh), plan)
}

/// The calls `_native_turned` makes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TurnedPlan {
    pub resize: Option<ResizeCall>,
    pub affine: AffineCall,
}

/// `imaging._native_turned`'s steps for a turned box of an sw x sh picture
/// made `out_w` x `out_h`. Made smaller: the upright area around the box is
/// resized to the output scale first. Then one affine step turns it about
/// the box centre, which lands mid-output.
pub fn turned_plan(
    sw: u32,
    sh: u32,
    b: CropBox,
    angle: f64,
    out_w: u32,
    out_h: u32,
    linear: bool,
) -> Result<TurnedPlan, Error> {
    let [cx, cy, w, _] = b;
    let scale = out_w as f64 / w;
    let (resize, src, mx, my, grow);
    if turn_shrinks(w, out_w) {
        let t = turn_shrink(sw, sh, b, angle, scale)?;
        resize = Some(ResizeCall {
            region: [t.x0 as u32, t.y0 as u32, (t.x1 - t.x0) as u32, (t.y1 - t.y0) as u32],
            w: t.mw as u32,
            h: t.mh as u32,
            linear,
            crop: Some([t.bx, t.by, t.bw, t.bh]),
        });
        src = (t.mw as u32, t.mh as u32);
        // The box centre in the copy just made, as a pixel index.
        mx = (cx - t.x0 as f64 - t.bx) * t.mw as f64 / t.bw - 0.5;
        my = (cy - t.y0 as f64 - t.by) * t.mh as f64 / t.bh - 0.5;
        grow = 1.0;
    } else {
        resize = None;
        src = (sw, sh);
        mx = cx - 0.5;
        my = cy - 0.5;
        grow = scale;
    }
    let t = radians(angle);
    let (a, bb) = (crt::cos(t) / grow, crt::sin(t) / grow);
    let ox = out_w as f64 / 2.0 - 0.5;
    let oy = out_h as f64 / 2.0 - 0.5;
    let matrix = [a, -bb, mx - a * ox + bb * oy, bb, a, my - bb * ox - a * oy];
    Ok(TurnedPlan { resize, affine: AffineCall { src, w: out_w, h: out_h, matrix } })
}

// --- The calls themselves (P2-6): dfv_core makes the pixels ---------------------

/// 8-bit RGB pixels read in place: `h` rows of `w` pixels, `stride` bytes
/// apart, the first at `data[0]`. Its edge is the picture's edge, as Python
/// hands dfv_core a numpy slice.
#[derive(Clone, Copy, Debug)]
pub struct View<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub w: u32,
    pub h: u32,
}

impl<'a> View<'a> {
    /// The part (x, y, w, h) of this view, still read in place.
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> View<'a> {
        let start = y as usize * self.stride + x as usize * 3;
        let len = if w == 0 || h == 0 { 0 } else { (h as usize - 1) * self.stride + w as usize * 3 };
        View { data: &self.data[start..start + len], stride: self.stride, w, h }
    }
}

/// `w` x `h` packed RGB pixels made for the encoder (`np.empty`): zeroed
/// lazily by the OS, and a refusal rather than an abort when memory is short
/// (Python's MemoryError, which `export_image` catches).
pub fn pixels(w: u32, h: u32) -> Result<Vec<u8>, dfv_core::api::CoreError> {
    let no_memory = || dfv_core::api::CoreError {
        code: dfv_core::ERR_MEMORY,
        message: "There is not enough free memory for this.".into(),
    };
    let len = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(3)).ok_or_else(no_memory)?;
    if len == 0 {
        return Ok(Vec::new());
    }
    let layout = std::alloc::Layout::array::<u8>(len).map_err(|_| no_memory())?;
    // SAFETY: a non-zero size; the zeroed bytes are initialised u8s, and a
    // Vec<u8> of capacity `len` has this very layout.
    unsafe {
        let ptr = std::alloc::alloc_zeroed(layout);
        if ptr.is_null() {
            return Err(no_memory());
        }
        Ok(Vec::from_raw_parts(ptr, len, len))
    }
}

/// One resize of a plan, from `src` (the part `region` of it) into `out`, packed.
pub(super) fn resize_into(src: &View, call: &ResizeCall, out: &mut [u8], threads: usize, cancel: &AtomicI32, told: Told) -> Result<(), CoreError> {
    let [rx, ry, rw, rh] = call.region;
    let part = src.crop(rx, ry, rw, rh);
    let crop = call.crop.unwrap_or([0.0, 0.0, rw as f64, rh as f64]);
    let (w, h, flags) = (call.w, call.h, call.linear as u32);
    // SAFETY: `part` holds every row, and nobody writes them.
    unsafe {
        api::resize_rows(
            part.data.as_ptr(), part.stride, rw, rh, crop, out, w as usize * 3, w, h, (0, h), flags, threads_arg(threads), cancel, Some(told),
        )
    }
}

/// One `dfv_affine_rgb8` call, the edge's colour outside (flags 0), into `out`, packed.
pub(super) fn affine_into(src: &View, call: &AffineCall, out: &mut [u8], threads: usize, cancel: &AtomicI32, told: Told) -> Result<(), CoreError> {
    let (w, h) = (call.w, call.h);
    api::affine_rgb8_told(
        src.data, src.stride, src.w, src.h, out, w as usize * 3, w, h, &call.matrix, 0, threads_arg(threads), cancel, Some(told),
    )
}

/// `max(1, int(threads))`, as native.py passes it.
pub(super) fn threads_arg(threads: usize) -> i32 {
    threads.clamp(1, i32::MAX as usize) as i32
}

/// `imaging._native_resized`: the level crop `view` resampled to exactly
/// `out_w` x `out_h` by dfv_core (packed RGB), with the very calls and
/// arguments `native.resize` and `native.affine` make. (A writer's own use,
/// for a small picture; `export` makes its pixels in `made`.)
pub fn native_resized(
    view: &View,
    out_w: u32,
    out_h: u32,
    linear: bool,
    threads: usize,
    cancel: &AtomicI32,
) -> Result<Vec<u8>, CoreError> {
    native_resized_told(view, (out_w, out_h), linear, threads, cancel, &|_| ())
}

pub(super) fn native_resized_told(
    view: &View,
    (out_w, out_h): (u32, u32),
    linear: bool,
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
) -> Result<Vec<u8>, CoreError> {
    let plan = resized_plan(view.w, view.h, out_w, out_h, linear);
    let mut small = None;
    if let Some(call) = &plan.resize {
        let mut out = pixels(call.w, call.h)?;
        resize_into(view, call, &mut out, threads, cancel, told)?;
        small = Some(out);
    }
    let Some(affine) = &plan.affine else {
        // (resized_plan always makes one call or both for a size that differs.)
        return small.ok_or_else(|| CoreError { code: dfv_core::ERR_ARGS, message: "resize: nothing to do".into() });
    };
    let src = match &small {
        Some(rows) => View { data: rows, stride: affine.src.0 as usize * 3, w: affine.src.0, h: affine.src.1 },
        None => *view,
    };
    let mut out = pixels(out_w, out_h)?;
    affine_into(&src, affine, &mut out, threads, cancel, &|_| ())?;
    Ok(out)
}

/// `imaging._native_turned`: a turned box of the picture `full`, straightened
/// and resampled, all at once: what `made` makes from the same plan, for the
/// tests of the rich road's resizer.
#[cfg(test)]
pub(crate) fn native_turned(full: &View, b: CropBox, angle: f64, (out_w, out_h): (u32, u32), linear: bool, threads: usize) -> Vec<u8> {
    let go = AtomicI32::new(0);
    let plan = turned_plan(full.w, full.h, b, angle, out_w, out_h, linear).unwrap();
    let made = plan.resize.as_ref().map(|call| {
        let mut out = pixels(call.w, call.h).unwrap();
        resize_into(full, call, &mut out, threads, &go, &|_| ()).unwrap();
        out
    });
    let (w, h) = plan.affine.src;
    let src = made.as_ref().map_or(*full, |rows| View { data: rows, stride: w as usize * 3, w, h });
    let mut out = pixels(out_w, out_h).unwrap();
    affine_into(&src, &plan.affine, &mut out, threads, &go, &|_| ()).unwrap();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toward_zero_steps_one_ulp() {
        assert_eq!(toward_zero(1.0), 0.9999999999999999);
        assert_eq!(toward_zero(-1.0), -0.9999999999999999);
        assert_eq!(toward_zero(0.0), 0.0);
        assert_eq!(toward_zero(f64::MIN_POSITIVE), 2.225073858507201e-308);
    }

    #[test]
    fn cos_and_sin_are_the_crts() {
        // math.cos(math.radians(90)), math.sin(math.radians(180)) in Python.
        // (While it runs: rustc on Windows works constants out with mingw's, for Linux too.)
        let given = std::hint::black_box::<f64>;
        assert_eq!(crt::cos(radians(given(90.0))), 6.123233995736766e-17);
        assert_eq!(crt::sin(radians(given(180.0))), 1.2246467991473532e-16);
    }

    #[test]
    fn level_and_crop() {
        assert!(is_level(1e-7) && !is_level(1e-6));
        assert_eq!(axis_crop_pixels([300.0, 200.0, 200.0, 140.0], 600, 400), (200, 130, 200, 140));
        assert_eq!(axis_crop_pixels([0.0, 0.0, 2.5, 0.2], 600, 400), (0, 0, 2, 1));
    }

    #[test]
    fn outside_is_refused() {
        let e = turn_area(600, 400, [5000.0, 200.0, 100.0, 100.0], 10.0, 0.5).unwrap_err();
        assert_eq!(e.reason, OUTSIDE);
    }
}
