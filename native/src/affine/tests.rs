//! The bicubic affine: exact where it must be (whole-pixel moves), known
//! points land where the matrix says, and the SSE4.1 loop gives the same
//! bytes as the plain one.

use super::*;
use crate::{CANCELLED, ERR_ARGS};
use std::sync::atomic::Ordering;

fn noise(w: usize, h: usize, seed: u32) -> Vec<u8> {
    let mut s = seed;
    (0..w * h * 3)
        .map(|_| {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 24) as u8
        })
        .collect()
}

fn quiet() -> Hooks<'static> {
    Hooks { cancel: std::ptr::null(), progress: None, user: std::ptr::null_mut(), told: None }
}

fn run(level: Level, src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize, m: [f64; 6], black_outside: bool) -> Vec<u8> {
    let mut out = vec![0x5Au8; dw * dh * 3];
    let job = Job {
        src: Strided::new(src.as_ptr() as *mut u8, (sw * 3) as isize, sw as u32, sh as u32),
        dst: Strided::new(out.as_mut_ptr(), (dw * 3) as isize, dw as u32, dh as u32),
        m,
        black_outside,
    };
    affine(level, &job, 4, &quiet()).expect("affine");
    out
}

/// Output index -> source index for a turn of `degrees` (clockwise on
/// screen) about (cx, cy) in the source, scaled by `zoom`, with the centre
/// landing on the middle of a dw x dh output.
fn turn(degrees: f64, zoom: f64, cx: f64, cy: f64, dw: usize, dh: usize) -> [f64; 6] {
    let (s, c) = degrees.to_radians().sin_cos();
    let (ox, oy) = (dw as f64 / 2.0 - 0.5, dh as f64 / 2.0 - 0.5);
    let (a, b, d, e) = (c / zoom, -s / zoom, s / zoom, c / zoom);
    [a, b, cx - a * ox - b * oy, d, e, cy - d * ox - e * oy]
}

#[test]
fn whole_pixel_moves_are_exact_copies() {
    let (w, h) = (40usize, 30usize);
    let src = noise(w, h, 1);
    for level in cpu::available() {
        // The identity.
        assert!(run(level, &src, w, h, w, h, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0], false) == src, "{level:?}: identity");
        // Moved by whole pixels: a copy where the source has pixels, its edge repeated elsewhere.
        let (dx, dy) = (7i64, -4i64);
        let out = run(level, &src, w, h, w, h, [1.0, 0.0, dx as f64, 0.0, 1.0, dy as f64], false);
        for y in 0..h as i64 {
            for x in 0..w as i64 {
                let (sx, sy) = ((x + dx).clamp(0, w as i64 - 1) as usize, (y + dy).clamp(0, h as i64 - 1) as usize);
                assert_eq!(out[(y as usize * w + x as usize) * 3..][..3], src[(sy * w + sx) * 3..][..3], "{level:?} at {x},{y}");
            }
        }
        // Quarter and half turns, and a mirror: every source pixel, moved.
        let last = (w - 1) as f64;
        let down = (h - 1) as f64;
        let out = run(level, &src, w, h, h, w, [0.0, 1.0, 0.0, -1.0, 0.0, down], false); // 90 degrees
        for y in 0..w {
            for x in 0..h {
                assert_eq!(out[(y * h + x) * 3..][..3], src[((h - 1 - x) * w + y) * 3..][..3], "{level:?} quarter turn at {x},{y}");
            }
        }
        let out = run(level, &src, w, h, w, h, [-1.0, 0.0, last, 0.0, -1.0, down], false); // 180 degrees
        for y in 0..h {
            for x in 0..w {
                assert_eq!(out[(y * w + x) * 3..][..3], src[((h - 1 - y) * w + (w - 1 - x)) * 3..][..3], "{level:?} half turn at {x},{y}");
            }
        }
    }
}

