//! Resize against a slow, plain reference (floating point, no tiles, no
//! SIMD), for every CPU level, shrinking and enlarging, with boxes that start
//! and end between pixels.

use super::*;
use crate::guarded::Guarded;
use crate::{CANCELLED, ERR_ARGS};
use std::sync::atomic::{AtomicI32, Ordering};

// ---------------------------------------------------------------------------
// The reference
// ---------------------------------------------------------------------------

fn lanczos3(x: f64) -> f64 {
    let x = x.abs();
    if x < 1e-12 {
        1.0
    } else if x >= 3.0 {
        0.0
    } else {
        let a = x * std::f64::consts::PI;
        (a.sin() / a) * ((a / 3.0).sin() / (a / 3.0))
    }
}

/// First source sample and weights for output sample `i`, when the stretch
/// `c0 .. c0 + cw` of `n_in` samples becomes `n_out` samples. Sample k covers
/// k .. k + 1; the kernel widens with the shrink; weights that would fall
/// outside the picture are dropped and the rest scaled to add up to one.
fn taps(n_in: usize, c0: f64, cw: f64, n_out: usize, i: usize) -> (usize, Vec<f64>) {
    taps_of(&lanczos3, 3.0, n_in, c0, cw, n_out, i)
}

/// The same for any kernel that reaches `support` pixels to each side.
fn taps_of(kernel: &dyn Fn(f64) -> f64, support: f64, n_in: usize, c0: f64, cw: f64, n_out: usize, i: usize) -> (usize, Vec<f64>) {
    let scale = cw / n_out as f64;
    let wide = scale.max(1.0);
    let centre = c0 + (i as f64 + 0.5) * scale;
    let lo = ((centre - support * wide).floor() as i64).clamp(0, n_in as i64 - 1) as usize;
    let hi = ((centre + support * wide).ceil() as i64).clamp(lo as i64 + 1, n_in as i64) as usize;
    let mut w: Vec<f64> = (lo..hi).map(|j| kernel((j as f64 + 0.5 - centre) / wide)).collect();
    let sum: f64 = w.iter().sum();
    for v in w.iter_mut() {
        *v /= sum;
    }
    (lo, w)
}

/// Separable Lanczos3 in f64 on values already mapped by `to` and mapped back by `from`.
fn reference(src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize, to: &dyn Fn(u8) -> f64,
             from: &dyn Fn(f64) -> f64) -> Vec<u8> {
    reference_of(&lanczos3, 3.0, src, sw, sh, crop, dw, dh, to, from)
}

/// Nothing is clipped or rounded here before the very end.
#[allow(clippy::too_many_arguments)]
fn reference_of(kernel: &dyn Fn(f64) -> f64, support: f64, src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize,
                to: &dyn Fn(u8) -> f64, from: &dyn Fn(f64) -> f64) -> Vec<u8> {
    let taps = |n_in: usize, c0: f64, cw: f64, n_out: usize, i: usize| taps_of(kernel, support, n_in, c0, cw, n_out, i);
    let to: Vec<f64> = (0..=255u8).map(to).collect();
    let mut mid = vec![0f64; sh * dw * 3];
    for x in 0..dw {
        let (lo, w) = taps(sw, crop.x, crop.w, dw, x);
        for y in 0..sh {
            for c in 0..3 {
                mid[(y * dw + x) * 3 + c] = w.iter().enumerate().map(|(k, w)| w * to[src[(y * sw + lo + k) * 3 + c] as usize]).sum();
            }
        }
    }
    let mut out = vec![0u8; dw * dh * 3];
    for y in 0..dh {
        let (lo, w) = taps(sh, crop.y, crop.h, dh, y);
        for x in 0..dw {
            for c in 0..3 {
                let v: f64 = w.iter().enumerate().map(|(k, w)| w * mid[((lo + k) * dw + x) * 3 + c]).sum();
                out[(y * dw + x) * 3 + c] = from(v).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn reference_srgb(src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize) -> Vec<u8> {
    reference(src, sw, sh, crop, dw, dh, &|v| v as f64, &|v| v)
}

fn to_light(v: u8) -> f64 {
    let s = v as f64 / 255.0;
    if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
}

fn from_light(l: f64) -> f64 {
    let l = l.clamp(0.0, 1.0);
    255.0 * if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
}

fn reference_linear(src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize) -> Vec<u8> {
    reference(src, sw, sh, crop, dw, dh, &to_light, &from_light)
}

/// Catmull-Rom as the books have it (exactly 0 one pixel from the centre).
fn catmull_rom_plain(x: f64) -> f64 {
    let x = x.abs();
    if x < 1.0 {
        (1.5 * x - 2.5) * x * x + 1.0
    } else if x < 2.0 {
        ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0
    } else {
        0.0
    }
}

fn reference_catmull(src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize, linear: bool) -> Vec<u8> {
    if linear {
        reference_of(&catmull_rom_plain, 2.0, src, sw, sh, crop, dw, dh, &to_light, &from_light)
    } else {
        reference_of(&catmull_rom_plain, 2.0, src, sw, sh, crop, dw, dh, &|v| v as f64, &|v| v)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Soft shapes plus fine grain, kept away from black and white so that
/// neither side clips (the two round differently when they do).
fn scene(w: usize, h: usize) -> Vec<u8> {
    let mut s = 12345u32;
    let mut px = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                let grain = ((s >> 24) as f64 - 128.0) * 0.12;
                let (fx, fy) = (x as f64, y as f64);
                let wave = 60.0 * ((fx * 0.11 + c as f64).sin() * (fy * 0.07).cos()) + 20.0 * ((fx + fy) * 0.9).sin();
                px[(y * w + x) * 3 + c] = (128.0 + wave + grain).clamp(30.0, 225.0) as u8;
            }
        }
    }
    px
}

/// What the ringing kernels overshoot on: noise over the whole range of
/// levels on the left, saturated star cores on a black sky on the right.
fn stars(w: usize, h: usize) -> Vec<u8> {
    let mut s = 777u32;
    let mut px = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                px[(y * w + x) * 3 + c] = if x < w / 2 {
                    (s >> 24) as u8
                } else if (x / 7 + y / 5) % 3 == 0 && x % 7 < 3 && y % 5 < 2 {
                    255
                } else {
                    0
                };
            }
        }
    }
    px
}

fn quiet() -> Hooks<'static> {
    Hooks { cancel: std::ptr::null(), progress: None, user: std::ptr::null_mut(), told: None }
}

fn job(level: Level, linear: bool, tile: (u32, u32)) -> Job {
    Job { level, filter: 0, linear, threads: 4, tile }
}

fn run(src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize, job: &Job) -> Vec<u8> {
    let mut out = vec![0u8; dw * dh * 3];
    let s = Strided::<U8x3>::new(src.as_ptr() as *mut u8, (sw * 3) as isize, sw as u32, sh as u32);
    let d = Strided::<U8x3>::new(out.as_mut_ptr(), (dw * 3) as isize, dw as u32, dh as u32);
    resize(s, crop, d, job, &quiet()).expect("resize");
    out
}

