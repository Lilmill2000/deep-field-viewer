//! The viewer on the null window: opened, paged and zoomed by posted events,
//! and what it then shows compared, pixel by pixel, with pictures kept in
//! `null_tests/` (`{state}_{dpi}.png`), at 96 and at 144 dpi. Each comparison
//! is of the whole client area: the back buffer, with the arrows and the
//! full-screen bar over it as they were painted.
//!
//! Exact, but for the words, which the system draws: there Windows' ClearType
//! may be set to another contrast on another PC, and each channel may be off
//! by `WORDS_MAY_DIFFER` (on the PC the pictures were made on it is 0; words
//! one pixel out of place are off by far more). That would hide another colour
//! of them, so a pixel of exactly their colour must be among them. Linux and
//! macOS have words of their own size: there only the canvas is compared,
//! without its words and without the full-screen bar, whose buttons are as wide
//! as theirs. Their words have grey edges, so where words are nothing may be
//! but what is behind them, their colour, and what lies between the two.
//!
//! After a change that is meant to be seen, `DFV_KEEP_SHOTS=1 cargo test
//! null_tests` writes the pictures anew; look at them before they are committed.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::AtomicI32;

use super::null::Win;
use super::{Ask, Cursor, Event, Key, Mods, Msg, Pointer, Second};
use crate::viewer::app_events::{capture_lost, dropped, key, left, moved, pressed, released, wheel};
use crate::viewer::app_start::{tiff, Viewer};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::{chrome, fullscreen, words, App};

const NONE: Mods = Mods { shift: false, ctrl: false };
/// How far a channel may be off where the system has drawn words.
const WORDS_MAY_DIFFER: u8 = 48;

/// The pictures' colours: tiles of 200 pixels, no two beside each other
/// alike, a white diagonal, and in the middle no pixel like the next, so that
/// a pixel's shift or a wrong scale shows. (Few colours: the files kept are small.)
fn pattern(w: u32, h: u32) -> impl Fn(u32, u32) -> [u8; 3] {
    move |x, y| {
        if x.abs_diff(w / 2) < 20 && y.abs_diff(h / 2) < 20 {
            let v = (x % 5 * 50 + y % 7 * 8) as u8;
            return [v, 255 - v, 128];
        }
        if (x * h).abs_diff(y * w) < 3 * w {
            return [255; 3];
        }
        let (tx, ty) = (x / 200, y / 200);
        [(40 + tx * 53 % 200) as u8, (60 + ty * 71 % 180) as u8, (30 + (tx + 2 * ty) * 29 % 210) as u8]
    }
}

/// Where words are (client pixels), with a pixel or two around them, and their
/// colour: written out here, not taken from `chrome`, to see it change there.
fn words_at(a: &App) -> (Vec<Rect>, Vec<[u8; 3]>) {
    const TEXT: [u8; 3] = [225, 225, 230];
    const WARNING: [u8; 3] = [227, 179, 65];
    const ON_THE_CANVAS: [u8; 3] = [120, 120, 128];
    let mut out: Vec<(Rect, [u8; 3])> = a.empty_text.filter(|_| a.picture.is_none()).map(|r| (r, ON_THE_CANVAS)).into_iter().collect();
    let Some(font) = &a.chrome.font else { return out.into_iter().unzip() };
    let mut add = |r: Rect, s: &str, centred: bool, colour: [u8; 3]| {
        let (w, h) = (font.width(s), font.height());
        let x = if centred { r.x + (r.w - w) / 2 } else { r.x };
        let r = chrome::clip(Rect { x: x - 3, y: r.y + (r.h - h) / 2 - 1, w: w + 6, h: h + 2 }, r);
        if !s.trim().is_empty() && r.w > 0 {
            out.push((r, colour));
        }
    };
    for (r, tool) in a.chrome.buttons.iter().zip(&words::TOOLBAR) {
        add(*r, words::shown(tool.text.unwrap_or("")), true, TEXT);
    }
    add(a.chrome.switch, a.chrome.texts.smooth.map_or("", words::smoothing), true, TEXT);
    let (r, t) = (&a.chrome.status, &a.chrome.texts);
    add(r.warn.unwrap_or_default(), &a.chrome.warn_shown, false, WARNING);
    add(r.msg, &a.chrome.msg_shown, false, TEXT);
    add(r.pixel, &t.pixel, false, TEXT);
    add(r.zoom, &t.zoom, false, TEXT);
    if a.bar.visible {
        for (i, r) in a.bar.items.iter().enumerate() {
            add(Rect { y: r.y + a.bar.y, ..*r }, a.bar.shown(i).unwrap_or(""), true, TEXT);
        }
    }
    out.into_iter().unzip()
}