/// Points whose place is known: soft blobs in the source, found again in the
/// output by their centre of light, must sit where the matrix puts them.
#[test]
fn known_points_land_where_the_matrix_says() {
    let (sw, sh) = (220usize, 170usize);
    let blobs = [(60.3, 50.8), (150.6, 45.2), (110.0, 85.0), (70.9, 120.4), (160.25, 118.75)];
    let sigma = 2.2f64;
    let mut src = vec![30u8; sw * sh * 3];
    for y in 0..sh {
        for x in 0..sw {
            let mut v = 30.0;
            for (bx, by) in blobs {
                let d2 = (x as f64 - bx).powi(2) + (y as f64 - by).powi(2);
                v += 200.0 * (-d2 / (2.0 * sigma * sigma)).exp();
            }
            src[(y * sw + x) * 3..][..3].fill(v.round().min(255.0) as u8);
        }
    }
    let (dw, dh) = (260usize, 240usize);
    let mut worst = 0f64;
    for level in cpu::available() {
        for degrees in [0.0, 7.3, 30.0, 90.0, -90.0, 180.0, -143.21] {
            for zoom in [1.0, 1.37] {
                let m = turn(degrees, zoom, 110.4, 84.7, dw, dh);
                let out = run(level, &src, sw, sh, dw, dh, m, true);
                // The inverse map: source index -> output index.
                let det = m[0] * m[4] - m[1] * m[3];
                for (bx, by) in blobs {
                    let (u, v) = (bx - m[2], by - m[5]);
                    let want_x = (m[4] * u - m[1] * v) / det;
                    let want_y = (-m[3] * u + m[0] * v) / det;
                    let reach = (4.0 * sigma * zoom).ceil() as i64;
                    let (mut sum, mut mx, mut my) = (0f64, 0f64, 0f64);
                    for y in (want_y.round() as i64 - reach).max(0)..(want_y.round() as i64 + reach + 1).min(dh as i64) {
                        for x in (want_x.round() as i64 - reach).max(0)..(want_x.round() as i64 + reach + 1).min(dw as i64) {
                            let v = out[(y as usize * dw + x as usize) * 3] as f64 - 30.0;
                            sum += v;
                            mx += v * x as f64;
                            my += v * y as f64;
                        }
                    }
                    assert!(sum > 500.0, "{level:?} {degrees} deg x{zoom}: the blob at {bx},{by} is missing");
                    let (ex, ey) = (mx / sum - want_x, my / sum - want_y);
                    assert!(ex.abs() < 0.02 && ey.abs() < 0.02,
                            "{level:?} {degrees} deg x{zoom}: the blob at {bx},{by} is off by {ex:.4}, {ey:.4} px");
                    worst = worst.max(ex.abs()).max(ey.abs());
                }
            }
        }
    }
    eprintln!("affine, placement of known points: worst error {worst:.4} px");
}

/// The two loops do the same arithmetic, so they give the same bytes:
/// inside, along the edges, and far outside the source.
#[test]
fn the_sse41_loop_matches_the_plain_loop() {
    let (sw, sh) = (61usize, 47usize);
    let src = noise(sw, sh, 9);
    let mut s = 5u32;
    let mut rnd = move || {
        s = s.wrapping_mul(1664525).wrapping_add(1013904223);
        (s >> 8) as f64 / 16777216.0
    };
    for case in 0..60 {
        let (dw, dh) = (20 + case % 50, 15 + (case * 7) % 40);
        let m = match case % 4 {
            0 => turn(rnd() * 360.0, 0.7 + rnd() * 2.0, rnd() * sw as f64, rnd() * sh as f64, dw, dh),
            1 => [1.0, 0.0, rnd() * 8.0 - 4.0, 0.0, 1.0, rnd() * 8.0 - 4.0],
            2 => [rnd() * 3.0 - 1.5, rnd() - 0.5, rnd() * 200.0 - 100.0, rnd() - 0.5, rnd() * 3.0 - 1.5, rnd() * 200.0 - 100.0],
            _ => [0.31, 0.02, -3.0 + rnd(), -0.02, 0.29, -2.5 + rnd()],
        };
        for black in [false, true] {
            let plain = run(Level::Sse2, &src, sw, sh, dw, dh, m, black);
            for level in cpu::available() {
                assert!(run(level, &src, sw, sh, dw, dh, m, black) == plain, "case {case} {m:?} black {black}: {level:?} differs");
            }
        }
    }
}