/// (largest difference, PSNR in dB)
fn compare(a: &[u8], b: &[u8]) -> (i32, f64) {
    assert_eq!(a.len(), b.len());
    let mut max = 0;
    let mut sq = 0f64;
    for (x, y) in a.iter().zip(b) {
        let d = (*x as i32 - *y as i32).abs();
        max = max.max(d);
        sq += (d * d) as f64;
    }
    let mse = sq / a.len() as f64;
    (max, if mse == 0.0 { 99.0 } else { 10.0 * (255.0 * 255.0 / mse).log10() })
}

fn whole(w: usize, h: usize) -> Crop {
    Crop { x: 0.0, y: 0.0, w: w as f64, h: h as f64 }
}

/// (source size, box, output size): shrinks, enlargements, unequal scales,
/// boxes between pixels, a single output pixel, and sizes that leave a
/// narrow last tile.
fn cases() -> Vec<(usize, usize, Crop, usize, usize)> {
    vec![
        (200, 150, whole(200, 150), 60, 45),                                 // 3.33x smaller
        (200, 150, whole(200, 150), 61, 47),                                 // not a whole ratio
        (200, 150, whole(200, 150), 17, 150),                                // 11.8x in x only
        (90, 70, whole(90, 70), 135, 105),                                   // 1.5x larger
        (90, 70, whole(90, 70), 243, 189),                                   // 2.7x larger
        (90, 70, whole(90, 70), 200, 31),                                    // larger in x, smaller in y
        (200, 150, Crop { x: 10.3, y: 7.7, w: 150.4, h: 112.8 }, 64, 48),    // box between pixels, smaller
        (200, 150, Crop { x: 40.25, y: 30.5, w: 60.5, h: 45.25 }, 150, 112), // box between pixels, larger
        (200, 150, Crop { x: 0.0, y: 0.0, w: 199.5, h: 149.9 }, 66, 50),
        (64, 48, whole(64, 48), 1, 1),
        (5, 4, whole(5, 4), 40, 33),
        (3, 2, whole(3, 2), 2, 1),
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn resize_matches_the_slow_reference_at_every_cpu_level() {
    let mut worst = (0, 99.0f64);
    for level in cpu::available() {
        for (sw, sh, crop, dw, dh) in cases() {
            let src = scene(sw, sh);
            let want = reference_srgb(&src, sw, sh, crop, dw, dh);
            let got = run(&src, sw, sh, crop, dw, dh, &job(level, false, (0, 0)));
            let (max, psnr) = compare(&got, &want);
            // The result is rounded from 16 bits to whole levels, so a level
            // of difference is its nature; a shift of a tenth of a pixel
            // would show as 10 levels and 35 dB on this picture.
            assert!(max <= 1 && psnr >= 53.0, "{level:?} {sw}x{sh} {crop:?} -> {dw}x{dh}: max {max}, {psnr:.1} dB");
            worst = (worst.0.max(max), worst.1.min(psnr));
        }
    }
    eprintln!("resize vs reference: worst max difference {}, worst PSNR {:.1} dB", worst.0, worst.1);
}

#[test]
fn linear_light_matches_the_slow_reference_at_every_cpu_level() {
    let mut worst = (0, 99.0f64);
    for level in cpu::available() {
        for (sw, sh, crop, dw, dh) in cases() {
            let src = scene(sw, sh);
            let want = reference_linear(&src, sw, sh, crop, dw, dh);
            let got = run(&src, sw, sh, crop, dw, dh, &job(level, true, (0, 0)));
            let (max, psnr) = compare(&got, &want);
            assert!(max <= 1 && psnr >= 70.0, "{level:?} {sw}x{sh} {crop:?} -> {dw}x{dh}: max {max}, {psnr:.1} dB");
            worst = (worst.0.max(max), worst.1.min(psnr));
        }
    }
    eprintln!("linear resize vs reference: worst max difference {}, worst PSNR {:.1} dB", worst.0, worst.1);
    // Linear light is not the same thing as plain averaging: black and white
    // stripes average to 188, not 128.
    let (sw, sh) = (64usize, 8usize);
    let stripes: Vec<u8> = (0..sw * sh * 3).map(|i| if (i / 3) % 2 == 0 { 255 } else { 0 }).collect();
    let out = run(&stripes, sw, sh, whole(sw, sh), 8, 2, &job(cpu::detected(), true, (0, 0)));
    assert!(out[12..15].iter().all(|v| (186..=190).contains(v)), "{:?}", &out[12..15]);
    let out = run(&stripes, sw, sh, whole(sw, sh), 8, 2, &job(cpu::detected(), false, (0, 0)));
    assert!(out[12..15].iter().all(|v| (126..=130).contains(v)), "{:?}", &out[12..15]);
}

/// The fast paths against the plain one, directly.
#[test]
fn the_cpu_levels_agree_with_each_other() {
    let mut worst = (0, 99.0f64);
    for linear in [false, true] {
        for (sw, sh, crop, dw, dh) in cases() {
            let src = scene(sw, sh);
            let plain = run(&src, sw, sh, crop, dw, dh, &job(Level::Sse2, linear, (0, 0)));
            for level in cpu::available() {
                let got = run(&src, sw, sh, crop, dw, dh, &job(level, linear, (0, 0)));
                let (max, psnr) = compare(&got, &plain);
                assert!(max <= 1 && psnr >= 55.0, "{level:?} linear {linear} {sw}x{sh} -> {dw}x{dh}: max {max}, {psnr:.1} dB");
                worst = (worst.0.max(max), worst.1.min(psnr));
            }
        }
    }
    eprintln!("resize, CPU levels vs plain: worst max difference {}, worst PSNR {:.1} dB", worst.0, worst.1);
}

/// Cutting the output into tiles must not show: every tiling gives what one
/// tile the size of the output gives (to a level, where an inner tile keeps
/// one more bit of weight than a tile that touches the edge).
#[test]
fn tiles_leave_no_seams() {
    let mut worst = (0, 99.0f64);
    for linear in [false, true] {
        for (sw, sh, crop, dw, dh) in cases() {
            let src = scene(sw, sh);
            let level = cpu::detected();
            let one = run(&src, sw, sh, crop, dw, dh, &job(level, linear, (dw as u32, dh as u32)));
            for tile in [(0, 0), (7, 5), (1, 1), (dw as u32, 3), (16, dh as u32)] {
                let got = run(&src, sw, sh, crop, dw, dh, &job(level, linear, tile));
                let (max, psnr) = compare(&got, &one);
                assert!(max <= 2 && psnr >= 62.0, "linear {linear} {sw}x{sh} -> {dw}x{dh} tiles {tile:?}: max {max}, {psnr:.1} dB");
                worst = (worst.0.max(max), worst.1.min(psnr));
            }
        }
    }
    eprintln!("resize, tiles vs one tile: worst max difference {}, worst PSNR {:.1} dB", worst.0, worst.1);
}

/// A soft blob at a known place between pixels must come out where the
/// geometry says, to a fiftieth of an output pixel.
#[test]
fn a_blob_lands_where_it_should() {
    let (sw, sh) = (240usize, 180usize);
    let (bx, by, sigma) = (131.37f64, 77.81f64, 5.5f64);
    let mut src = vec![40u8; sw * sh * 3];
    for y in 0..sh {
        for x in 0..sw {
            let d2 = (x as f64 - bx).powi(2) + (y as f64 - by).powi(2);
            let v = (40.0 + 180.0 * (-d2 / (2.0 * sigma * sigma)).exp()).round() as u8;
            src[(y * sw + x) * 3..(y * sw + x) * 3 + 3].fill(v);
        }
    }
    let boxes = [
        (whole(sw, sh), 72, 54),                                           // 3.33x smaller
        (whole(sw, sh), 360, 270),                                         // 1.5x larger
        (whole(sw, sh), 97, 131),                                          // unequal
        (Crop { x: 60.6, y: 20.2, w: 140.7, h: 110.3 }, 50, 39),           // box between pixels, smaller
        (Crop { x: 100.25, y: 50.75, w: 70.5, h: 60.5 }, 211, 181),        // box between pixels, larger
    ];
    let mut worst = [0f64; 2];
    for level in cpu::available() {
        for linear in [false, true] {
            for (crop, dw, dh) in boxes {
                let out = run(&src, sw, sh, crop, dw, dh, &job(level, linear, (0, 0)));
                let (mut sum, mut mx, mut my) = (0f64, 0f64, 0f64);
                for y in 0..dh {
                    for x in 0..dw {
                        let mut v = out[(y * dw + x) * 3] as f64;
                        if linear {
                            // weigh by light, as the averaging did
                            let lin = |s: f64| ((s / 255.0 + 0.055) / 1.055).powf(2.4);
                            v = lin(v) - lin(40.0);
                        } else {
                            v -= 40.0;
                        }
                        sum += v;
                        mx += v * x as f64;
                        my += v * y as f64;
                    }
                }
                // Source index u (pixel centre) -> output index.
                let want_x = (bx + 0.5 - crop.x) / (crop.w / dw as f64) - 0.5;
                let want_y = (by + 0.5 - crop.y) / (crop.h / dh as f64) - 0.5;
                let (ex, ey) = (mx / sum - want_x, my / sum - want_y);
                // In linear light the blob is not symmetric in the levels the
                // source was drawn in, so only the 8-bit path is held to 0.02.
                let limit = if linear { 0.05 } else { 0.02 };
                assert!(ex.abs() < limit && ey.abs() < limit,
                        "{level:?} linear {linear} {crop:?} -> {dw}x{dh}: off by {ex:.4}, {ey:.4} px");
                worst[linear as usize] = worst[linear as usize].max(ex.abs()).max(ey.abs());
            }
        }
    }
    eprintln!("resize, blob placement: worst error {:.4} px (linear light {:.4} px)", worst[0], worst[1]);
}

#[test]
fn same_size_is_a_copy_and_flat_stays_flat() {
    let (w, h) = (53usize, 41usize);
    let src = scene(w, h);
    for linear in [false, true] {
        let out = run(&src, w, h, whole(w, h), w, h, &job(cpu::detected(), linear, (0, 0)));
        assert!(out == src, "linear {linear}: a resize to the same size changed pixels");
        for v in [0u8, 1, 127, 254, 255] {
            let flat = vec![v; w * h * 3];
            for (dw, dh) in [(20, 15), (80, 70)] {
                let out = run(&flat, w, h, whole(w, h), dw, dh, &job(cpu::detected(), linear, (0, 0)));
                assert!(out.iter().all(|&o| o == v), "linear {linear}: flat {v} did not stay flat at {dw}x{dh}");
            }
        }
    }
}

type Call = (usize, usize, isize, isize, i32, i32, i32, i32);

unsafe fn ffi(src: *const u8, dst: *mut u8, (sw, sh, sp, dp, dw, dh, filter, flags): Call, crop: Crop, cancel: *const i32,
              progress: Option<Progress>, user: *mut c_void) -> i32 {
    dfv_resize_rgb8(src, sp, sw as i32, sh as i32, crop.x, crop.y, crop.w, crop.h, dst, dp, dw, dh, filter, flags as u32, 4,
                    0, 0, cancel, progress, user)
}

#[test]
fn rows_may_be_spread_out_and_nothing_else_is_touched() {
    let _steady = cpu::LIMIT_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let (sw, sh, dw, dh) = (120usize, 90usize, 50usize, 37usize);
    let src = scene(sw, sh);
    let (sp, dp) = (sw * 3 + 5, dw * 3 + 9);
    let mut spread = vec![0x11u8; sp * sh];
    for y in 0..sh {
        spread[y * sp..y * sp + sw * 3].copy_from_slice(&src[y * sw * 3..(y + 1) * sw * 3]);
    }
    for flags in [0, 1] {
        let want = run(&src, sw, sh, whole(sw, sh), dw, dh, &job(cpu::detected(), flags == 1, (0, 0)));
        let mut out = vec![0x77u8; dp * dh];
        let code = unsafe {
            ffi(spread.as_ptr(), out.as_mut_ptr(), (sw, sh, sp as isize, dp as isize, dw as i32, dh as i32, 0, flags),
                whole(sw, sh), std::ptr::null(), None, std::ptr::null_mut())
        };
        assert_eq!(code, OK);
        for y in 0..dh {
            assert!(out[y * dp..y * dp + dw * 3] == want[y * dw * 3..(y + 1) * dw * 3], "row {y}");
            assert!(out[y * dp + dw * 3..(y + 1) * dp].iter().all(|&v| v == 0x77), "wrote past the end of row {y}");
        }
    }
}

#[test]
fn resize_refuses_impossible_arguments() {
    let src = scene(20, 10);
    let mut out = vec![0u8; 8 * 4 * 3];
    let (s, d) = (src.as_ptr(), out.as_mut_ptr());
    let good: Call = (20, 10, 60, 24, 8, 4, 0, 0);
    let all = whole(20, 10);
    let null = std::ptr::null_mut();
    let call = |s: *const u8, d: *mut u8, c: Call, crop: Crop| unsafe { ffi(s, d, c, crop, std::ptr::null(), None, null) };
    assert_eq!(call(s, d, good, all), OK);
    assert_eq!(call(std::ptr::null(), d, good, all), ERR_ARGS);
    assert_eq!(call(s, std::ptr::null_mut(), good, all), ERR_ARGS);
    assert_eq!(call(s, d, (0, 10, 60, 24, 8, 4, 0, 0), all), ERR_ARGS);
    assert_eq!(call(s, d, (20, 10, 59, 24, 8, 4, 0, 0), all), ERR_ARGS); // source rows overlap
    assert_eq!(call(s, d, (20, 10, 60, 23, 8, 4, 0, 0), all), ERR_ARGS); // output rows overlap
    assert_eq!(call(s, d, (20, 10, -60, 24, 8, 4, 0, 0), all), ERR_ARGS);
    assert_eq!(call(s, d, (20, 10, 60, 24, 0, 4, 0, 0), all), ERR_ARGS);
    assert_eq!(call(s, d, (20, 10, 60, 24, 8, -4, 0, 0), all), ERR_ARGS);
    assert_eq!(call(s, d, (20, 10, 60, isize::MAX / 2, 8, 4, 0, 0), all), ERR_ARGS); // too big to address
    assert_eq!(call(s, d, (20, 10, 60, 24, 8, 4, 8, 0), all), ERR_ARGS); // no such filter
    assert_eq!(call(s, d, (20, 10, 60, 24, 8, 4, -1, 0), all), ERR_ARGS);
    assert_eq!(call(s, d, (20, 10, 60, 24, 8, 4, 0, 4), all), ERR_ARGS); // no such flag
    for bad in [
        Crop { x: -1.0, ..all },
        Crop { y: -0.001, ..all },
        Crop { w: 20.1, ..all },
        Crop { h: 0.0, ..all },
        Crop { w: -5.0, ..all },
        Crop { x: 19.5, w: 1.0, ..all },
        Crop { x: f64::NAN, ..all },
        Crop { h: f64::NAN, ..all },
        Crop { w: f64::INFINITY, ..all },
        Crop { x: 20.0, w: 1e-9, ..all },
    ] {
        assert_eq!(call(s, d, good, bad), ERR_ARGS, "{bad:?}");
    }
    // The other kernels work too.
    for filter in 1..=7 {
        assert_eq!(call(s, d, (20, 10, 60, 24, 8, 4, filter, 0), all), OK);
    }
}

unsafe extern "C" fn record(user: *mut c_void, percent: f64) -> i32 {
    (*(user as *mut Vec<f64>)).push(percent);
    0
}

unsafe extern "C" fn stop_now(user: *mut c_void, _percent: f64) -> i32 {
    (*(user as *const AtomicI32)).fetch_add(1, Ordering::SeqCst);
    1
}

#[test]
fn resize_reports_progress_and_can_be_cancelled() {
    let _steady = cpu::LIMIT_LOCK.read().unwrap_or_else(|e| e.into_inner());
    // Big enough to outlast several ticks on one thread on the fastest PC there
    // is, so that a stop request made while it runs is seen in time. (That progress
    // is reported along the way is checked without a stopwatch in pool.rs.)
    let (sw, sh, dw, dh) = (3000usize, 2400usize, 6600usize, 5280usize);
    let src = scene(sw, sh);
    let mut out = vec![0u8; dw * dh * 3];
    let c: Call = (sw, sh, (sw * 3) as isize, (dw * 3) as isize, dw as i32, dh as i32, 0, 1);
    let one_thread = |cancel: *const i32, progress: Option<Progress>, user: *mut c_void, out: &mut [u8]| unsafe {
        dfv_resize_rgb8(src.as_ptr(), c.2, sw as i32, sh as i32, 0.0, 0.0, sw as f64, sh as f64, out.as_mut_ptr(), c.3,
                        c.4, c.5, 0, 1, 1, 0, 0, cancel, progress, user)
    };

    let mut seen: Vec<f64> = Vec::new();
    assert_eq!(one_thread(std::ptr::null(), Some(record), &mut seen as *mut _ as *mut c_void, &mut out), OK);
    assert!(seen.windows(2).all(|p| p[0] <= p[1]) && seen.iter().all(|p| (0.0..=100.0).contains(p)), "{seen:?}");
    assert_eq!(*seen.last().unwrap(), 100.0);
    assert_eq!(seen[0], 0.0);

    // The flag already set: stopped at once.
    let flag = AtomicI32::new(1);
    assert_eq!(one_thread(flag.as_ptr(), None, std::ptr::null_mut(), &mut out), CANCELLED);

    // The flag set from another thread once the call has begun: its first report
    // waits for that. (It looks again a tick later. On a busy PC the picture may be
    // done before the calling thread has its turn.)
    unsafe extern "C" fn begun(user: *mut c_void, _percent: f64) -> i32 {
        let [begun, flag] = &*(user as *const [AtomicI32; 2]);
        begun.store(1, Ordering::SeqCst);
        while flag.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        0
    }
    crate::tries::tried("a flag set after the start", 1, || {
        let both = [AtomicI32::new(0), AtomicI32::new(0)];
        let started = std::time::Instant::now();
        let code = std::thread::scope(|s| {
            s.spawn(|| {
                while both[0].load(Ordering::SeqCst) == 0 {
                    std::thread::yield_now();
                }
                both[1].store(1, Ordering::SeqCst);
            });
            one_thread(both[1].as_ptr(), Some(begun), &both as *const _ as *mut c_void, &mut out)
        });
        let took = started.elapsed();
        match code {
            CANCELLED if took.as_millis() < 5000 => Ok(()),
            CANCELLED => Err(format!("{took:?}").into()),
            _ => Err(crate::tries::raced(format!("code {code} after {took:?}"))),
        }
    });

    // The callback asking to stop.
    let calls = AtomicI32::new(0);
    assert_eq!(one_thread(std::ptr::null(), Some(stop_now), &calls as *const _ as *mut c_void, &mut out), CANCELLED);
    assert_eq!(calls.load(Ordering::SeqCst), 1, "after a stop request the callback is left alone");
}

/// Many calls at once share the one pool and all finish with the right pixels.
#[test]
fn calls_from_many_threads_share_the_pool() {
    let (sw, sh, dw, dh) = (300usize, 200usize, 110usize, 73usize);
    let src = scene(sw, sh);
    let want = run(&src, sw, sh, whole(sw, sh), dw, dh, &job(cpu::detected(), false, (0, 0)));
    std::thread::scope(|s| {
        for t in 0..12 {
            let (src, want) = (&src, &want);
            s.spawn(move || {
                for _ in 0..5 {
                    let j = Job { level: cpu::detected(), filter: 0, linear: false, threads: 1 + t % 5, tile: (0, 0) };
                    assert!(run(src, sw, sh, whole(sw, sh), dw, dh, &j) == *want);
                }
            });
        }
    });
}

// ---------------------------------------------------------------------------
// Kernels with a zero inside their support (found in review)
// ---------------------------------------------------------------------------

/// What the resize crate cannot take (see `filter_of`): a kernel that is
/// exactly zero, or negative, inside its support. None that reaches it is.
#[test]
fn the_kernels_handed_to_the_resize_crate_are_positive_inside_their_support() {
    let mut handed = 0;
    for code in 0..=7 {
        let k = filter_of(code).unwrap();
        // The kernels that ring stay here, in linear light or not.
        assert_eq!(k.direct.is_none(), code <= 2, "filter {code}");
        if k.direct.is_none() || matches!(k.direct, Some(ResizeAlg::Nearest)) {
            continue;
        }
        handed += 1;
        // Every position a whole-number or simple-fraction scale can ask
        // for, and a fine sweep. (The box is one-sided at its very edge.)
        let mut places: Vec<f64> = Vec::new();
        for den in 1..=64 {
            places.extend((0..(k.support * den as f64).ceil() as i32).map(|num| num as f64 / den as f64));
        }
        places.extend((0..200_000).map(|i| i as f64 * k.support / 200_000.0));
        for x in places {
            if x < k.support {
                assert!((k.curve)(x) > 0.0 && (k.curve)(-x) > 0.0, "filter {code} is not positive at {x}, inside its support");
            }
        }
        assert_eq!((k.curve)(k.support + 0.25), 0.0);
        assert_eq!((k.curve)(-k.support - 0.25), 0.0);
    }
    assert_eq!(handed, 4);
    // The zero that the crate's own Catmull-Rom has, as ours has: harmless
    // here, where no weight is ever dropped from a window.
    assert_eq!(catmull_rom(1.0), 0.0);
    assert_eq!(catmull_rom_plain(1.0), 0.0);
    for i in 0..2000 {
        let x = i as f64 / 1000.0 + 0.0003;
        assert!((catmull_rom(x) - catmull_rom_plain(x)).abs() < 1e-12, "{x}");
    }
}

/// Each of these read far outside the source (the process died), or left a
/// black line, or gave pixels that changed from run to run, while filter 1
/// was the crate's own Catmull-Rom: a tile's first or last output pixel was
/// centred on a source pixel.
#[test]
fn catmull_rom_tiles_may_start_and_end_on_a_pixel_centre() {
    let mut worst = (0, 99.0f64);
    let boxes = [
        // (source, box, output, tile)
        ((64usize, 64usize), Crop { x: 1.25, y: 0.0, w: 16.0, h: 16.0 }, (32usize, 32usize), (0u32, 0u32)),
        ((64, 64), Crop { x: 0.0, y: 1.25, w: 16.0, h: 16.0 }, (32, 32), (0, 0)),
        ((64, 64), Crop { x: 1.25, y: 1.25, w: 16.0, h: 16.0 }, (32, 32), (5, 3)),
        ((1400, 8), whole(1400, 8), (4200, 24), (0, 0)),   // 3x, default tiles
        ((1000, 12), whole(1000, 12), (3000, 36), (1024, 256)),
        ((170, 9), whole(170, 9), (850, 45), (64, 16)),    // 5x
        ((53, 37), whole(53, 37), (23, 19), (3, 2)),
        ((53, 37), whole(53, 37), (159, 111), (1, 1)),
    ];
    for level in cpu::available() {
        for linear in [false, true] {
            for ((sw, sh), crop, (dw, dh), tile) in boxes {
                let src = scene(sw, sh);
                let want = reference_catmull(&src, sw, sh, crop, dw, dh, linear);
                let j = Job { level, filter: 1, linear, threads: 4, tile };
                let got = run(&src, sw, sh, crop, dw, dh, &j);
                let (max, psnr) = compare(&got, &want);
                assert!(max <= 1 && psnr >= 53.0,
                        "{level:?} linear {linear} {sw}x{sh} {crop:?} -> {dw}x{dh} tiles {tile:?}: max {max}, {psnr:.1} dB");
                worst = (worst.0.max(max), worst.1.min(psnr));
                // No black line (the scene has no pixel under 30).
                assert!(got.iter().all(|&v| v >= 25), "a dark line in {sw}x{sh} -> {dw}x{dh}, linear {linear}");
                // The same pixels every time.
                for _ in 0..3 {
                    assert!(run(&src, sw, sh, crop, dw, dh, &j) == got, "{sw}x{sh} -> {dw}x{dh} changed between runs");
                }
                // Tiles do not show.
                let one = run(&src, sw, sh, crop, dw, dh, &Job { tile: (dw as u32, dh as u32), ..j });
                let (max, _) = compare(&got, &one);
                assert!(max <= 2, "{sw}x{sh} -> {dw}x{dh} tiles {tile:?} against one tile: max {max}");
            }
        }
    }
    eprintln!("Catmull-Rom vs reference: worst max difference {}, worst PSNR {:.1} dB", worst.0, worst.1);
}

/// Every kernel, every way of cutting tiles: a flat picture stays flat (a
/// window that came out a column short showed as stale memory here), and the
/// tiled result is the one-tile result.
#[test]
fn every_kernel_keeps_flat_flat_and_shows_no_tiles() {
    let (sw, sh) = (61usize, 47usize);
    let src = scene(sw, sh);
    for filter in 0..=7 {
        for linear in [false, true] {
            for (dw, dh) in [(183usize, 141usize), (23, 19), (61, 47), (305, 94), (7, 3)] {
                for v in [0u8, 3, 128, 255] {
                    let flat = vec![v; sw * sh * 3];
                    let j = Job { level: cpu::detected(), filter, linear, threads: 4, tile: (5, 4) };
                    let out = run(&flat, sw, sh, whole(sw, sh), dw, dh, &j);
                    assert!(out.iter().all(|&o| o == v), "filter {filter} linear {linear}: flat {v} did not stay flat at {dw}x{dh}");
                }
                let one = run(&src, sw, sh, whole(sw, sh), dw, dh,
                              &Job { level: cpu::detected(), filter, linear, threads: 4, tile: (dw as u32, dh as u32) });
                for tile in [(0, 0), (1, 1), (3, 2), (16, 5)] {
                    let j = Job { level: cpu::detected(), filter, linear, threads: 4, tile };
                    let got = run(&src, sw, sh, whole(sw, sh), dw, dh, &j);
                    let (max, _) = compare(&got, &one);
                    assert!(max <= 2, "filter {filter} linear {linear} {dw}x{dh} tiles {tile:?}: max {max}");
                    assert!(run(&src, sw, sh, whole(sw, sh), dw, dh, &j) == got, "filter {filter}: changed between runs");
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Headroom between the two passes (found in review)
// ---------------------------------------------------------------------------

#[test]
fn linear_light_goes_there_and_back() {
    let l = luts();
    assert_eq!((l.to_light[0], l.to_light[255]), (0.0, LIGHT_ONE as f32));
    for v in 0..=255usize {
        let light = l.to_light[v];
        assert_eq!(l.to_srgb[light as usize], v as u8);
        // A sum that is a little off still lands on its level.
        for off in [-4.0f32, 4.0] {
            let i = (light + off + 0.5).max(0.0).min(LIGHT_ONE as f32) as usize;
            assert_eq!(l.to_srgb[i], v as u8, "level {v}, {off} off");
        }
    }
}

/// Saturated stars on black, and noise from 0 to 255: the first pass
/// overshoots, and what it overshot must reach the second pass. Clipped in
/// between (as the 8-bit path once did), pixels were up to 47 levels off.
#[test]
fn what_the_first_pass_overshoots_is_not_clipped() {
    let mut worst = [(0, 99.0f64); 2];
    let (sw, sh) = (140usize, 60usize);
    let src = stars(sw, sh);
    let sizes = [(420usize, 180usize), (378, 162), (210, 90), (187, 77), (140, 97), (93, 60), (42, 18), (20, 9)];
    for level in cpu::available() {
        for linear in [false, true] {
            for (dw, dh) in sizes {
                for crop in [whole(sw, sh), Crop { x: 10.3, y: 7.7, w: 120.4, h: 40.8 }] {
                    let want = if linear {
                        reference_linear(&src, sw, sh, crop, dw, dh)
                    } else {
                        reference_srgb(&src, sw, sh, crop, dw, dh)
                    };
                    let got = run(&src, sw, sh, crop, dw, dh, &job(level, linear, (0, 0)));
                    let (max, psnr) = compare(&got, &want);
                    assert!(max <= 1 && psnr >= 53.0, "{level:?} linear {linear} {crop:?} -> {dw}x{dh}: max {max}, {psnr:.1} dB");
                    let w = &mut worst[linear as usize];
                    *w = (w.0.max(max), w.1.min(psnr));
                }
            }
        }
    }
    eprintln!("resize of stars and full-range noise vs unclipped reference: worst max difference {} ({:.1} dB), linear light {} ({:.1} dB)",
              worst[0].0, worst[0].1, worst[1].0, worst[1].1);
    // The cubic kernels ring too.
    for filter in [1, 2] {
        let j = Job { level: cpu::detected(), filter, linear: false, threads: 4, tile: (0, 0) };
        let got = run(&src, sw, sh, whole(sw, sh), 420, 180, &j);
        if filter == 1 {
            let want = reference_catmull(&src, sw, sh, whole(sw, sh), 420, 180, false);
            let (max, psnr) = compare(&got, &want);
            assert!(max <= 1 && psnr >= 53.0, "Catmull-Rom: max {max}, {psnr:.1} dB");
        }
        assert!(got.iter().any(|&v| v == 0) && got.iter().any(|&v| v == 255));
    }
}

// ---------------------------------------------------------------------------
// Working memory of a large shrink (found in review)
// ---------------------------------------------------------------------------

/// What a tile holds does not grow with the square of the shrink: a row of
/// sums for each output row, as wide as the source columns it reads.
#[test]
fn a_tile_stays_small_whatever_the_shrink() {
    for (src_w, out_w) in [(24000.0, 3000.0), (24000.0, 96.0), (48000.0, 96.0), (100_000.0, 20.0), (2000.0, 6000.0), (500.0, 500.0)] {
        let s: f64 = src_w / out_w;
        let (tw, th) = wide_tile(s, 3.0);
        let columns = (tw as f64 * s + 6.0 * s.max(1.0) + 4.0).min(src_w);
        let bytes = columns * 12.0 * (th as f64 + 1.0);
        // The sums and one source row: little over a megabyte, or 8 rows of sums.
        assert!(bytes < 1.2e6 || (th == 8 && bytes < 110.0 * src_w), "{src_w} -> {out_w}: tiles of {tw} x {th}, {bytes} bytes");
        assert!((16..=2048).contains(&tw) && (8..=128).contains(&th));
    }
    // 24000 x 16000 -> 96 x 64 on 32 threads: 40 MB in all.
    let (tw, th) = wide_tile(250.0, 3.0);
    let columns = tw as f64 * 250.0 + 1504.0;
    assert!(32.0 * columns * 12.0 * (th as f64 + 1.0) < 40.0e6, "{tw} x {th}");
}

/// The windows of both passes: the weights the slow reference uses.
#[test]
fn windows_on_the_source_are_the_references() {
    let kernel = filter_of(0).unwrap();
    for (n_in, from, long, n_out) in [(150u32, 0.0, 150.0, 45u32), (150, 7.7, 112.8, 48), (70, 0.0, 70.0, 189), (2, 0.0, 2.0, 1), (3000, 0.0, 3000.0, 7)] {
        let w = Windows::new(&kernel, n_in, from, long / n_out as f64, n_out).unwrap();
        assert_eq!(w.spans.len(), n_out as usize);
        let (first, end) = w.reach(0, n_out);
        assert!(first < end && end <= n_in);
        for i in 0..n_out {
            let (want_lo, want) = taps(n_in as usize, from, long, n_out as usize, i as usize);
            let (lo, ours) = w.of(i);
            assert!(lo >= first && lo as usize + ours.len() <= end as usize);
            let sum: f32 = ours.iter().sum();
            assert!((sum - 1.0).abs() < 1e-4, "sample {i}: weights add up to {sum}");
            // The two may differ in a weight of zero at either end.
            for j in first..end {
                let k = j as i64 - lo as i64;
                let a = if k >= 0 && (k as usize) < ours.len() { ours[k as usize] as f64 } else { 0.0 };
                let k = j as i64 - want_lo as i64;
                let b = if k >= 0 && (k as usize) < want.len() { want[k as usize] } else { 0.0 };
                assert!((a - b).abs() < 2e-5, "{n_in} -> {n_out}, sample {i}, source sample {j}: {a} for {b}");
            }
        }
        // Part of the output reaches part of the source.
        let (a, b) = w.reach(n_out / 2, n_out);
        assert!(a >= first && b == end && (n_out < 2 || n_in < 100 || a > first));
    }
}

/// A shrink large enough that the kernel spans hundreds of source pixels,
/// against the reference.
#[test]
fn a_large_shrink_matches_the_slow_reference() {
    let mut worst = [(0, 99.0f64); 2];
    let cases = [
        (2560usize, 720usize, whole(2560, 720), 64usize, 18usize),              // 40x
        (1921, 1081, whole(1921, 1081), 37, 29),                                // 52x and 37x
        (2400, 300, whole(2400, 300), 20, 100),                                 // 120x in x, 3x in y
        (300, 1600, whole(300, 1600), 450, 50),                                 // larger in x, 32x in y
        (1921, 1081, Crop { x: 100.3, y: 50.7, w: 1700.4, h: 1000.2 }, 33, 21), // box between pixels
        (4096, 64, whole(4096, 64), 1, 1),
    ];
    for (sw, sh, crop, dw, dh) in cases {
        for (name, src) in [("scene", scene(sw, sh)), ("stars", stars(sw, sh))] {
            for linear in [false, true] {
                let want = if linear {
                    reference_linear(&src, sw, sh, crop, dw, dh)
                } else {
                    reference_srgb(&src, sw, sh, crop, dw, dh)
                };
                let one = run(&src, sw, sh, crop, dw, dh, &job(cpu::detected(), linear, (dw as u32, dh as u32)));
                for tile in [(0, 0), (7, 5)] {
                    let got = run(&src, sw, sh, crop, dw, dh, &job(cpu::detected(), linear, tile));
                    let (max, psnr) = compare(&got, &want);
                    assert!(max <= 1 && psnr >= 53.0,
                            "{name} linear {linear} {sw}x{sh} {crop:?} -> {dw}x{dh} tiles {tile:?}: max {max}, {psnr:.1} dB");
                    let w = &mut worst[linear as usize];
                    *w = (w.0.max(max), w.1.min(psnr));
                    let (max, _) = compare(&got, &one);
                    assert!(max <= 2, "{name} linear {linear} {sw}x{sh} -> {dw}x{dh} tiles {tile:?} against one tile: max {max}");
                }
            }
        }
    }
    eprintln!("large shrinks vs reference: worst max difference {} ({:.1} dB), linear light {} ({:.1} dB)",
              worst[0].0, worst[0].1, worst[1].0, worst[1].1);
}

/// A tile whose sums cannot be had ends the call with an error of its own;
/// before, the process was aborted. Nothing is read or written here: the
/// memory (more than a terabyte for one tile) is refused before the pixels
/// are touched.
#[test]
fn a_tile_too_big_for_memory_is_an_error() {
    let nowhere = std::ptr::NonNull::<u8>::dangling().as_ptr();
    let (sw, sh) = (400_000u32, 300_000u32);
    for linear in [false, true] {
        let src = Strided::<U8x3>::new(nowhere, sw as isize * 3, sw, sh);
        let (dw, dh) = (1u32, sh);
        let dst = Strided::<U8x3>::new(nowhere, dw as isize * 3, dw, dh);
        let j = Job { level: cpu::detected(), filter: 0, linear, threads: 1, tile: (dw, dh) };
        let result = resize(src, Crop { x: 0.0, y: 0.0, w: sw as f64, h: sh as f64 }, dst, &j, &quiet());
        assert!(matches!(result, Err(pool::Stop::NoMemory)), "linear {linear}: {result:?}");
        let fail: Fail = result.unwrap_err().into();
        assert_eq!(fail.code, crate::ERR_MEMORY);
    }
    // Windows that cannot be had, likewise.
    let kernel = filter_of(0).unwrap();
    assert!(matches!(Windows::new(&kernel, u32::MAX, 0.0, 4.0e9, u32::MAX), Err(NoMemory)));
}

/// Shrinks of up to 8x outside linear light are done in whole numbers with
/// AVX2, SSE4.1 or NEON (resize/int8.rs). They are within a level of the single-precision
/// path on what rings most (saturated stars on black, black holes in white,
/// noise), whatever the tiles, with boxes between pixels and odd windows;
/// everything else still goes the float way, bit for bit.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[test]
fn the_whole_number_path_agrees_with_the_float_path() {
    let best = cpu::detected();
    if best == Level::Sse2 && cfg!(target_arch = "x86_64") {
        eprintln!("no SSE4.1 here: the whole-number path is never taken");
        return;
    }
    let holes = |w, h| stars(w, h).iter().map(|v| 255 - v).collect::<Vec<u8>>();
    let int_job = |filter, tile| Job { level: best, filter, linear: false, threads: 4, tile };
    let float_job = |filter, linear| Job { level: Level::Sse2, filter, linear, threads: 4, tile: (0, 0) };
    // (Asked for by itself: on Arm no job of these goes that way.)
    let run_float = |src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize, j: &Job| {
        let kernel = filter_of(j.filter).unwrap();
        let (sx, sy) = (crop.w / dw as f64, crop.h / dh as f64);
        let (across, down) = (Windows::new(&kernel, sw as u32, crop.x, sx, dw as u32).unwrap(), Windows::new(&kernel, sh as u32, crop.y, sy, dh as u32).unwrap());
        let mut out = vec![0u8; dw * dh * 3];
        let s = Strided::<U8x3>::new(src.as_ptr() as *mut u8, sw as isize * 3, sw as u32, sh as u32);
        let d = Strided::<U8x3>::new(out.as_mut_ptr(), dw as isize * 3, dw as u32, dh as u32);
        own_rows(s, d, (0, dh as u32), &across, &down, wide_tile(sx, kernel.support), j, &quiet()).unwrap();
        out
    };
    let cases: Vec<(Vec<u8>, usize, usize, Crop, usize, usize)> = vec![
        (stars(300, 200), 300, 200, whole(300, 200), 100, 67),                                  // 3x
        (holes(300, 200), 300, 200, whole(300, 200), 41, 37),                                   // 7.3 x 5.4
        (stars(300, 200), 300, 200, Crop { x: 10.3, y: 7.7, w: 250.4, h: 170.1 }, 90, 64),      // box between pixels
        (holes(301, 199), 301, 199, whole(301, 199), 150, 99),                                  // odd windows
        (scene(320, 160), 320, 160, whole(320, 160), 40, 20),                                   // 8x exactly
        (stars(300, 200), 300, 200, whole(300, 200), 150, 100),                                 // half: many at a time
        (holes(301, 199), 301, 199, Crop { x: 3.0, y: 0.5, w: 290.0, h: 120.0 }, 145, 97),      // half, across only
        (stars(97, 61), 97, 61, whole(97, 61), 97, 61),                                        // same size: a copy
    ];
    let (mut worst, mut differ, mut samples) = (0, 0usize, 0usize);
    let mut all = crc32fast::Hasher::new();
    for (src, sw, sh, crop, dw, dh) in &cases {
        let (sx, sy) = (crop.w / *dw as f64, crop.h / *dh as f64);
        for filter in [0, 1, 2] {
            assert!(int8::takes(&int_job(filter, (0, 0)), true, sx, sy));
            let int = run(src, *sw, *sh, *crop, *dw, *dh, &int_job(filter, (0, 0)));
            let float = run_float(src, *sw, *sh, *crop, *dw, *dh, &float_job(filter, false));
            let (max, _) = compare(&int, &float);
            assert!(max <= 1, "filter {filter} {sw}x{sh} {crop:?} -> {dw}x{dh}: {max} levels from the float path");
            // (The same sums, sixteen at a time.)
            let narrow = Job { level: Level::Sse41, ..int_job(filter, (0, 0)) };
            assert!(run(src, *sw, *sh, *crop, *dw, *dh, &narrow) == int, "filter {filter} {sw}x{sh} {crop:?} -> {dw}x{dh}: SSE4.1 gives others");
            all.update(&int);
            worst = worst.max(max);
            differ += int.iter().zip(&float).filter(|(a, b)| a != b).count();
            samples += int.len();
            for tile in [(5, 4), (17, 9), (*dw as u32, *dh as u32), (1, 1)] {
                assert!(run(src, *sw, *sh, *crop, *dw, *dh, &int_job(filter, tile)) == int,
                        "filter {filter} {sw}x{sh} -> {dw}x{dh}: tiles {tile:?} change the result");
            }
            if (*sw, *sh) == (*dw, *dh) && filter != 2 {
                // (Mitchell blurs even at the same size; Lanczos and Catmull-Rom are 1 at 0 and 0 at 1, 2.)
                assert!(int == *src, "filter {filter}: a resize to the same size is a copy");
            }
        }
    }
    // (Found on x64 with AVX2: the same on every processor, so on Arm too.)
    assert_eq!(all.finalize(), 3_852_490_671);
    // Against exact numbers, not rounded: as near as the float path (0.289 is what rounding
    // to a level costs by itself), and never a fiftieth of a level further than that has to be.
    let src = stars(300, 200);
    let exact = std::cell::RefCell::new(Vec::new());
    let keep = |v: f64| {
        exact.borrow_mut().push(v.clamp(0.0, 255.0));
        v
    };
    reference(&src, 300, 200, whole(300, 200), 150, 100, &|v| v as f64, &keep);
    let exact = exact.into_inner();
    let off = |made: Vec<u8>| {
        assert_eq!(made.len(), exact.len());
        let by = made.iter().zip(&exact).map(|(a, b)| (*a as f64 - b).abs());
        by.fold((0f64, 0f64), |(most, sum), d| (most.max(d), sum + d * d / exact.len() as f64))
    };
    let half = whole(300, 200);
    let (int, float) = (off(run(&src, 300, 200, half, 150, 100, &int_job(0, (0, 0)))), off(run_float(&src, 300, 200, half, 150, 100, &float_job(0, false))));
    eprintln!("half size, from the exact number: at most {:.4}, rms {:.5} in whole numbers; {:.4}, {:.5} in single precision", int.0, int.1.sqrt(), float.0, float.1.sqrt());
    assert!(int.0 <= 0.52 && int.1.sqrt() <= float.1.sqrt() * 1.001);
    assert!(differ * 200 < samples, "{differ} of {samples} samples differ from the float path");
    // Enlargements, shrinks of more than 8x, linear light: the float path, bit for bit.
    let src = stars(200, 150);
    for (dw, dh, linear) in [(300, 225, false), (17, 150, false), (60, 45, true), (20, 15, false), (240, 100, false)] {
        let (sx, sy) = (200.0 / dw as f64, 150.0 / dh as f64);
        let j = Job { linear, ..int_job(0, (0, 0)) };
        assert!(!int8::takes(&j, true, sx, sy) || (!linear && sx <= 8.0 && sy <= 8.0 && sx >= 1.0 && sy >= 1.0));
        if int8::takes(&j, true, sx, sy) {
            continue;
        }
        assert!(run(&src, 200, 150, whole(200, 150), dw, dh, &j) == run_float(&src, 200, 150, whole(200, 150), dw, dh, &float_job(0, linear)),
                "{dw}x{dh} linear {linear}: not the float path");
    }
    assert!(!int8::takes(&int_job(3, (0, 0)), false, 2.0, 2.0), "a kernel that does not ring");
    eprintln!("whole numbers vs float: at most {worst} level, {differ} of {samples} samples differ");
}

/// P6-E1: a picture resized a few rows at a time, from only the rows that
/// `source_rows` names (the others hold noise), is the picture resized whole.
#[test]
fn a_few_rows_at_a_time_are_the_whole() {
    for level in cpu::available() {
        for (sw, sh, crop, dw, dh) in cases() {
            let src = scene(sw, sh);
            for linear in [false, true] {
                let j = job(level, linear, (0, 0));
                let want = run(&src, sw, sh, crop, dw, dh, &j);
                let mut got = vec![7u8; want.len()];
                for y0 in (0..dh as u32).step_by(5) {
                    let rows = (y0, (y0 + 5).min(dh as u32));
                    let (a, b) = source_rows(sh as u32, crop.y, crop.h, dh as u32, rows);
                    let mut some: Vec<u8> = src.iter().map(|v| !v).collect();
                    let there = a as usize * sw * 3..b as usize * sw * 3;
                    some[there.clone()].copy_from_slice(&src[there]);
                    let s = Strided::<U8x3>::new(some.as_ptr() as *mut u8, (sw * 3) as isize, sw as u32, sh as u32);
                    let d = Strided::<U8x3>::new(got.as_mut_ptr(), (dw * 3) as isize, dw as u32, dh as u32);
                    resize_rows(s, crop, d, rows, &j, &quiet()).expect("resize");
                    assert!(got[rows.1 as usize * dw * 3..].iter().all(|&v| v == 7), "a row below the ones asked for");
                }
                assert!(got == want, "{level:?} {sw}x{sh} {crop:?} -> {dw}x{dh} linear {linear}");
                // And with the weights worked out once.
                got.fill(7);
                let ready = Ready::lanczos((sw as u32, sh as u32), crop, (dw as u32, dh as u32), &j).unwrap();
                for y0 in (0..dh as u32).step_by(5) {
                    let rows = (y0, (y0 + 5).min(dh as u32));
                    assert_eq!(ready.source_rows(rows), source_rows(sh as u32, crop.y, crop.h, dh as u32, rows));
                    let s = Strided::<U8x3>::new(src.as_ptr() as *mut u8, (sw * 3) as isize, sw as u32, sh as u32);
                    let d = Strided::<U8x3>::new(got.as_mut_ptr(), (dw * 3) as isize, dw as u32, dh as u32);
                    ready.rows(s, d, rows, &j, &quiet()).expect("resize");
                }
                assert!(got == want, "{level:?} {sw}x{sh} {crop:?} -> {dw}x{dh} linear {linear}: ready");
            }
        }
    }
}

/// Nothing outside the pictures is read or written: they lie at the edge of memory that may
/// not be touched, before and after them. (And a row is a row, whatever is between the rows.)
#[test]
fn a_resize_stays_in_its_pictures() {
    for (sw, sh, dw, dh) in [(64usize, 40usize, 32usize, 20usize), (97, 33, 48, 16), (50, 50, 17, 23), (31, 9, 31, 9), (16, 16, 2, 2), (6, 6, 3, 3), (200, 12, 99, 5), (40, 30, 60, 50)] {
        let src = scene(sw, sh);
        for level in cpu::available() {
            for linear in [false, true] {
                let j = job(level, linear, (0, 0));
                let want = run(&src, sw, sh, whole(sw, sh), dw, dh, &j);
                for end in [true, false] {
                    let (from, mut to) = (Guarded::of(&src, end), Guarded::new(dw * dh * 3, end));
                    let s = Strided::<U8x3>::new(from.as_ptr() as *mut u8, (sw * 3) as isize, sw as u32, sh as u32);
                    let d = Strided::<U8x3>::new(to.as_mut_ptr(), (dw * 3) as isize, dw as u32, dh as u32);
                    resize(s, whole(sw, sh), d, &j, &quiet()).expect("resize");
                    assert!(to[..] == want[..], "{level:?} {sw}x{sh} -> {dw}x{dh} linear {linear}");
                }
            }
        }
    }
}
