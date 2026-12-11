//! Resize against a slow, plain reference (floating point, no tiles, no
//! SIMD), for every CPU level, shrinking and enlarging, with boxes that start
//! and end between pixels.

use super::*;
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
    let scale = cw / n_out as f64;
    let wide = scale.max(1.0);
    let centre = c0 + (i as f64 + 0.5) * scale;
    let lo = ((centre - 3.0 * wide).floor() as i64).clamp(0, n_in as i64 - 1) as usize;
    let hi = ((centre + 3.0 * wide).ceil() as i64).clamp(lo as i64 + 1, n_in as i64) as usize;
    let mut w: Vec<f64> = (lo..hi).map(|j| lanczos3((j as f64 + 0.5 - centre) / wide)).collect();
    let sum: f64 = w.iter().sum();
    for v in w.iter_mut() {
        *v /= sum;
    }
    (lo, w)
}

/// Separable Lanczos3 in f64 on values already mapped by `to` and mapped back by `from`.
fn reference(src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize, to: &dyn Fn(u8) -> f64,
             from: &dyn Fn(f64) -> f64) -> Vec<u8> {
    let mut mid = vec![0f64; sh * dw * 3];
    for x in 0..dw {
        let (lo, w) = taps(sw, crop.x, crop.w, dw, x);
        for y in 0..sh {
            for c in 0..3 {
                mid[(y * dw + x) * 3 + c] = w.iter().enumerate().map(|(k, w)| w * to(src[(y * sw + lo + k) * 3 + c])).sum();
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

fn reference_linear(src: &[u8], sw: usize, sh: usize, crop: Crop, dw: usize, dh: usize) -> Vec<u8> {
    let to = |v: u8| {
        let s = v as f64 / 255.0;
        if s <= 0.04045 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    let from = |l: f64| {
        let l = l.clamp(0.0, 1.0);
        255.0 * if l <= 0.0031308 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
    };
    reference(src, sw, sh, crop, dw, dh, &to, &from)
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

fn quiet() -> Hooks {
    Hooks { cancel: std::ptr::null(), progress: None, user: std::ptr::null_mut() }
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
            // Both passes of the 8-bit path round to whole levels, so a level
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
    // is, so that a stop request made while it runs comes in time. (That progress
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

    // The flag set from another thread a moment later.
    let flag = AtomicI32::new(0);
    let started = std::time::Instant::now();
    let code = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(1));
            flag.store(1, Ordering::SeqCst);
        });
        one_thread(flag.as_ptr(), None, std::ptr::null_mut(), &mut out)
    });
    assert_eq!(code, CANCELLED);
    assert!(started.elapsed().as_millis() < 5000);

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