fn inside(rects: &[Rect], x: usize, y: usize) -> bool {
    rects.iter().any(|r| (r.x..r.x + r.w).contains(&(x as i32)) && (r.y..r.y + r.h).contains(&(y as i32)))
}

/// Whether all of `px` is its first pixel, which is what is behind the words,
/// or `colour`, or between them; and some of it nearly `colour`. (A letter's
/// strokes needn't fill a pixel.)
fn is_between(px: &[&[u8]], colour: [u8; 3]) -> bool {
    let behind = px[0];
    let part = |p: &[u8]| -> f64 {
        let k = (0..3).max_by_key(|&k| colour[k].abs_diff(behind[k])).unwrap();
        (p[k] as f64 - behind[k] as f64) / (colour[k] as f64 - behind[k] as f64)
    };
    let on_the_way = |p: &[u8]| {
        let part = part(p);
        (0.0..=1.0).contains(&part) && (0..3).all(|k| (behind[k] as f64 + part * (colour[k] as f64 - behind[k] as f64) - p[k] as f64).abs() < 1.6)
    };
    px.iter().all(|p| on_the_way(p)) && px.iter().any(|p| part(p) > 0.8)
}

fn read_png(file: &Path, (w, h): (usize, usize)) -> Option<Vec<u8>> {
    let data = std::fs::read(file).ok()?;
    let head = dfv_core::api::png_probe(&data).ok()?;
    if (head.width as usize, head.height as usize) != (w, h) {
        return None;
    }
    let mut rgb = vec![0; w * h * 3];
    let got = dfv_core::api::png_decode(&data, &mut rgb, w * 3, w as u32, h as u32, [0; 3], 1, 0, &AtomicI32::new(0), &mut |_, _| false);
    got.is_ok().then_some(rgb)
}

fn write_png(file: &Path, (w, h): (usize, usize), rgb: &[u8]) {
    let mut out = Vec::new();
    // (Filter 0, zlib at its hardest: the smallest for so few colours.)
    dfv_core::api::png_write(&mut out, rgb, w * 3, w as u32, h as u32, None, 0.0, 0, 2, 9, h as u32, 1, &AtomicI32::new(0)).unwrap();
    std::fs::write(file, out).unwrap();
}

struct Shots {
    dpi: u32,
    /// What differed, all of it told at the end.
    wrong: Vec<String>,
    /// The furthest a channel was off among the words.
    words: u8,
}

