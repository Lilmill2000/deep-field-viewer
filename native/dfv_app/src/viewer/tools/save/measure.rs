//! How fast it is: measurements for the design note, each in a process of its own
//! (`cargo test --release -- --ignored --exact ... --nocapture`). `DFV_FORMATS`
//! names the formats ("png,jxl"), `DFV_MP` the picture (18 or 100 megapixels);
//! `DFV_LOSSLESS`: without loss, where the format has both.

use std::ffi::OsString;
use std::time::{Duration, Instant};

use dfv_engine::Budget;

use super::super::model::offered;
use super::super::options::id;
use super::tests::{format, photo, program_with, tiff, Program};
use super::*;
use crate::viewer::app_events::{moved, pressed, released, wheel};
use crate::viewer::os::null::cycles;
use crate::viewer::os::{Event, Key, Mods};

const NONE: Mods = Mods { shift: false, ctrl: false };

fn megapixels() -> u32 {
    std::env::var("DFV_MP").ok().and_then(|v| v.parse().ok()).unwrap_or(18)
}

fn open(test: &str) -> Program {
    let (w, h) = if megapixels() == 18 { (5184, 3456) } else { (12_000, 8400) };
    program_with(test, tiff(w, h, 8, None, photo))
}

fn formats() -> Vec<&'static SaveFormat> {
    let wanted = std::env::var("DFV_FORMATS").unwrap_or_default();
    offered().into_iter().filter(|f| wanted.is_empty() || wanted.split(',').any(|k| k == f.key)).collect()
}

fn ms(t: Duration) -> f64 {
    t.as_secs_f64() * 1e3
}

/// Cycles of the time-stamp counter in a millisecond.
fn per_ms() -> f64 {
    let (t, c) = (Instant::now(), cycles());
    while t.elapsed() < Duration::from_millis(100) {
        std::hint::spin_loop();
    }
    ((cycles() - c) as f64 / ms(t.elapsed())).max(1.0)
}

/// The median and the worst.
fn both(times: &mut [Duration]) -> String {
    times.sort();
    let Some(worst) = times.last() else { return "none".into() };
    format!("{:.2} worst {:.2} ms (of {})", ms(times[times.len() / 2]), ms(*worst), times.len())
}

/// From the cancel to the end that is told, at moments all through a save.
#[test]
#[ignore = "a measurement"]
fn cancel_times() {
    let p = open("cancel-times");
    for f in formats() {
        let (mut times, mut done) = (Vec::new(), 0);
        if std::env::var_os("DFV_LOSSLESS").is_some() {
            p.s.borrow_mut().model.keep_quality(f, f.quality.max(1), true);
        }
        let name = format!("x{}", f.ext);
        let mut whole = Duration::ZERO;
        for _ in 0..2 {
            p.export("x", f.key);
            let began = Instant::now();
            p.wait();
            whole = began.elapsed();
            let _ = std::fs::remove_file(p.path(&name));
        }
        for k in 0..9 {
            p.export("x", f.key);
            let began = Instant::now();
            p.win().run(whole.mul_f64(0.02 + k as f64 * 0.115), || !p.saving() || began.elapsed() >= whole.mul_f64(0.02 + k as f64 * 0.115));
            if p.saving() {
                let t = Instant::now();
                p.escape();
                p.until("the end", |s| !s.saver.busy());
                if p.line() == words::CANCELLED {
                    times.push(t.elapsed());
                    continue;
                }
            }
            done += 1;
            p.wait();
            let _ = std::fs::remove_file(p.path(&name));
        }
        println!("CANCEL {} {} MP: median {}, {done} were done first; whole {:.0} ms", f.key, megapixels(), both(&mut times), ms(whole));
    }
    p.end();
}

/// What the window's thread is busy with while a file is saved: each thing it
/// does, and with the picture dragged and zoomed meanwhile how long until that is
/// drawn, beside the same with no save.
#[test]
#[ignore = "a measurement"]
fn window_times() {
    let p = open("window-times");
    let win = p.win();
    let per_ms = (0..5).map(|_| per_ms()).fold(1.0, f64::max);
    let took = || win.seen(|s| s.took.replace(Vec::new())).unwrap_or_default();
    // Somebody drags the picture at 1:1, 60 times a second, and turns the wheel.
    let drag = |busy: &dyn Fn() -> bool| {
        let mut all = Vec::new();
        assert!(crate::viewer::app_events::key(win, Key::Char('1'), NONE, false));
        p.quiet();
        pressed(win, 450, 300, true, NONE);
        let mut k = 0;
        while busy() && k < 400 {
            let t = Instant::now();
            let way = (k as f64 / 9.0).sin();
            moved(win, 450 + (way * 200.0) as i32, 300 + (way * 90.0) as i32, true, NONE);
            if k % 20 == 19 {
                wheel(win, 450, 300, if k % 40 == 19 { 120 } else { -120 }, NONE);
            }
            win.run(Duration::from_secs(5), || win.seen(|s| s.invalid.is_empty()));
            all.push(t.elapsed());
            win.run(Duration::from_millis(16).saturating_sub(t.elapsed()), || false);
            k += 1;
        }
        released(win, 450, 300, true, NONE);
        all
    };
    drag(&|| true);
    println!("WINDOW no save, dragged: {}", both(&mut drag(&|| true)));
    for f in formats() {
        let gone = || std::fs::remove_file(p.path(&format!("x{}", f.ext))).unwrap();
        took();
        p.export("x", f.key);
        p.wait();
        gone();
        let (mut alone, own): (Vec<_>, Vec<u64>) = took().into_iter().unzip();
        let own = own.into_iter().max().unwrap_or(0) as f64 / per_ms;
        p.export("x", f.key);
        let mut dragged = drag(&|| p.saving());
        p.wait();
        gone();
        let longest = p.s.borrow().longest();
        println!("WINDOW {}: each thing {}, of its own work {own:.2} at most; dragged {}; the saver's own at most {:.3} ms", f.key, both(&mut alone), both(&mut dragged), ms(longest));
    }
    p.end();
}

