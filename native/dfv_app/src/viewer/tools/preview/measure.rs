//! How fast it is: measurements for the design note, each in a process of its own
//! (`cargo test --release -- --ignored --exact ... --nocapture`). `DFV_FORMATS`
//! names the formats ("png,jxl"), `DFV_PICTURES` real pictures with a ";" between
//! them, in place of a drawn one of 24 megapixels; `DFV_LOSSLESS`: without loss,
//! where the format has both.

use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dfv_engine::export;
use dfv_engine::{Budget, Frame, Store};

use super::super::model::offered;
use super::tests::{format, photo, png, program_of, program_with, read, Folder, Program};
use super::make::page_of;
use super::window::id;
use super::*;
use crate::viewer::os::null::cycles;
use crate::viewer::os::{Event, Key, Mods, Pointer, Second};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::tests::write_png;

const NONE: Mods = Mods { shift: false, ctrl: false };

fn pictures() -> Vec<PathBuf> {
    std::env::var("DFV_PICTURES").unwrap_or_default().split(';').filter(|p| !p.is_empty()).map(PathBuf::from).collect()
}

/// The viewer with the first of the pictures, or the drawn one.
fn open(test: &str) -> Program {
    match pictures().first() {
        None => program_with(test, png(6000, 4000, None, photo), Host::new),
        Some(at) => {
            let dir = Folder::new(test);
            let name = at.file_name().unwrap().to_string_lossy().into_owned();
            std::fs::copy(at, dir.0.join(&name)).unwrap();
            program_of(dir, &name, Host::new)
        }
    }
}

fn formats() -> Vec<&'static SaveFormat> {
    let wanted = std::env::var("DFV_FORMATS").unwrap_or_default();
    offered().into_iter().filter(|f| wanted.is_empty() || wanted.split(',').any(|k| k == f.key)).collect()
}

fn choose(p: &Program, f: &'static SaveFormat) {
    set(&mut p.s.borrow_mut().model, f);
}

fn set(model: &mut Model, f: &'static SaveFormat) {
    model.format = f;
    if std::env::var_os("DFV_LOSSLESS").is_some() && f.lossless {
        model.keep_quality(f, f.quality.max(1), true);
    }
}

fn ms(t: Duration) -> f64 {
    t.as_secs_f64() * 1e3
}

/// Cycles of the time-stamp counter in a millisecond.
fn per_ms() -> f64 {
    let once = || {
        let (t, c) = (Instant::now(), cycles());
        while t.elapsed() < Duration::from_millis(50) {
            std::hint::spin_loop();
        }
        (cycles() - c) as f64 / ms(t.elapsed())
    };
    (0..5).map(|_| once()).fold(1.0, f64::max)
}