impl Shots {
    /// What the window shows now, against the picture kept as `name`.
    fn take(&mut self, v: &Viewer, name: &str) {
        // The line says how long the load took: always the same here.
        v.app(|a| {
            let line = a.chrome.texts.msg.clone();
            if let Some((start, rest)) = line.split_once(" px in ") {
                a.say(format!("{start} px in 0.0{}", &rest[rest.find(" s (").unwrap()..]));
                a.refresh_chrome(false);
            }
        });
        v.win.update();
        let (size, shown) = v.win.seen(|s| ((s.client.0 as usize, s.client.1 as usize), s.shown.clone().expect("a frame shown")));
        assert_eq!(shown.len(), size.0 * size.1 * 4, "{name}");
        let (buf, over, (texts, colours)) = v.app(|a| {
            let over: Vec<Rect> = a.overlays().into_iter().map(|(r, _)| r).collect();
            (a.buf.as_mut().unwrap().pixels().to_vec(), over, words_at(a))
        });
        // What was painted is the back buffer, everywhere but under the overlays.
        let at = |i: usize| (i % size.0, i / size.0);
        let stale = (0..size.0 * size.1).filter(|&i| shown[i * 4..i * 4 + 3] != buf[i * 4..i * 4 + 3] && !inside(&over, at(i).0, at(i).1));
        let stale = stale.count();
        if stale > 0 {
            self.wrong.push(format!("{name} at {} dpi: {stale} px of the back buffer were not painted", self.dpi));
        }
        let rgb: Vec<u8> = shown.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        for (r, colour) in texts.iter().zip(colours) {
            let row = |y| (y as usize * size.0 + r.x as usize) * 3..(y as usize * size.0 + (r.x + r.w) as usize) * 3;
            let px: Vec<&[u8]> = (r.y..r.y + r.h).flat_map(|y| rgb[row(y)].chunks_exact(3)).collect();
            if !(if cfg!(windows) { px.contains(&&colour[..]) } else { is_between(&px, colour) }) {
                self.wrong.push(format!("{name} at {} dpi: the words at {r:?} are not {colour:?}", self.dpi));
            }
        }
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("src/viewer/os/null_tests/{name}_{}.png", self.dpi));
        if std::env::var_os("DFV_KEEP_SHOTS").is_some() {
            return write_png(&file, size, &rgb);
        }
        let mut differ = Vec::new();
        if let Some(kept) = read_png(&file, size) {
            let (canvas, bar) = v.app(|a| (a.layout.canvas, Rect { x: 0, y: a.bar.y, w: a.bar.w, h: if a.bar.visible { a.bar.h } else { 0 } }));
            // (The words in the picture kept are Windows', and can be wider and higher.)
            let words: Vec<Rect> = texts.iter().map(|r| Rect { x: r.x - r.w / 4, y: r.y - r.h / 4, w: r.w * 3 / 2, h: r.h * 3 / 2 }).collect();
            let elsewhere = |(x, y)| !inside(&[canvas], x, y) || inside(&words, x, y) || inside(&[bar], x, y);
            for (i, (a, b)) in rgb.chunks_exact(3).zip(kept.chunks_exact(3)).enumerate() {
                if a == b || (!cfg!(windows) && elsewhere(at(i))) {
                    continue;
                }
                let off = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                if inside(&texts, at(i).0, at(i).1) {
                    self.words = self.words.max(off);
                    if off <= WORDS_MAY_DIFFER {
                        continue;
                    }
                }
                differ.push((at(i), a.to_vec(), b.to_vec()));
            }
            if differ.is_empty() {
                return;
            }
        }
        let now = std::env::temp_dir().join(format!("dfv-shot-{name}_{}.png", self.dpi));
        write_png(&now, size, &rgb);
        self.wrong.push(match differ.first() {
            Some(first) => format!("{name} at {} dpi: {} px differ, the first {first:?}; now: {}", self.dpi, differ.len(), now.display()),
            None => format!("{name} at {} dpi: no such picture of {size:?}; now: {}", self.dpi, now.display()),
        });
    }
}

