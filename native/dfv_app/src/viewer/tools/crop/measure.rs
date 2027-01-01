//! How fast it is, and what it leaves: measurements for the design note, each in a
//! process of its own (`cargo test --release -- --ignored --exact ... --nocapture`).
//! `DFV_MP`: the picture's megapixels, 18 or 100.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::super::panel::id;
use super::super::save::tests::{photo, tiff};
use super::tests::{Rig, NONE, SHIFT};
use super::*;
use crate::viewer::app_events::{key, moved, pressed, released};
use crate::viewer::app_start::pictures;
use crate::viewer::os::{Answer, Win};
use crate::viewer::steps;

fn ms(t: Duration) -> f64 {
    t.as_secs_f64() * 1e3
}

/// The median and the worst.
fn both(times: &[f64]) -> String {
    let mut times = times.to_vec();
    times.sort_by(f64::total_cmp);
    format!("{:.2} worst {:.2} ms (of {})", times[times.len() / 2], times[times.len() - 1], times.len())
}

/// A picture as large as `DFV_MP` says, in a window that fills a screen of 1920 x 1080
/// or 3840 x 2160. The tool is as the program makes it, not made yet.
fn open(test: &str, dpi: u32) -> Rig {
    let hundred = std::env::var("DFV_MP").is_ok_and(|v| v == "100");
    let (w, h) = if hundred { (12_000, 8400) } else { (5184, 3456) };
    let dir = pictures(&format!("crop-{test}"), &[]);
    std::fs::write(dir.join("1.tif"), tiff(w, h, 8, None, photo)).unwrap();
    let client = if dpi == 96 { (1920, 1017) } else { (3840, 2034) };
    Rig::plain(dir, "1.tif", client, dpi)
}

/// `act`, until the window shows what comes of it. (No timer's turn is waited for, and
/// not what comes after the paint. The null window's own copying isn't counted: what a
/// system needs in its place, `Paint::show` in os/win.rs, is measured nowhere here.)
fn drawn(win: Win, act: impl FnOnce()) -> f64 {
    let (own, began) = (win.seen(|s| s.showing), Instant::now());
    act();
    let still = || win.seen(|s| s.invalid.is_empty());
    let _ = still() || win.run(Duration::from_secs(30), still);
    ms(began.elapsed().saturating_sub(win.seen(|s| s.showing) - own))
}

/// From C to the window with the panel drawn, the first time and later; and from C to
/// the window without it.
#[test]
#[ignore = "a measurement"]
fn open_times() {
    for dpi in [96, 192] {
        let (mut first, mut opens, mut closes, mut sharps, mut later) = (vec![], vec![], vec![], vec![], vec![]);
        for _ in 0..3 {
            let rig = open("open-times", dpi);
            let win = rig.win();
            // `DFV_REST`: so many ms after the picture is there. (The program ends its loading.)
            let rest = std::env::var("DFV_REST").ok().and_then(|v| v.parse().ok());
            let _ = rest.map(|n| win.run(Duration::from_millis(n), || false));
            if std::env::var_os("DFV_AT_100").is_some() {
                // (Not fitted: what was under the panel is drawn before the first frame.)
                rig.key(Key::Char('1'), NONE);
            }
            for k in 0..12 {
                for (n, times) in [&mut opens, &mut closes].into_iter().enumerate() {
                    let t = Instant::now();
                    let took = drawn(win, || assert!(key(win, Key::Char('c'), NONE, false)));
                    // The panel is there; the picture is sharp when its rows are drawn.
                    let sharp = || rig.v.app(|a| a.drawn.iter().all(|d| d.load(Ordering::Relaxed))) && win.seen(|s| s.invalid.is_empty());
                    later.push(!sharp() as u32 as f64);
                    win.run(Duration::from_secs(30), sharp);
                    sharps.push(ms(t.elapsed()));
                    assert_eq!(rig.is_open(), n == 0);
                    if (k, n) == (0, 0) {
                        first.push(took);
                        // From now on with the crop on.
                        rig.click(id::CROP);
                    } else {
                        times.push(took);
                    }
                    win.run(Duration::from_millis(30), || false);
                }
            }
            rig.end();
        }
        let soft = later.iter().sum::<f64>();
        println!("OPEN {dpi} dpi: first {first:.1?} {}; again {}; closed {}; sharp {} ({soft} after the paint)", both(&first), both(&opens), both(&closes), both(&sharps));
    }
}