fn middle(times: &mut [f64]) -> f64 {
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

/// From the key to the window with both views drawn, and to the next preview drawn
/// in it; beside what the writer and the reader take for the same pixels by
/// themselves; and the longest that the window's thread was busy meanwhile.
#[test]
#[ignore = "a measurement"]
fn window_times() {
    let p = open("window-times");
    let per_ms = per_ms();
    p.win().seen(|s| s.took = Some(Vec::new()));
    for f in formats() {
        choose(&p, f);
        let (mut first, mut again, mut alone, mut encodes, mut busy, mut works) = (vec![], vec![], vec![], vec![], vec![], vec![]);
        for _ in 0..5 {
            // By themselves: the piece's pixels are in memory.
            p.preview();
            let piece = p.path("piece.png");
            {
                let window = p.window().unwrap();
                let window = window.borrow();
                let ((w, h), rgb) = (window.look.size, &window.look.views[0].pixels.rgb);
                let mut out = std::io::BufWriter::new(std::fs::File::create(&piece).unwrap());
                dfv_core::api::png_write(&mut out, rgb, w as usize * 3, w, h, None, 96.0, 5, 0, 1, 0, 8, &AtomicI32::new(0)).unwrap();
            }
            p.second().close();
            p.quiet();
            let (encoded, read) = by_themselves(&p, &piece, f);
            alone.push(encoded + read);
            encodes.push(encoded);
            std::fs::remove_file(&piece).unwrap();

            p.win().seen(|s| s.took = Some(Vec::new()));
            for times in [&mut first, &mut again] {
                let t = Instant::now();
                p.key('p');
                assert!(p.win().run(Duration::from_secs(120), || !p.busy()));
                // (Its window is made, and drawn.)
                p.quiet();
                times.push(ms(t.elapsed()));
                assert!(p.second().seen(|s| s.paints) > 0);
            }
            let took = p.win().seen(|s| s.took.replace(Vec::new())).unwrap();
            busy.push(took.iter().map(|t| ms(t.0)).fold(0.0, f64::max));
            works.push(took.iter().map(|t| t.1 as f64 / per_ms).fold(0.0, f64::max));
            p.second().close();
            p.quiet();
        }
        let (first, again, alone) = (middle(&mut first), middle(&mut again), middle(&mut alone));
        let longest = ms(p.s.borrow().longest);
        println!(
            "TIMES {:5} alone {alone:7.1} ms ({:.1} the writer); the window up after {first:7.1} ({:.2}x), the next preview in it after {again:7.1} ({:.2}x); \
             its thread busy at most {:.2} ms, {:.2} of its own work; the tool's own calls {longest:.2}",
            f.key,
            middle(&mut encodes),
            first / alone,
            again / alone,
            middle(&mut busy),
            middle(&mut works),
        );
    }
    p.end();
}

/// What the export of a picture in memory takes, and the reading of its file.
fn by_themselves(p: &Program, piece: &Path, f: &'static SaveFormat) -> (f64, f64) {
    let (mut store, mut frame) = p.v().app(|a| a.picture.as_ref().map(|p| (p.store.clone(), p.frame.clone()))).unwrap();
    // (An icon is made of all of the picture.)
    if !matches!(f.key, "ico" | "cur" | "icns") {
        store = Arc::new(Store::open(piece, Budget::now()).unwrap());
        frame = Arc::new(Frame::new(store.header().width, store.header().height).unwrap());
        store.clone().start(frame.clone()).join().unwrap();
    }
    let out = p.path(&format!("alone{}", f.ext));
    let model = p.s.borrow().model.clone();
    let req = request(&model, None, &model.export(None, (store.header().width, store.header().height)).unwrap());
    let t = Instant::now();
    let saved = export::export(&store, &frame, &req, &out, &AtomicI32::new(0)).unwrap();
    let encoded = saved.phases.encode_ms.unwrap_or(ms(t.elapsed()));
    let t = Instant::now();
    read(&if f.key == "pdf" { page_of(&p.dir.0, &out, 1, (saved.width, saved.height)).unwrap() } else { out.clone() });
    let read = ms(t.elapsed());
    std::fs::remove_file(&out).unwrap();
    (encoded, read)
}

/// A switch by the Space key, a step of a drag and a notch of the wheel, each until
/// it is drawn, in windows as large as a screen of 1920 x 1080 and one of 4K.
/// (Into the window's buffer: what the system does with that is not this window's,
/// and a null window makes a copy of it.)
#[test]
#[ignore = "a measurement"]
fn drawing_times() {
    let p = open("drawing-times");
    choose(&p, format("jpeg"));
    p.preview();
    let win = p.second();
    let window = p.window().unwrap();
    let buffer = RefCell::new(None::<BackBuffer>);
    let drawn = |what: Event| {
        let mut buffer = buffer.borrow_mut();
        let (w, h) = win.client();
        let all = Rect { x: 0, y: 0, w, h };
        let new = buffer.as_ref().is_none_or(|b| (b.w, b.h) != (w, h));
        let buf = if new { buffer.insert(BackBuffer::new(w, h).unwrap()) } else { buffer.as_mut().unwrap() };
        if new {
            window.borrow_mut().draw(buf, all);
        }
        let t = Instant::now();
        win.hear(what);
        let parts = win.seen(|s| std::mem::take(&mut s.invalid));
        let part = parts.into_iter().map(|p| p.unwrap_or(all)).reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
        });
        part.into_iter().for_each(|part| window.borrow_mut().draw(buf, part));
        ms(t.elapsed())
    };
    let key = |c: char| Event::Key { key: Key::Char(c), mods: NONE, repeat: false };
    for (w, h, dpi) in [(1920, 1080, 96), (3840, 2160, 192)] {
        win.say_dpi(dpi, Some([0, 0, w, h]));
        p.quiet();
        for side in [true, false] {
            p.click(if side { id::SIDE } else { id::TURNS });
            for (name, zoom) in [("fits", 'f'), ("100%", '1'), ("67%", '-'), ("150%", '+')] {
                if zoom != 'f' {
                    drawn(key('1'));
                }
                drawn(key(zoom));
                p.quiet();
                let point = |what, x, y| Event::Pointer { what, x, y, mods: NONE };
                let first = (0..9).map(|k| {
                    // (Another place each time: neither view is known there.)
                    drawn(Event::Key { key: if k % 2 == 0 { Key::Right } else { Key::Left }, mods: NONE, repeat: false });
                    drawn(key(' '))
                });
                let first = middle(&mut first.collect::<Vec<f64>>());
                let mut swaps: Vec<f64> = (0..40).map(|_| drawn(key(' '))).collect();
                let mut pans = Vec::new();
                win.hear(point(Pointer::Press, w / 4, h / 2));
                for k in 0..60 {
                    let way = (k as f64 / 9.0).sin();
                    pans.push(drawn(point(Pointer::Move, w / 4 + (way * 200.0) as i32, h / 2 + (way * 90.0) as i32)));
                }
                win.hear(point(Pointer::Release, w / 4, h / 2));
                let mut notches: Vec<f64> = (0..20).map(|k| drawn(Event::Wheel { x: w / 4, y: h / 2, delta: if k % 2 == 0 { 120 } else { -120 }, mods: NONE })).collect();
                let (swap, pan, notch) = (middle(&mut swaps), middle(&mut pans), middle(&mut notches));
                let p95 = |all: &[f64]| all[all.len() * 95 / 100];
                println!(
                    "DRAWN {w}x{h} {} {name:5}: swap {} pan {pan:.2} (95%: {:.2}) wheel {notch:.2} (95%: {:.2}) ms",
                    if side { "side by side " } else { "one at a time" },
                    if side { "-".into() } else { format!("{first:.2}, back {swap:.2} (95%: {:.2})", p95(&swaps)) },
                    p95(&pans),
                    p95(&notches),
                );
            }
        }
    }
    p.end();
}