/// Everything the window can show, one after the other.
fn every_state(client: (i32, i32), screen: (i32, i32), dpi: u32) {
    let mut shots = Shots { dpi, wrong: Vec::new(), words: 0 };
    let dir = std::env::temp_dir().join(format!("dfv-null-shots-{dpi}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str| -> PathBuf { dir.join(name) };
    std::fs::write(file("1.tif"), tiff(1600, 1000, pattern(1600, 1000))).unwrap();
    std::fs::write(file("2.tif"), tiff(301, 107, pattern(301, 107))).unwrap();
    std::fs::write(file("3.tif"), b"II*\0 not a picture").unwrap();
    // 8 x 8, two colours; its first code is one LZW hasn't made yet.
    let mut gif = b"GIF89a\x08\0\x08\0\x80\0\0\xc8\x1e\x28\x14\xb4\x3c".to_vec();
    gif.extend(b"\x2c\0\0\0\0\x08\0\x08\0\0\x02\x03\xff\xff\xff\0\x3b");
    std::fs::write(file("cut.gif"), gif).unwrap();
    // Its checksum is wrong: shown, with a warning.
    let mut png = Vec::new();
    let px: Vec<u8> = (0..60 * 40).flat_map(|i| pattern(60, 40)(i % 60, i / 60)).collect();
    dfv_core::api::png_write(&mut png, &px, 180, 60, 40, None, 0.0, 0, 3, 0, 40, 1, &AtomicI32::new(0)).unwrap();
    let end = png.len() - 16;
    png[end] ^= 1;
    std::fs::write(file("warn.png"), png).unwrap();

    let v = Viewer::open_at(None, client, dpi);
    v.until("the words on the canvas", |a| a.empty_text.is_some());
    shots.take(&v, "empty");
    drop(v);

    let v = Viewer::open_at(Some(file("1.tif")), client, dpi);
    let win: Win = v.win;
    let middle = |r: Rect| (r.x + r.w / 2, r.y + r.h / 2);
    v.until_shown("1.tif");
    let (x, y) = v.app(|a| middle(a.layout.canvas));
    shots.take(&v, "open");

    // The toolbar: the pointer on "Fit", then "100%" held down.
    let button = |act| {
        let i = words::TOOLBAR.iter().position(|b| b.act == Some(act)).unwrap();
        v.app(|a| middle(a.chrome.buttons[i]))
    };
    let (bx, by) = button(words::Act::Fit);
    moved(win, bx, by, false, NONE);
    shots.take(&v, "hover");
    let (bx, by) = button(words::Act::OneToOne);
    moved(win, bx, by, false, NONE);
    pressed(win, bx, by, true, NONE);
    shots.take(&v, "pressed");
    capture_lost();
    left();
    shots.take(&v, "open");

    // The arrows over the canvas, the pointer on the right one; the line
    // still has the pixel the pointer was over before.
    moved(win, x, y, false, NONE);
    let (ax, ay) = v.app(|a| middle(a.arrow_rects()[1]));
    moved(win, ax, ay, false, NONE);
    v.until("the arrows", |a| a.arrows.iter().all(|r| r.visible && !r.fading()));
    shots.take(&v, "arrows");
    left();
    v.until("no arrows", |a| a.arrows.iter().all(|r| !r.visible));

    // 150%, dragged: the canvas moved, and only what that uncovers drawn.
    for c in ['1', '+'] {
        assert!(key(win, Key::Char(c), NONE, false));
    }
    pressed(win, x, y, true, NONE);
    moved(win, x - 37, y + 21, true, NONE);
    released(win, x - 37, y + 21, true, NONE);
    let whole = |a: &mut App| a.complete && !a.fallback.iter().any(|f| *f);
    v.until("the levels drawn from", whole);
    shots.take(&v, "pan");
    // Eight notches into the middle: smooth, and with hard pixels.
    wheel(win, x + 9, y - 5, 8 * 120, NONE);
    v.until("the levels drawn from", whole);
    shots.take(&v, "zoom");
    assert!(key(win, Key::Char('s'), NONE, false));
    shots.take(&v, "squares");
    left();

    assert!(key(win, Key::PageDown, NONE, false));
    v.until_shown("2.tif");
    v.app(|a| {
        a.chrome.texts.pixel.clear();
        a.refresh_chrome(false);
    });
    shots.take(&v, "page");

    // The next one is held back: its name in the line, the bar on its way.
    v.app(|a| a.opener.set_hold(true));
    assert!(key(win, Key::PageDown, NONE, false));
    v.app(|a| {
        a.chrome.texts.bar.phase = 20;
        a.refresh_chrome(false);
    });
    shots.take(&v, "busy");
    // Then it can't be opened: a box, and the picture stays.
    v.app(|a| a.opener.set_hold(false));
    v.until("the answer", |a| a.pending_path.is_none());
    assert!(win.seen(|s| matches!(&s.asked[..], [Ask::Message { error: true, .. }])));
    shots.take(&v, "page");
    // One that opens and can't be read; one read with a warning.
    dropped(vec![file("cut.gif")]);
    v.until("its load's end", |a| a.pending_path.is_none() && a.loaded.is_some());
    shots.take(&v, "unread");
    dropped(vec![file("warn.png")]);
    v.until_shown("warn.png");
    shots.take(&v, "warning");

    // Full screen, then its bar with the pointer on the way out, and back.
    dropped(vec![file("1.tif")]);
    v.until_shown("1.tif");
    win.seen(|s| s.screen = screen);
    assert!(key(win, Key::F11, NONE, false));
    v.until("the levels drawn from", whole);
    shots.take(&v, "full");
    win.seen(|s| (s.in_front, s.pointer) = (true, Some((40, 0))));
    v.until("the bar down", |a| a.bar.down() && !a.bar.sliding());
    let (bx, by) = v.app(|a| middle(a.bar.items[fullscreen::EXIT]));
    moved(win, bx, by, false, NONE);
    shots.take(&v, "bar");
    for c in ['1', '+', '+'] {
        assert!(key(win, Key::Char(c), NONE, false));
    }
    v.until("the levels drawn from", whole);
    shots.take(&v, "bar_zoom");
    assert!(key(win, Key::Char('f'), NONE, false));
    assert!(key(win, Key::Escape, NONE, false));
    left();
    v.until("the levels drawn from", whole);
    shots.take(&v, "open");

    println!("{dpi} dpi: the words are off by {} at most", shots.words);
    v.end(dir);
    assert!(shots.wrong.is_empty(), "\n{}", shots.wrong.join("\n"));
}

#[test]
fn every_state_at_96_dpi() {
    every_state((560, 220), (640, 200), 96);
}

#[test]
fn every_state_at_144_dpi() {
    every_state((840, 330), (960, 300), 144);
}

/// Something in a second window: it writes down what it hears and paints
/// itself in one colour.
#[derive(Default)]
pub struct Page {
    pub heard: Vec<Event>,
    pub drawn: Vec<Rect>,
    pub colour: [u8; 3],
    pub cursor: Cursor,
}

impl Second for Page {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect) {
        self.drawn.push(part);
        buf.fill(part, self.colour);
    }

    fn hear(&mut self, event: Event) {
        self.heard.push(event);
    }

    fn cursor(&self) -> Cursor {
        self.cursor
    }
}

/// A second window beside the viewer's, at 80% of the screen as the preview of
/// the export has it: served by the same loop, and gone with the viewer's.
#[test]
fn a_second_window() {
    let v = Viewer::open(None, (560, 220));
    v.until("the words on the canvas", |a| a.empty_text.is_some());
    let page = Rc::new(RefCell::new(Page { colour: [200, 30, 40], ..Default::default() }));
    let (w, h) = v.win.screen();
    let size = (w * 8 / 10, h * 8 / 10);
    let win = v.win.second("Preview", size, page.clone()).expect("a window");
    assert_eq!((win.client(), win.dpi(), win.title_now()), (size, 96, "Preview".into()));
    assert!(win.is_front() && !v.win.is_front());
    let run = |done: &dyn Fn(&Page) -> bool| assert!(v.win.run(std::time::Duration::from_secs(20), || done(&page.borrow())));
    let colour_at = |x: usize, y: usize| win.seen(|s| s.shown.as_ref().map(|p| p[(y * size.0 as usize + x) * 4..][..3].to_vec()));
    run(&|p| !p.drawn.is_empty());
    assert_eq!(page.borrow().drawn, [Rect { x: 0, y: 0, w: size.0, h: size.1 }]);
    assert_eq!(colour_at(size.0 as usize - 1, size.1 as usize - 1), Some(vec![40, 30, 200]));

    // A part again, in another colour: the rest stays, in the window and in
    // the buffer it is drawn into.
    page.borrow_mut().colour = [20, 180, 60];
    let part = Rect { x: 10, y: 20, w: 30, h: 40 };
    win.invalidate(Some(part));
    run(&|p| p.drawn.len() == 2);
    assert_eq!(page.borrow().drawn[1], part);
    assert_eq!((colour_at(10, 20), colour_at(9, 20)), (Some(vec![60, 180, 20]), Some(vec![40, 30, 200])));

    // What a test tells it, what was posted to it and its timer.
    let press = Event::Pointer { what: Pointer::Press, x: 3, y: 4, mods: NONE };
    win.hear(press);
    assert!(win.post(Msg::Tool));
    win.timer(5, 1);
    run(&|p| p.heard.contains(&Event::Timer(5)));
    win.stop_timer(5);
    assert_eq!(page.borrow().heard[..3], [press, Event::Tool, Event::Timer(5)]);

    // Another scaling is its own affair, not the viewer's: drawn anew, all of it.
    let whole = Rect { x: 0, y: 0, w: size.0, h: size.1 };
    for (to, client) in [(None, size), (Some([5, 5, 805, 605]), (800, 600))] {
        page.borrow_mut().drawn.clear();
        win.say_dpi(144, to);
        run(&|p| !p.drawn.is_empty());
        assert_eq!((win.dpi(), win.client()), (144, client));
        assert_eq!(page.borrow().drawn, [Rect { w: client.0, h: client.1, ..whole }]);
    }
    assert_eq!((v.win.dpi(), v.app(|a| a.dpi_changes)), (96, 0));

    // It goes alone; and another one with the viewer's window.
    win.close();
    run(&|p| p.heard.last() == Some(&Event::Closed));
    assert!(win.seen(|s| s.closed) && !v.win.seen(|s| s.closed));
    assert_eq!(Rc::strong_count(&page), 1);
    let other = v.win.second("Preview", (90_000, 90_000), page.clone()).expect("a window");
    assert_eq!(other.client(), (w, h), "no more than the screen has");
    page.borrow_mut().heard.clear();
    v.win.close();
    assert!(!v.win.run(std::time::Duration::from_secs(20), || false));
    assert!(v.win.seen(|s| s.closed) && other.seen(|s| s.closed));
    assert_eq!(page.borrow().heard, [Event::Closed]);
}

/// What the null window shows of `DFV_PICTURE` in a window of `DFV_SIZE` ("WxH"),
/// written to `DFV_OUT` (BGRX): `ci/window.py` compares a real screen with it.
#[test]
#[ignore = "for ci/window.py"]
fn what_it_shows() {
    let of = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} says what to do"));
    let (picture, size) = (PathBuf::from(of("DFV_PICTURE")), of("DFV_SIZE"));
    let (w, h) = size.split_once('x').map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap())).unwrap();
    let name = picture.file_name().unwrap().to_string_lossy().into_owned();
    let v = Viewer::open_at(Some(picture), (w, h), 96);
    v.until_shown(&name);
    v.until("the levels drawn from", |a| !a.fallback.iter().any(|f| *f));
    std::fs::write(of("DFV_OUT"), v.win.seen(|s| s.shown.clone()).unwrap()).unwrap();
}