#[test]
fn outside_the_source_is_black_or_edge_colour() {
    let (w, h) = (10usize, 8usize);
    let src = vec![200u8; w * h * 3];
    for level in cpu::available() {
        // The output looks at a field three times the source's size, with the source in the middle.
        let m = [1.0, 0.0, -(w as f64), 0.0, 1.0, -(h as f64)];
        let edge = run(level, &src, w, h, 3 * w, 3 * h, m, false);
        assert!(edge.iter().all(|&v| v == 200), "{level:?}: the edge colour repeats outwards");
        let black = run(level, &src, w, h, 3 * w, 3 * h, m, true);
        for y in 0..3 * h {
            for x in 0..3 * w {
                let inside = (w..2 * w).contains(&x) && (h..2 * h).contains(&y);
                assert_eq!(black[(y * 3 * w + x) * 3], if inside { 200 } else { 0 }, "{level:?} at {x},{y}");
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn ffi(src: *const u8, sp: isize, sw: i32, sh: i32, dst: *mut u8, dp: isize, dw: i32, dh: i32, m: *const f64, flags: u32,
              cancel: *const i32, progress: Option<Progress>, user: *mut c_void) -> i32 {
    dfv_affine_rgb8(src, sp, sw, sh, dst, dp, dw, dh, m, flags, 3, cancel, progress, user)
}

#[test]
fn rows_may_be_spread_out_and_nothing_else_is_touched() {
    let _steady = cpu::LIMIT_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let (sw, sh, dw, dh) = (50usize, 40usize, 45usize, 33usize);
    let src = noise(sw, sh, 3);
    let (sp, dp) = (sw * 3 + 6, dw * 3 + 10);
    let mut spread = vec![0x11u8; sp * sh];
    for y in 0..sh {
        spread[y * sp..y * sp + sw * 3].copy_from_slice(&src[y * sw * 3..(y + 1) * sw * 3]);
    }
    let m = turn(21.0, 1.1, 25.0, 20.0, dw, dh);
    let want = run(cpu::detected(), &src, sw, sh, dw, dh, m, true);
    let mut out = vec![0x77u8; dp * dh];
    let code = unsafe {
        ffi(spread.as_ptr(), sp as isize, sw as i32, sh as i32, out.as_mut_ptr(), dp as isize, dw as i32, dh as i32, m.as_ptr(),
            FLAG_BLACK_OUTSIDE, std::ptr::null(), None, std::ptr::null_mut())
    };
    assert_eq!(code, OK);
    for y in 0..dh {
        assert!(out[y * dp..y * dp + dw * 3] == want[y * dw * 3..(y + 1) * dw * 3], "row {y}");
        assert!(out[y * dp + dw * 3..(y + 1) * dp].iter().all(|&v| v == 0x77), "wrote past the end of row {y}");
    }
}

#[test]
fn affine_refuses_impossible_arguments() {
    let src = noise(20, 10, 1);
    let mut out = vec![0u8; 8 * 4 * 3];
    let (s, d) = (src.as_ptr(), out.as_mut_ptr());
    let id = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let null = std::ptr::null_mut();
    let call = |s: *const u8, sp: isize, sw: i32, sh: i32, d: *mut u8, dp: isize, dw: i32, dh: i32, m: *const f64, flags: u32| unsafe {
        ffi(s, sp, sw, sh, d, dp, dw, dh, m, flags, std::ptr::null(), None, null)
    };
    assert_eq!(call(s, 60, 20, 10, d, 24, 8, 4, id.as_ptr(), 0), OK);
    assert_eq!(call(std::ptr::null(), 60, 20, 10, d, 24, 8, 4, id.as_ptr(), 0), ERR_ARGS);
    assert_eq!(call(s, 60, 20, 10, std::ptr::null_mut(), 24, 8, 4, id.as_ptr(), 0), ERR_ARGS);
    assert_eq!(call(s, 60, 20, 10, d, 24, 8, 4, std::ptr::null(), 0), ERR_ARGS);
    assert_eq!(call(s, 60, 0, 10, d, 24, 8, 4, id.as_ptr(), 0), ERR_ARGS);
    assert_eq!(call(s, 60, 20, -10, d, 24, 8, 4, id.as_ptr(), 0), ERR_ARGS);
    assert_eq!(call(s, 59, 20, 10, d, 24, 8, 4, id.as_ptr(), 0), ERR_ARGS);
    assert_eq!(call(s, 60, 20, 10, d, 23, 8, 4, id.as_ptr(), 0), ERR_ARGS);
    assert_eq!(call(s, 60, 20, 10, d, 24, 0, 4, id.as_ptr(), 0), ERR_ARGS);
    assert_eq!(call(s, isize::MAX / 2, 20, 10, d, 24, 8, 4, id.as_ptr(), 0), ERR_ARGS);
    assert_eq!(call(s, 60, 20, 10, d, 24, 8, 4, id.as_ptr(), 1), ERR_ARGS); // no such flag
    for bad in [
        [f64::NAN, 0.0, 0.0, 0.0, 1.0, 0.0],
        [1.0, 0.0, f64::INFINITY, 0.0, 1.0, 0.0],
        [1.0, 0.0, 0.0, 0.0, 1.0, f64::NEG_INFINITY],
        [1.0, 0.0, 0.0, 0.0, 1.0, 2.0e9],
        [1.0e9, 0.0, 0.0, 0.0, 1.0, 0.0],
        [1.0, 0.0, 0.0, f64::NAN, 1.0, 0.0],
    ] {
        assert_eq!(call(s, 60, 20, 10, d, 24, 8, 4, bad.as_ptr(), 0), ERR_ARGS, "{bad:?}");
    }
    // Far away but in range: all edge colour or all black, no crash.
    let far = [1.0, 0.0, 9.0e8, 0.0, 1.0, -9.0e8];
    assert_eq!(call(s, 60, 20, 10, d, 24, 8, 4, far.as_ptr(), 0), OK);
    assert_eq!(call(s, 60, 20, 10, d, 24, 8, 4, far.as_ptr(), 2), OK);
    assert!(out.iter().all(|&v| v == 0));
}

unsafe extern "C" fn record(user: *mut c_void, percent: f64) -> i32 {
    (*(user as *mut Vec<f64>)).push(percent);
    0
}

#[test]
fn affine_reports_progress_and_can_be_cancelled() {
    // Big enough to outlast several ticks on one thread on the fastest PC there
    // is, so that a stop request made while it runs comes in time. (That progress
    // is reported along the way is checked without a stopwatch in pool.rs.)
    let (sw, sh, dw, dh) = (400usize, 300usize, 9000usize, 7000usize);
    let src = noise(sw, sh, 4);
    let mut out = vec![0u8; dw * dh * 3];
    let m = turn(33.0, 12.0, 200.0, 150.0, dw, dh);
    let one_thread = |cancel: *const i32, progress: Option<Progress>, user: *mut c_void, out: &mut [u8]| unsafe {
        dfv_affine_rgb8(src.as_ptr(), (sw * 3) as isize, sw as i32, sh as i32, out.as_mut_ptr(), (dw * 3) as isize, dw as i32,
                        dh as i32, m.as_ptr(), 2, 1, cancel, progress, user)
    };
    let mut seen: Vec<f64> = Vec::new();
    assert_eq!(one_thread(std::ptr::null(), Some(record), &mut seen as *mut _ as *mut c_void, &mut out), OK);
    assert!(seen.windows(2).all(|p| p[0] <= p[1]), "{seen:?}");
    assert_eq!(*seen.last().unwrap(), 100.0);
    assert_eq!(seen[0], 0.0);

    let flag = AtomicI32::new(1);
    assert_eq!(one_thread(flag.as_ptr(), None, std::ptr::null_mut(), &mut out), CANCELLED);
    // The flag set from another thread once the call has begun: its first report
    // waits for that. (As in resize's test.)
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
        let code = std::thread::scope(|s| {
            s.spawn(|| {
                while both[0].load(Ordering::SeqCst) == 0 {
                    std::thread::yield_now();
                }
                both[1].store(1, Ordering::SeqCst);
            });
            one_thread(both[1].as_ptr(), Some(begun), &both as *const _ as *mut c_void, &mut out)
        });
        if code == CANCELLED { Ok(()) } else { Err(crate::tries::raced(format!("code {code}"))) }
    });
}