/// The box and the picture dragged with the panel open, 60 times a second: from the
/// move to the window drawn.
#[test]
#[ignore = "a measurement"]
fn drag_times() {
    for dpi in [96, 192] {
        let rig = open("drag-times", dpi);
        let win = rig.win();
        let drag = |from: (i32, i32)| {
            let mut times = vec![];
            pressed(win, from.0, from.1, true, NONE);
            for k in 0..240 {
                let way = (k as f64 / 9.0).sin();
                let (x, y) = (from.0 + (way * 200.0) as i32, from.1 + (way * 90.0) as i32);
                let t = Instant::now();
                times.push(drawn(win, || moved(win, x, y, true, NONE)));
                win.run(Duration::from_millis(16).saturating_sub(t.elapsed()), || false);
            }
            released(win, from.0, from.1, true, NONE);
            rig.quiet();
            both(&times)
        };
        rig.key(Key::Char('1'), NONE);
        let c = rig.v.app(|a| a.layout.canvas);
        let plain = drag((c.x + c.w / 2, c.y + c.h / 2));
        rig.c();
        let panel = drag((c.x + c.w / 4, c.y + c.h / 2));
        rig.click(id::CROP);
        // Small enough to be seen whole: 900 x 506 pixels.
        while rig.crop().unwrap()[2] > 900.0 {
            rig.wheel(rig.beside_the_box(), 120, SHIFT);
        }
        rig.key(Key::Char('1'), NONE);
        let (inside, corner) = (drag(rig.on_the_box((0.0, 0.0))), drag(rig.on_the_box((1.0, 1.0))));
        rig.put(id::ANGLE, "3.4");
        let turned = drag(rig.on_the_box((0.0, 0.0)));
        let picture = drag(rig.beside_the_box());
        println!("DRAG {dpi} dpi, at 1:1: the picture {plain}; with the panel {panel}; with a box too {picture}; the box {inside}; its corner {corner}; turned {turned}");
        rig.end();
    }
}

/// 50 times open and closed, with a preview and a save in between now and then: what
/// the process has of memory and threads after it, three times over, and that no file
/// stays. `DFV_ROUNDS`: `plain`, `preview` or `save` for each round's kind alone.
#[test]
#[ignore = "alone in its process"]
fn fifty_times() {
    let rig = open("fifty", 96);
    let only = std::env::var("DFV_ROUNDS").unwrap_or_default();
    let state = || (steps::memory().1 as f64 / (1 << 20) as f64, steps::threads_now().len());
    let round = |k: usize| {
        rig.c();
        if k == 0 {
            rig.click(id::CROP);
        }
        rig.key(Key::Char(']'), NONE);
        if only == "preview" || only.is_empty() && k % 10 == 3 {
            rig.click(id::PREVIEW);
            rig.until("the preview", |t| !t.previewer.state().busy);
            let window = rig.others()[0];
            window.close();
            rig.quiet();
            // (The null window's own record of it, with its pixels.)
            window.seen(|s| s.shown = None);
        }
        if only == "save" || only.is_empty() && k % 10 == 6 {
            rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
            rig.click(id::EXPORT_NOW);
            rig.wait();
            std::fs::remove_file(rig.dir.join("x.jpg")).unwrap();
        }
        rig.c();
        rig.agrees();
    };
    let before = state();
    let mut after = vec![];
    for k in 0..150 {
        round(k);
        if k % 50 == 49 {
            rig.win().run(Duration::from_millis(1500), || false);
            after.push(state());
        }
    }
    println!("FIFTY {only} private MB and threads: before {before:?}, after each 50 {after:?}");
    assert!(after[2].0 < after[0].0 + 8.0 && after[2].1 <= after[0].1 + 2, "{after:?}");
    rig.has(&[]);
    rig.end();
}