/// What it takes to draw the back buffer of a 1920 x 1080 window: the canvas
/// at another zoom, and both strips with their words. To be run by hand, two
/// builds in turns: `-- --ignored measure_the_redraw --nocapture`.
#[test]
#[ignore = "a measurement"]
fn measure_the_redraw() {
    let dir = std::env::temp_dir().join(format!("dfv-null-redraw-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("1.tif"), tiff(4000, 3000, pattern(4000, 3000))).unwrap();
    let v = Viewer::open_at(Some(dir.join("1.tif")), (1920, 1080), 96);
    v.until_shown("1.tif");
    let mut ms = [Vec::new(), Vec::new()];
    for i in 0..320 {
        let zoom = [0.6, 0.61][i % 2];
        let t = std::time::Instant::now();
        v.app(|a| a.change_view(|w, g| w.set_zoom(zoom, None, g)));
        ms[0].push(t.elapsed().as_secs_f64() * 1e3);
        let t = std::time::Instant::now();
        v.app(|a| a.refresh_chrome(true));
        ms[1].push(t.elapsed().as_secs_f64() * 1e3);
        if i == 0 {
            v.until("the levels drawn from", |a| a.complete && !a.fallback.iter().any(|f| *f));
        }
        v.win.update();
    }
    for (what, ms) in ["canvas", "strips"].iter().zip(&mut ms) {
        ms.drain(..20);
        ms.sort_by(f64::total_cmp);
        println!("{what}: median {:.4} ms, p10 {:.4}, p90 {:.4}", ms[150], ms[30], ms[270]);
    }
    v.end(dir);
}

/// How long until the picture named by DFV_FILE is there and drawn in a 4K
/// window that is held in memory. One a process: `-- --ignored measure_an_opening
/// --nocapture`, with DFV_WORKERS as it is to be measured.
#[test]
#[ignore = "a measurement: run it in fresh processes"]
fn measure_an_opening() {
    let file = std::path::PathBuf::from(std::env::var_os("DFV_FILE").expect("DFV_FILE"));
    let name = file.file_name().unwrap().to_str().unwrap().to_string();
    let t = std::time::Instant::now();
    let v = Viewer::open_at(Some(file), (3840, 2080), 96);
    v.until("the first of it", |a| a.after_first_done);
    let first = t.elapsed().as_secs_f64() * 1e3;
    v.until_shown(&name);
    println!("first {first:.1} ms, all {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
}