/// From the click on "Save as" to the question where to, from its answer to the
/// options drawn, from their button to the save under way.
#[test]
#[ignore = "a measurement"]
fn click_times() {
    let p = open("click-times");
    let mut times = [const { Vec::new() }; 3];
    for _ in 0..15 {
        // (The null window's dialog answers at once: what is measured is all before
        // and after it.)
        let t = Instant::now();
        p.key('s');
        times[0].push(t.elapsed());
        p.answer(p.file("x.jpg", "jpeg"));
        let t = Instant::now();
        p.key('s');
        let win = p.dialog().unwrap().borrow().window();
        assert!(win.run(Duration::from_secs(5), || win.seen(|s| s.shown.is_some())));
        times[1].push(t.elapsed());
        let t = Instant::now();
        win.hear(Event::Key { key: Key::Enter, mods: NONE, repeat: false });
        p.until("it is saved", |s| matches!(s.saver.step, Step::Saves(..)));
        times[2].push(t.elapsed());
        p.escape();
        p.wait();
    }
    let _ = id::SAVE;
    for (what, t) in ["to the file dialog", "to the options", "to the save"].into_iter().zip(&mut times) {
        println!("CLICK {what}: first {:.2}, median {}", ms(t[0]), both(t));
    }
    p.end();
}

thread_local! {
    static JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
}

/// `Saving::start`, and the job is kept.
fn kept(win: Win, job: Job, room: Option<Room>) -> Option<Saving> {
    JOB.set(Some(job.clone()));
    Saving::start(win, job, room)
}

/// The same save from the window and by `dfv_app convert`: `DFV_WAY` is "window"
/// (from the key to the end that is told), "thread" (the window's save alone, as the
/// engine times it; then with all around it on the save's thread) or "convert"
/// (as the engine times it, with the picture loaded).
#[test]
#[ignore = "a measurement"]
fn save_times() {
    let p = open("save-times");
    let way = std::env::var("DFV_WAY").unwrap_or_default();
    p.s.borrow_mut().saver.begin = kept;
    for f in formats() {
        let name = format!("x{}", f.ext);
        let (mut times, mut around) = (Vec::new(), Vec::new());
        for _ in 0..3 {
            if way != "convert" {
                p.s.borrow_mut().model.format = format(f.key);
                p.answer(Answer::File { path: p.path(&name), filter: 0 });
                let t = Instant::now();
                p.key('e');
                p.until("the save's end", |s| !s.saver.busy());
                times.push(t.elapsed());
                p.wait();
                assert!(p.state().result, "{}", p.line());
            }
            if way == "thread" {
                std::fs::remove_file(p.path(&name)).unwrap();
                let t = Instant::now();
                let saving = Saving::start(p.win(), JOB.take().unwrap(), Some(sys::disk_left)).unwrap();
                let end = loop {
                    match saving.end() {
                        Some(end) => break end,
                        None => std::thread::sleep(Duration::from_micros(200)),
                    }
                };
                around.push(t.elapsed());
                let End::Saved(saved) = end else { panic!("{end:?}") };
                *times.last_mut().unwrap() = Duration::from_secs_f64(saved.seconds);
                p.quiet();
            }
            if way == "convert" {
                let args = ["convert".into(), p.path("a.tif").into(), p.path(&name).into(), "--format".into(), f.key.into(), "--test-no-overlap".into()];
                let args: Vec<OsString> = args.into();
                let Ok(crate::args::Command::Convert(c)) = crate::args::parse(args) else { panic!() };
                let done = crate::cmd_convert::convert(&c, Budget::now(), None, None, None, &mut crate::trace::Trace::unread());
                times.push(Duration::from_secs_f64(done.saved.unwrap_or_else(|| panic!("{}", done.said)).seconds));
            }
            std::fs::remove_file(p.path(&name)).unwrap();
        }
        for (way, times) in [(&*way, times), ("around", around)] {
            if !times.is_empty() {
                println!("SAVE {way} {} {}", f.key, times.iter().map(|t| format!("{:.1}", ms(*t))).collect::<Vec<_>>().join(" "));
            }
        }
    }
    p.end();
}
