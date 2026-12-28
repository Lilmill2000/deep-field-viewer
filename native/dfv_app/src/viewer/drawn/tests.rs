//! Drawings on a null window (P6-F19).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use dfv_engine::{Budget, How, Store};

use super::super::app_events::{key, sized};
use super::super::app_start::{pictures, Viewer};
use super::super::os::{Key, Mods};
use super::super::render::CANVAS;
use super::super::words::{self, pixel_label};
use super::*;

#[path = "../../../../dfv_engine/tests/common/drawings.rs"]
mod drawings;

mod measure;
mod pdf;

const NONE: Mods = Mods { shift: false, ctrl: false };
const PLENTY: Budget = Budget { ram: 8 << 30, workers: 4 };

fn folder(test: &str, files: &[(&str, Vec<u8>)]) -> PathBuf {
    let dir = pictures(test, &[]);
    for (name, data) in files {
        std::fs::write(dir.join(name), data).unwrap();
    }
    dir
}

/// Until what is seen is drawn at the zoom it is seen at, and a part around it.
fn until_sharp(v: &Viewer) {
    v.until("the sharp part", |a| a.wants().is_none_or(|w| w.there) && a.regions.asked().is_none());
    v.win.update();
}

/// The canvas is the drawing at this zoom, pixel for pixel, and nothing around
/// it; and the pointer is told its own pixels' numbers.
fn is_the_drawing(v: &Viewer, file: &Path, moved: bool) {
    let own = Store::open_shown(file, PLENTY, How::default(), Arc::new(|| (100.0, 100.0))).unwrap();
    let h = own.header().clone();
    let (view, size) = v.app(|a| (a.view, a.canvas_size()));
    let c = v.app(|a| a.layout.canvas);
    let (x0, y0) = corner(&view, size);
    let (need, _) = spans(&view, size, (h.width, h.height)).unwrap();
    let part = [need.x0, need.y0, need.x1, need.y1];
    let rgb = h.sizeless.unwrap().by.draw(view.zoom, part, PLENTY, &AtomicI32::new(0)).unwrap();
    let at = |x: i32, y: i32| {
        let (px, py) = (x as f64 - x0, y as f64 - y0);
        let there = px >= need.x0 as f64 && py >= need.y0 as f64 && px < need.x1 as f64 && py < need.y1 as f64;
        there.then(|| {
            let i = ((py as u32 - need.y0) * (need.x1 - need.x0) + px as u32 - need.x0) as usize * 3;
            [rgb[i], rgb[i + 1], rgb[i + 2]]
        })
    };
    let seen = v.app(|a| {
        let buf = a.buf.as_mut().unwrap();
        let stride = buf.stride();
        let px = buf.pixels();
        let row = |y: i32| (c.y + y) as usize * stride + c.x as usize * 4;
        (0..c.h).flat_map(|y| px[row(y)..row(y) + c.w as usize * 4].to_vec()).collect::<Vec<u8>>()
    });
    let (mut wrong, mut most) = (0, 0);
    for y in 0..c.h {
        for x in 0..c.w {
            let i = (y as usize * c.w as usize + x as usize) * 4;
            let [r, g, b] = at(x, y).unwrap_or(CANVAS);
            let off = seen[i..i + 3].iter().zip([b, g, r]).map(|(p, q)| p.abs_diff(q)).max().unwrap();
            wrong += usize::from(off > 0);
            most = most.max(off);
        }
    }
    // (Moved about, a larger part is there, and a line cut off elsewhere may fall a
    // little otherwise on the pixels of its edge: of 681,000 pixels at most 100, by 17.
    // Of a PDF the colours of a gradient are rounded otherwise, by 1.)
    assert!(wrong == 0 || moved && (most <= 1 || wrong <= 200 && most <= 32), "{}: {wrong} pixels by {most} at {}", file.display(), view.zoom);
    for (x, y) in [(c.w / 2, c.h / 2), (c.w / 2 + 91, c.h / 2 - 57), (c.w / 3, c.h / 4 * 3)] {
        let (ix, iy) = view.to_image(x as f64, y as f64, size.0, size.1);
        let inside = ix >= 0.0 && iy >= 0.0 && ix < h.width as f64 && iy < h.height as f64;
        let label = v.app(|a| {
            a.hover(c.x + x, c.y + y);
            a.chrome.texts.pixel.clone()
        });
        assert_eq!(label, pixel_label(inside.then_some((ix as u64, iy as u64)), at(x, y), None), "{x}, {y}");
    }
}