/// From Esc to the answer, and to the thread's end, at moments all through it.
#[test]
#[ignore = "a measurement"]
fn cancel_times() {
    let p = open("cancel-times");
    for f in formats() {
        choose(&p, f);
        let whole = {
            p.preview();
            let t = Instant::now();
            p.preview();
            t.elapsed()
        };
        let (mut answers, mut ends, mut done) = (vec![], vec![], 0);
        for k in 0..12 {
            p.key('p');
            let at = whole.mul_f64(0.01 + k as f64 * 0.085);
            p.win().run(at, || !p.busy());
            if !p.busy() {
                done += 1;
                p.quiet();
                continue;
            }
            let t = Instant::now();
            crate::viewer::app_events::key(p.win(), Key::Escape, NONE, false);
            answers.push(ms(t.elapsed()));
            assert!(!p.busy());
            assert!(p.win().run(Duration::from_secs(20), || p.s.borrow().previewer.ending.is_none()));
            ends.push(ms(t.elapsed()));
        }
        let most = |all: &[f64]| all.iter().copied().fold(0.0, f64::max);
        println!(
            "CANCEL {:5} whole {:.0} ms: answered after {:.2} at most, over after {:.1} (most {:.1}); {done} were done first",
            f.key,
            ms(whole),
            most(&answers),
            middle(&mut ends),
            most(&ends)
        );
    }
    p.end();
}

/// The size told for a piece's whole file, beside the real one's.
#[test]
#[ignore = "a measurement"]
fn estimates() {
    let dir = Folder::new("estimates");
    let mut worst: f64 = 0.0;
    for picture in pictures() {
        let store = Arc::new(Store::open(&picture, Budget::now()).unwrap());
        let h = store.header().clone();
        let frame = Arc::new(store.frame().unwrap());
        store.clone().start(frame.clone()).join().unwrap();
        for f in formats() {
            let mut model = Model::default();
            set(&mut model, f);
            let all = [h.width as f64 / 2.0, h.height as f64 / 2.0, h.width as f64, h.height as f64];
            let mut size = (h.width, h.height);
            let mut req = request(&model, None, &model.export(None, size).unwrap());
            if h.width as u64 * h.height as u64 <= MOST {
                // (Made larger, for there to be a piece.)
                let by = f64::sqrt(24e6 / (h.width as f64 * h.height as f64));
                size = ((h.width as f64 * by) as u32, (h.height as f64 * by) as u32);
                (req.box_, req.out_size) = (Some(all), Some(size));
            }
            let real = export::export(&store, &frame, &req, &dir.0.join("whole"), &AtomicI32::new(0)).unwrap().bytes as f64;
            for at in [(0.5, 0.5), (0.2, 0.8)] {
                let piece = region(all, 0.0, size, (at.0 * h.width as f64, at.1 * h.height as f64)).unwrap();
                let made = export::piece::save(&store, &frame, &req, Some(piece), false, &dir.0.join("piece"), &AtomicI32::new(0)).unwrap();
                let plain = made.saved.bytes as f64 * (size.0 as f64 * size.1 as f64) / (piece.2 as f64 * piece.3 as f64);
                let off = 100.0 * (made.whole / real - 1.0);
                worst = worst.max(off.abs());
                println!(
                    "SIZE {:24} {:5} at {at:?}: {:.1} MB, told {off:+.1}% ({:+.1}% by the area alone, as 1.1.0)",
                    picture.file_name().unwrap().to_string_lossy(),
                    f.key,
                    real / 1048576.0,
                    100.0 * (plain / real - 1.0)
                );
            }
        }
    }
    println!("SIZE the worst: {worst:.1}%");
    assert!(worst > 0.0 && worst < 15.0);
}

/// The window of a real picture, to be looked at: `DFV_SHOTS` names the folder.
#[test]
#[ignore = "pictures to look at"]
fn shots() {
    let folder = PathBuf::from(std::env::var_os("DFV_SHOTS").expect("DFV_SHOTS"));
    let p = open("shots");
    let f = formats()[0];
    choose(&p, f);
    if f.quality != 0 && !p.s.borrow().model.quality(f).1 {
        p.s.borrow_mut().model.keep_quality(f, 40, false);
    }
    p.preview();
    let win = p.second();
    println!("{}", p.window().unwrap().borrow().look.text);
    for (w, h, dpi) in [(1100, 700, 96), (2200, 1400, 192), (560, 420, 96)] {
        win.say_dpi(dpi, Some([0, 0, w, h]));
        for (name, button) in [("side", id::SIDE), ("turns", id::TURNS)] {
            p.quiet();
            p.click(button);
            let shown = win.seen(|s| s.shown.clone()).unwrap();
            let rgb: Vec<u8> = shown.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            let small = if w < 1000 { "_small" } else { "" };
            write_png(&folder.join(format!("preview_{name}_{dpi}{small}.png")), (w as usize, h as usize), &rgb);
        }
    }
    p.end();
}

/// Previews one after another: what they had is given back.
#[test]
#[ignore = "a measurement"]
#[cfg(windows)]
fn memory() {
    let p = open("memory");
    choose(&p, format("jpeg"));
    let mut all = Vec::new();
    for k in 0..40 {
        p.preview();
        if k % 4 == 3 {
            p.second().close();
            p.quiet();
        }
        if k % 10 == 9 {
            all.push(crate::viewer::steps::memory().1 >> 20);
        }
    }
    println!("MEMORY private after each 10 previews, their window closed or open: {all:?} MB; at most {} MB", crate::viewer::steps::memory().4 >> 20);
    p.end();
}