/// The mark of the item: sharp at 100 % and at 800 %, and wherever one goes
/// from there; the size, the numbers and the crop box those of its own size.
#[test]
fn sharp_at_any_zoom() {
    let files = [("chart.svg", drawings::chart()), ("filters.svg", drawings::filters()), ("icon.svg", drawings::icon())];
    let dir = folder("sharp-drawings", &files);
    for (name, _) in &files {
        let file = dir.join(name);
        let v = Viewer::open(Some(file.clone()), (1000, 741));
        v.until_shown(name);
        // It fills the window, drawn for it: nothing had to be drawn again.
        let (zoom, size) = v.app(|a| {
            let p = a.picture.as_ref().unwrap();
            let h = p.store.header();
            assert!(a.view.fitted && h.sizeless.as_ref().unwrap().is(a.view.zoom), "{name}: {} {:?}", a.view.zoom, h.sizeless);
            assert!(a.regions.asked().is_none() && a.regions.have.is_none());
            let note = format!("{} × {}", words::thousands(h.width as u64), words::thousands(h.height as u64));
            assert!(a.loaded_note.contains(&note), "{}", a.loaded_note);
            (a.view.zoom, (h.width, h.height))
        });
        is_the_drawing(&v, &file, false);
        assert!(v.app(|a| a.on_char('1')) == Some(true));
        until_sharp(&v);
        assert_eq!(v.app(|a| a.view.zoom), 1.0);
        is_the_drawing(&v, &file, false);
        // Eight times its size, about a point that isn't its middle.
        v.app(|a| a.change_view(|v, g| v.set_zoom(8.0, Some((400.0, 300.0)), g)));
        until_sharp(&v);
        is_the_drawing(&v, &file, false);
        // Moved by a little and by a lot; larger still, and an odd size.
        // (Filters take seconds there on a busy PC.)
        for step in if *name == "filters.svg" { 4..6 } else { 0..6 } {
            v.app(|a| {
                a.change_view(|v, g| match step {
                    0 => v.pan_by(13.0, -7.0, g),
                    1 => v.pan_by(-400.0, 350.0, g),
                    2 => v.set_zoom(v.zoom * 2.3, None, g),
                    3 => v.pan_by(120.0, 0.0, g),
                    4 => v.set_zoom(0.37, None, g),
                    _ => v.wheel(240.0, (10.0, 20.0), g),
                })
            });
            until_sharp(&v);
            is_the_drawing(&v, &file, true);
        }
        // Another size of the window, and back to all of it.
        v.win.seen(|s| s.client = (800, 600));
        sized(v.win);
        v.app(|a| a.change_view(|v, g| *v = View::fitted(g)));
        until_sharp(&v);
        is_the_drawing(&v, &file, false);
        v.win.seen(|s| s.client = (1000, 741));
        sized(v.win);
        until_sharp(&v);
        let back = v.app(|a| {
            let shown = a.picture.as_ref().unwrap().store.header();
            (a.view.zoom, a.regions.have.is_none(), (shown.width, shown.height))
        });
        assert_eq!(back, (zoom, true, size), "the part goes when the frame is what is seen");
        is_the_drawing(&v, &file, false);
        drop(v);
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// A drawing that takes seconds at the zoom it is looked at: the window goes on,
/// each new zoom has the last one's drawing stop, only one is drawn at a time;
/// and the next picture doesn't wait for it.
#[test]
fn a_slow_drawing_holds_nothing_up() {
    let steps = "<feGaussianBlur stdDeviation=\"9\"/>".repeat(25);
    let rect = "<rect width=\"399\" height=\"299\" fill=\"#123\" fill-opacity=\".1\" filter=\"url(#f)\"/>".repeat(12);
    let slow = drawings::svg(400, 300, &format!("<filter id=\"f\">{steps}</filter>{rect}")).into_bytes();
    let dir = folder("slow-drawing", &[("1.svg", slow), ("2.svg", drawings::icon())]);
    let v = Viewer::open(Some(dir.join("1.svg")), (900, 641));
    v.until_shown("1.svg");
    let mut told = Vec::new();
    let mut longest = Duration::ZERO;
    for notch in 0..12 {
        let t = Instant::now();
        v.app(|a| {
            let at = a.canvas_size();
            a.change_view(|v, g| if notch % 3 < 2 { v.wheel(120.0, (at.0 / 3.0, at.1 / 2.0), g) } else { v.pan_by(9.0, 4.0, g) });
        });
        v.win.update();
        longest = longest.max(t.elapsed());
        v.until("it is being drawn", |a| a.regions.asked().is_some());
        let asked = v.app(|a| a.regions.stops()).unwrap();
        if told.last().is_none_or(|last: &Arc<AtomicI32>| !Arc::ptr_eq(last, &asked)) {
            told.push(asked);
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    println!("the longest step: {longest:?}; {} asked for", told.len());
    assert!(longest < Duration::from_millis(500), "{longest:?}");
    // (The pans stay within what is being drawn, or ask anew.)
    let stopped = told.iter().filter(|t| t.load(Ordering::Acquire) != 0).count();
    assert_eq!(stopped, told.len() - 1, "all but the last were told to stop");
    assert!(told.len() >= 8);
    let t = Instant::now();
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("2.svg");
    println!("the next one after {:?}", t.elapsed());
    assert!(told.last().unwrap().load(Ordering::Acquire) != 0, "and that one by the page key");
    is_the_drawing(&v, &dir.join("2.svg"), false);
    v.end(dir);
}

/// Paged to and read ahead: drawn for the window it is for. And one drawn for
/// another window is drawn again.
#[test]
fn read_ahead_for_the_window() {
    if super::super::cache::weak_pc() {
        return eprintln!("what is read ahead, which a weak PC doesn't: skipped");
    }
    let dir = folder("ahead-drawings", &[("1.svg", drawings::icon()), ("2.svg", drawings::chart())]);
    let v = Viewer::open_ahead(dir.join("1.svg"), (900, 641));
    v.until_shown("1.svg");
    v.until("the next", |a| a.cache.report().entries.iter().any(|e| e.2.is_some()));
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("2.svg");
    assert!(v.app(|a| a.regions.asked().is_none() && a.regions.have.is_none() && a.cache.report().stats.hits == 1));
    is_the_drawing(&v, &dir.join("2.svg"), false);
    // (The first one is kept; the window becomes smaller; its view is made again.)
    v.until("the one before", |a| a.cache.report().entries.iter().any(|e| e.2.is_some()));
    v.win.seen(|s| s.client = (640, 480));
    sized(v.win);
    let canvas = v.app(|a| a.cache_canvas());
    v.until("its new view", |a| a.cache.report().entries.iter().any(|e| e.2 == Some(canvas)));
    assert!(key(v.win, Key::PageUp, NONE, false));
    v.until_shown("1.svg");
    until_sharp(&v);
    assert!(v.app(|a| a.regions.have.is_some()));
    is_the_drawing(&v, &dir.join("1.svg"), false);
    v.end(dir);
}

/// A part that there is no memory for is tried with more around it and without,
/// and then no more while the view stays; at another zoom it is tried again.
#[test]
fn no_memory_is_no_endless_try() {
    let body = "<filter id=\"f\" x=\"-20%\" y=\"-20%\" width=\"140%\" height=\"150%\"><feDropShadow dx=\"3\" dy=\"5\" stdDeviation=\"5\"/></filter>\
        <circle cx=\"100\" cy=\"300\" r=\"60\"/><rect x=\"400\" y=\"50\" width=\"560\" height=\"600\" fill=\"#a53\" filter=\"url(#f)\"/>";
    let dir = folder("no-memory", &[("1.svg", drawings::svg(1000, 700, body).into_bytes())]);
    let v = Viewer::open(Some(dir.join("1.svg")), (1000, 741));
    v.until_shown("1.svg");
    v.app(|a| {
        a.change_view(|v, g| {
            v.set_zoom(8.0, None, g);
            v.pan_by(1e6, 0.0, g);
        })
    });
    until_sharp(&v);
    assert!(v.app(|a| a.regions.have.is_some() && a.regions.ram.replace(0).is_none()));
    let tries = |v: &Viewer| {
        let mut asked: Vec<Arc<AtomicI32>> = Vec::new();
        let mut still = None;
        v.win.run(Duration::from_secs(20), || {
            if let Some(c) = super::super::with_app(|a| a.regions.stops()).flatten() {
                if asked.last().is_none_or(|last| !Arc::ptr_eq(last, &c)) {
                    asked.push(c);
                }
                still = None;
            }
            still.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(300)
        });
        v.app(|a| (asked.len(), a.regions.asked(), a.regions.failed.clone()))
    };
    for _ in 0..3 {
        v.app(|a| a.change_view(|v, g| v.pan_by(-1500.0, 0.0, g)));
        let (n, asked, failed) = tries(&v);
        assert!((1..=2).contains(&n) && asked.is_none() && failed.is_some(), "{n} tries, {asked:?}, {failed:?}");
    }
    // Another zoom and back, with the memory there again.
    v.app(|a| {
        a.regions.ram = None;
        a.change_view(|v, g| v.set_zoom(4.0, None, g));
        a.change_view(|v, g| v.set_zoom(8.0, None, g));
    });
    until_sharp(&v);
    is_the_drawing(&v, &dir.join("1.svg"), true);
    v.end(dir);
}

/// Thin lines are where the whole drawing has them, in every row and column of a part,
/// and after pans within what was drawn wider or, on a slow PC, past what was drawn.
#[test]
fn thin_lines_across_parts() {
    let mut lines = String::new();
    for i in 0..60 {
        let (y, x) = (i * 31, i * 43);
        lines += &format!("<path d=\"M0 {y} L2400 {} M{x} 0 L{} 1600\" stroke=\"#000\" stroke-width=\".6\"/>", y + 90, x + 70);
    }
    let dir = folder("thin-lines", &[("1.svg", drawings::svg(2400, 1600, &lines).into_bytes())]);
    let v = Viewer::open(Some(dir.join("1.svg")), (1000, 741));
    v.until_shown("1.svg");
    for (slow, zoom) in [(false, 1.0), (false, 1.5), (true, 1.0), (true, 1.5)] {
        v.app(|a| {
            a.regions.slow = slow;
            a.change_view(|v, g| v.set_zoom(zoom, None, g))
        });
        until_sharp(&v);
        for by in [(60.0, 45.0), (-120.0, -90.0), (300.0, 11.0)] {
            v.app(|a| a.change_view(|v, g| v.pan_by(by.0, by.1, g)));
            until_sharp(&v);
            let (view, size, c) = v.app(|a| (a.view, a.canvas_size(), a.layout.canvas));
            let (x0, y0) = corner(&view, size);
            let whole = v.app(|a| a.picture.as_ref().unwrap().store.header().sizeless.clone()).unwrap();
            let (w, h) = size_at((2400, 1600), zoom);
            let whole = whole.by.draw(zoom, [0, 0, w, h], PLENTY, &AtomicI32::new(0)).unwrap();
            let seen = v.app(|a| a.buf.as_mut().map(|b| (b.stride(), b.pixels().to_vec()))).unwrap();
            let (mut apart, mut most): (Vec<(i32, i32)>, u8) = (Vec::new(), 0);
            for y in 0..c.h {
                for x in 0..c.w {
                    let (px, py) = ((x as f64 - x0) as usize, (y as f64 - y0) as usize);
                    let is = seen.1[(c.y + y) as usize * seen.0 + (c.x + x) as usize * 4 + 1];
                    let off = is.abs_diff(whole[(py * w as usize + px) * 3 + 1]);
                    most = most.max(off);
                    if off > 32 {
                        apart.push((x, y));
                    }
                }
            }
            println!("{zoom}, {by:?}, slow {slow}: {} pixels over 32, by {most}", apart.len());
            // (Single ones there are, where a long line is put together from two pieces.)
            let beside = |a: &(i32, i32), b: &(i32, i32)| a != b && (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1;
            let run = apart.iter().find(|a| apart.iter().any(|b| beside(a, b)));
            assert!(run.is_none() && most <= 64, "{zoom}, {by:?}, slow {slow}: {} pixels, by {most}, two at {run:?}", apart.len());
        }
    }
    v.end(dir);
}

#[test]
fn what_is_seen_of_it() {
    let g = Geom { w: 24, h: 24, cw: 900.0, ch: 601.0, s: 1.0, grows: true };
    let v = View::fitted(&g);
    assert_eq!(v.zoom, 581.0 / 24.0);
    let (need, wide) = spans(&v, (900.0, 601.0), (24, 24)).unwrap();
    assert_eq!((need, wide), (Span { x0: 0, y0: 0, x1: 581, y1: 581 }, need));
    // A pan by whole pixels moves it by as many, wherever it lies.
    let mut v = View { zoom: 31.7, cx: 11.3, cy: 9.71, fitted: false };
    let from = corner(&v, (901.0, 600.0));
    for n in 1..2000 {
        v.cx += 3.0 / v.zoom;
        v.cy -= 1.0 / v.zoom;
        assert_eq!(corner(&v, (901.0, 600.0)), (from.0 - 3.0 * n as f64, from.1 + n as f64));
    }
    // Too much for one part is not asked for.
    assert!(spans(&View { zoom: 1.0, cx: 4000.0, cy: 4000.0, fitted: false }, (9000.0, 9000.0), (8000, 8000)).is_none());
    // The last region is as good as the frame, or better, where it has all of it.
    let have = |scale, x0, y0, x1, y1| Have { span: Span { x0, y0, x1, y1 }, scale, rgb: Arc::default(), ms: 0.0 };
    let need = Span { x0: 200, y0: 200, x1: 400, y1: 400 };
    assert!(holds(&have(8.0, 100, 100, 200, 200), &need, 16.0) && !holds(&have(8.0, 101, 100, 200, 200), &need, 16.0));
    assert!(!holds(&have(8.0, 100, 100, 198, 200), &need, 16.0) && holds(&have(16.0, 0, 0, 400, 400), &need, 16.0));
}

/// The canvas's size comes a moment after the picture was asked for.
#[test]
fn the_room_is_waited_for() {
    let canvas = Arc::new(Canvas::default());
    let tells = canvas.clone();
    let g = Geom { w: 0, h: 0, cw: 1000.0, ch: 700.0, s: 1.5, grows: false };
    let told = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        tells.tell(&g);
    });
    assert_eq!(canvas.room(), (970.0, 670.0));
    told.join().unwrap();
    let t = Instant::now();
    assert!(Canvas::default().room().0 > 0.0 && t.elapsed() < Duration::from_secs(5));
}
