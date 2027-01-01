//! The places for tools (`slot`, `app_tools`), proved on the null window with a
//! tool that uses every one of them: it writes down what it hears, takes it or
//! lets it through, and asks for what the test has put ready.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::model::Model;
use super::panel::WIDTH;
use super::slot::{Desk, News, Progress, Section, Shown, StandIn, Told, Took, Tool, Want};
use crate::viewer::app_events::{
    capture_lost, closing, cursor, double_clicked, dropped, front_changed, key, left, message, moved, pressed,
    released, sized, wheel,
};
use crate::viewer::app_start::{pictures, Viewer};
use crate::viewer::os::{Answer, Ask, Buttons, Cursor, Event, Key, Mods, Msg, Pointer, Second, Win};
use crate::viewer::placement::{self, Saved};
use crate::viewer::render::{scaled, BackBuffer, Layout, Rect, CANVAS, WINDOW};
use crate::viewer::view::View;
use crate::viewer::words::{Act, TOOLBAR, VIEW_HINT};
use crate::viewer::{fullscreen, with_app, App, TOOL_TIMER};

const RED: [u8; 3] = [200, 30, 40];
const GREEN: [u8; 3] = [20, 180, 60];
const BLUE: [u8; 3] = [10, 60, 220];
const YELLOW: [u8; 3] = [220, 200, 20];
const NONE: Mods = Mods { shift: false, ctrl: false };
const CTRL: Mods = Mods { shift: false, ctrl: true };
const SHIFT: Mods = Mods { shift: true, ctrl: false };

// ------------------------------------------------------------------- the tool

pub struct State {
    pub heard: Vec<String>,
    /// What the desk said at the last call.
    shown: Shown,
    in_panel: bool,
    opening: bool,
    /// Done at its next call.
    then: Option<Box<dyn FnOnce(&mut Desk)>>,
    takes: bool,
    width: Option<f64>,
    due: Option<Instant>,
    busy: bool,
    /// The window may not close.
    stays: bool,
    pub hint: Option<String>,
    button: Option<Act>,
    frame: Option<Vec<u8>>,
    cursor: Option<Cursor>,
    hides_arrows: bool,
    popup: bool,
    pub draws: bool,
    /// It halves the picture's brightness; its panel is of one colour.
    drawn: Vec<Rect>,
    panel: [u8; 3],
    settings: Vec<Section>,
    window: Option<Win>,
    page: Rc<RefCell<Page>>,
}

struct Dummy(Rc<RefCell<State>>);

/// The tool, and the test's hand on it.
pub fn dummy(set: impl FnOnce(&mut State)) -> (Box<dyn Tool>, Rc<RefCell<State>>) {
    let mut s = State {
        heard: Vec::new(),
        shown: Shown::default(),
        in_panel: false,
        opening: false,
        then: None,
        takes: false,
        width: None,
        due: None,
        busy: false,
        stays: false,
        hint: None,
        button: None,
        frame: None,
        cursor: None,
        hides_arrows: false,
        popup: false,
        draws: true,
        drawn: Vec::new(),
        panel: YELLOW,
        settings: Vec::new(),
        window: None,
        page: Rc::default(),
    };
    set(&mut s);
    let s = Rc::new(RefCell::new(s));
    (Box::new(Dummy(s.clone())), s)
}

impl Dummy {
    fn hears(&self, what: String, desk: &mut Desk) -> Took {
        let then = {
            let mut s = self.0.borrow_mut();
            s.heard.push(what);
            (s.shown, s.in_panel, s.opening) = (desk.shown, desk.in_panel, desk.opening);
            s.then.take()
        };
        if let Some(f) = then {
            f(desk);
        }
        if self.0.borrow().takes {
            Took::Yes
        } else {
            Took::No
        }
    }
}

impl Tool for Dummy {
    fn panel(&self) -> Option<f64> {
        self.0.borrow().width
    }

    fn button(&self) -> Option<Act> {
        self.0.borrow().button
    }

    fn draws(&self) -> bool {
        self.0.borrow().draws
    }

    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, shown: &Shown) {
        let mut s = self.0.borrow_mut();
        s.drawn.push(part);
        if part.x >= shown.panel.x && shown.panel.w > 0 {
            return buf.fill(part, s.panel);
        }
        let stride = buf.stride();
        for y in part.y as usize..(part.y + part.h) as usize {
            buf.pixels()[y * stride + part.x as usize * 4..][..part.w as usize * 4].iter_mut().for_each(|v| *v /= 2);
        }
    }

    fn frame(&self) -> Option<&[u8]> {
        // SAFETY: the test gives it others only between two events.
        unsafe { &*self.0.as_ptr() }.frame.as_deref()
    }

    fn hides_arrows(&self) -> bool {
        self.0.borrow().hides_arrows
    }

    fn popup(&self) -> bool {
        self.0.borrow().popup
    }

    fn hint(&self) -> Option<&str> {
        // SAFETY: as above.
        unsafe { &*self.0.as_ptr() }.hint.as_deref()
    }

    fn pointer(&mut self, what: Pointer, x: i32, y: i32, mods: Mods, desk: &mut Desk) -> Took {
        self.hears(format!("{what:?} {x},{y}{}", if mods.shift { " shift" } else { "" }), desk)
    }

    fn cursor(&self, _: i32, _: i32, _: &Shown) -> Option<Cursor> {
        self.0.borrow().cursor
    }

    fn wheel(&mut self, x: i32, y: i32, delta: i32, mods: Mods, desk: &mut Desk) -> Took {
        self.hears(format!("wheel {x},{y} {delta}{}", if mods.ctrl { " ctrl" } else { "" }), desk)
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: bool, desk: &mut Desk) -> Took {
        self.hears(format!("{key:?}{}{}", if mods.ctrl { " ctrl" } else { "" }, if repeat { " again" } else { "" }), desk)
    }

    /// Stops what it is busy with, else closes; `takes` or not.
    fn escape(&mut self, desk: &mut Desk) -> Took {
        self.hears("escape".into(), desk);
        if !std::mem::take(&mut self.0.borrow_mut().busy) {
            desk.close();
        }
        Took::Yes
    }

    fn dropped(&mut self, files: &[PathBuf], desk: &mut Desk) -> Took {
        let at = desk.win.pointer().map_or(String::new(), |(x, y)| format!(" at {x},{y}"));
        self.hears(format!("dropped {}{at}", files.len()), desk)
    }

    fn news(&mut self, news: News, desk: &mut Desk) {
        let of = desk.picture.filter(|_| matches!(news, News::Picture | News::Loaded)).map(|p| {
            let (h, name) = (p.header(), p.header().path.file_name().unwrap().to_string_lossy().into_owned());
            assert_eq!((h.width, h.height), (desk.shown.width, desk.shown.height));
            assert_eq!(p.frame.width(), h.width);
            assert!(p.colour.is_none());
            let stands_in = if p.stand_in == StandIn::No { String::new() } else { format!(", {:?}", p.stand_in) };
            format!(" {name} page {} of {}, loaded: {}{stands_in}", h.asked.page, h.pages, p.loaded)
        });
        let of = match news {
            News::Opening => Some(format!(": {}", desk.opening)),
            News::StandIn => desk.picture.map(|p| format!(": {:?}", p.stand_in)),
            _ => of,
        };
        self.hears(format!("{news:?}{}", of.unwrap_or_default()), desk);
    }

    fn tick(&mut self, desk: &mut Desk) {
        // (Once: whoever wants another says when.)
        self.0.borrow_mut().due = None;
        self.hears("tick".into(), desk);
    }

    fn due(&self) -> Option<Instant> {
        self.0.borrow().due
    }

    fn told(&mut self, told: Told, desk: &mut Desk) {
        let what = match told {
            Told::Answer(a) => format!("{a:?}"),
            Told::Window(w) => {
                self.0.borrow_mut().window = w;
                format!("window: {}", w.is_some())
            }
            Told::Choice(c) => format!("{c:?}"),
            Told::Done(ok) => format!("done: {ok}"),
        };
        self.hears(what, desk);
    }

    fn busy(&self) -> bool {
        self.0.borrow().busy
    }

    fn closing(&mut self, desk: &mut Desk) -> bool {
        self.hears("closing".into(), desk);
        let s = self.0.borrow();
        !s.busy && !s.stays
    }

    fn settings(&self) -> Vec<Section> {
        self.0.borrow().settings.clone()
    }
}

impl Drop for Dummy {
    fn drop(&mut self) {
        let mut s = self.0.borrow_mut();
        s.heard.push("gone".into());
        if let Some(w) = s.window.take().filter(|_| !s.page.borrow().closed) {
            w.close();
        }
    }
}

/// What is in its second window.
#[derive(Default)]
struct Page {
    closed: bool,
    drawn: u32,
}

impl Second for Page {
    fn draw(&mut self, buf: &mut BackBuffer, part: Rect) {
        self.drawn += 1;
        buf.fill(part, GREEN);
    }

    fn hear(&mut self, event: Event) {
        self.closed |= event == Event::Closed;
    }
}

// ------------------------------------------------------------------ the viewer

/// `1.tif` (red) on the screen, `2.tif` (green) and `3.tif` (blue) beside it.
fn viewer_at(test: &str, client: (i32, i32), dpi: u32) -> (Viewer, PathBuf) {
    let dir = pictures(&format!("tools-{test}"), &[("1.tif", 2000, 1000, RED), ("2.tif", 300, 200, GREEN), ("3.tif", 1200, 1500, BLUE)]);
    let v = Viewer::open_at(Some(dir.join("1.tif")), client, dpi);
    v.until_shown("1.tif");
    (v, dir)
}

fn viewer(test: &str) -> (Viewer, PathBuf) {
    viewer_at(test, (900, 641), 96)
}

fn open(v: &Viewer, set: impl FnOnce(&mut State)) -> (u32, Rc<RefCell<State>>) {
    let (tool, state) = dummy(set);
    let id = v.app(|a| a.open_tool(tool));
    quiet(v);
    state.borrow_mut().heard.clear();
    (id, state)
}

/// Until nothing waits.
fn quiet(v: &Viewer) {
    assert!(v.win.run(Duration::from_secs(20), || v.win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())));
}

/// What it heard since last asked.
fn heard(s: &Rc<RefCell<State>>) -> Vec<String> {
    std::mem::take(&mut s.borrow_mut().heard)
}

fn next(s: &Rc<RefCell<State>>, f: impl FnOnce(&mut Desk) + 'static) {
    s.borrow_mut().then = Some(Box::new(f));
}

fn layout(v: &Viewer) -> Layout {
    v.app(|a| a.layout)
}

fn view(v: &Viewer) -> View {
    v.app(|a| a.view)
}

fn middle(r: Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

fn half(c: [u8; 3]) -> [u8; 3] {
    c.map(|v| v / 2)
}

fn button(v: &Viewer, act: Act) -> (i32, i32) {
    let i = TOOLBAR.iter().position(|b| b.act == Some(act)).unwrap();
    v.app(|a| middle(a.chrome.buttons[i]))
}

fn timers(win: Win) -> Vec<usize> {
    let mut ids: Vec<usize> = win.seen(|s| s.timers.iter().map(|t| t.0).collect());
    ids.sort();
    ids
}

// ------------------------------------------------------------------- the tests

/// Each event reaches the tool; one it takes the viewer does nothing about,
/// and one it lets through has its effect of always.
#[test]
fn every_event_comes_and_can_be_stopped() {
    let (v, dir) = viewer("events");
    let win = v.win;
    let (_, s) = open(&v, |_| ());
    let (x, y) = middle(layout(&v).canvas);
    let fit = view(&v);
    let back = || {
        v.app(|a| {
            a.hide_arrows();
            a.arrows.iter_mut().for_each(|a| *a = crate::viewer::arrows::Arrow::new(a.step));
            a.apply_view(fit)
        });
        quiet(&v);
    };
    for takes in [true, false] {
        s.borrow_mut().takes = takes;
        let through = !takes;
        // The pointer: its move brings the arrows and the pixel label.
        v.app(|a| a.chrome.texts.pixel.clear());
        moved(win, x, y, false, NONE);
        assert_eq!(heard(&s), [format!("Move {x},{y}")]);
        assert_eq!(v.app(|a| (a.arrows[0].visible, a.chrome.texts.pixel.is_empty())), (through, takes));
        back();
        // A press moves the picture; the moves that follow belong to whoever has it.
        pressed(win, x, y, true, SHIFT);
        assert_eq!(heard(&s), [format!("Press {x},{y} shift")]);
        assert_eq!((v.app(|a| a.drag.is_some()), win.seen(|s| s.captured)), (through, true));
        moved(win, x + 30, -40, true, NONE);
        assert_eq!(heard(&s), if takes { vec![format!("Move {},-40", x + 30)] } else { vec![] });
        released(win, x + 30, -40, true, NONE);
        assert_eq!(heard(&s).first().cloned(), takes.then(|| format!("Release {},-40", x + 30)));
        assert_eq!((v.app(|a| a.drag.is_some()), win.seen(|s| s.captured)), (false, false));
        // (A fitted picture stays where it is.)
        assert_eq!(view(&v), View { fitted: takes, ..fit });
        back();
        heard(&s);
        double_clicked(win, x, y, NONE);
        assert_eq!(heard(&s), [format!("DoubleClick {x},{y}")]);
        assert_eq!((view(&v) != fit, win.seen(|s| s.captured)), (through, takes));
        released(win, x, y, true, NONE);
        back();
        heard(&s);
        wheel(win, x, y, 120, CTRL);
        assert_eq!(heard(&s), [format!("wheel {x},{y} 120 ctrl")]);
        assert_eq!(view(&v) != fit, through);
        back();
        // The keys.
        assert!(key(win, Key::Char('1'), NONE, false));
        assert_eq!(heard(&s), ["Char('1')"]);
        assert_eq!(view(&v).zoom == 1.0, through);
        back();
        assert!(key(win, Key::Right, NONE, false) && heard(&s) == ["Right"]);
        assert_eq!(key(win, Key::Tab, NONE, false), takes, "no panel to go to");
        assert_eq!(key(win, Key::Enter, NONE, false), takes);
        assert!(key(win, Key::Char('o'), CTRL, false));
        assert_eq!(win.seen(|s| std::mem::take(&mut s.asked).len()), through as usize, "the open dialog");
        assert_eq!(heard(&s), ["Tab", "Enter", "Char('o') ctrl"]);
        assert!(key(win, Key::PageDown, NONE, false));
        assert_eq!(v.app(|a| a.pending_path.is_some()), through);
        v.until_shown(if takes { "1.tif" } else { "2.tif" });
        let there = |name: &str, n: bool| format!("{name} page 0 of 1, loaded: {n}");
        let news = heard(&s);
        assert_eq!(news[0], "PageDown");
        if through {
            assert_eq!(
                news[1..],
                ["Opening: true".into(), format!("Picture {}", there("2.tif", false)), format!("Loaded {}", there("2.tif", true))]
            );
        }
        // Files dropped, and where.
        win.seen(|s| s.pointer = Some((x, y)));
        dropped(vec![dir.join("1.tif"), dir.join("3.tif")]);
        win.seen(|s| s.pointer = None);
        assert_eq!(heard(&s)[..], [format!("dropped 2 at {x},{y}"), "Opening: true".into()][..2 - takes as usize]);
        assert_eq!(v.app(|a| a.pending_path.is_some()), through);
        v.until_shown("1.tif");
        heard(&s);
    }
    // A thread's message, its own time, another DPI, the program in front.
    s.borrow_mut().takes = true;
    std::thread::scope(|t| {
        t.spawn(|| assert!(win.post(Msg::Tool)));
    });
    quiet(&v);
    assert_eq!(heard(&s), ["tick"]);
    next(&s, |_| ());
    s.borrow_mut().due = Some(Instant::now() + Duration::from_millis(20));
    message(win, Msg::Tool); // (It hears something: only then is it asked for its time.)
    s.borrow_mut().due = Some(Instant::now() + Duration::from_millis(20));
    front_changed();
    assert_eq!(heard(&s), ["tick", "Front"]);
    v.until("its time", |_| !s.borrow().heard.is_empty());
    assert_eq!(heard(&s), ["tick"]);
    win.say_dpi(144, Some([0, 0, 1350, 960]));
    assert_eq!(heard(&s), ["Layout", "Dpi"]);
    assert_eq!((s.borrow().shown.dpi, s.borrow().shown.canvas), (144, layout(&v).canvas));
    // The same size again (back from being minimised) is told, too.
    sized(win);
    assert_eq!(heard(&s), ["Layout"]);
    // The pointer taken away while held, and leaving the window.
    let (x, y) = middle(layout(&v).canvas);
    pressed(win, x, y, true, NONE);
    win.capture(false);
    assert_eq!(heard(&s), [format!("Press {x},{y}"), "Lost".into()]);
    released(win, x, y, true, NONE);
    capture_lost();
    assert!(heard(&s).is_empty());
    moved(win, x, y, false, NONE);
    left();
    left();
    assert_eq!(heard(&s), [format!("Move {x},{y}"), "Left".into()]);
    // It goes with the picture's window still there.
    next(&s, |d| d.close());
    message(win, Msg::Tool);
    assert_eq!(heard(&s), ["tick", "gone"]);
    assert!(!v.app(|a| a.tools.any() || a.tools.over.is_some()));
    v.end(dir);
}

/// A key held: a tool hears that the system sends it again; the viewer's own
/// keys go on as they always have, but an Esc held is one step only.
#[test]
fn a_key_held() {
    let (v, dir) = viewer("repeat");
    let win = v.win;
    let (_, s) = open(&v, |s| s.takes = true);
    let hold = |k: Key| [false, true, true].map(|repeat| key(win, k, NONE, repeat));
    assert_eq!(hold(Key::Char(' ')), [true; 3]);
    assert_eq!(heard(&s), ["Char(' ')", "Char(' ') again", "Char(' ') again"]);
    // Let through: 1.5 times nearer with each, and a page with each.
    s.borrow_mut().takes = false;
    let fit = view(&v).zoom;
    assert_eq!(hold(Key::Char('+')), [true; 3]);
    assert!((view(&v).zoom - fit * 1.5f64.powi(3)).abs() < 1e-9);
    assert_eq!(heard(&s), ["Char('+')", "Char('+') again", "Char('+') again"]);
    let token = v.app(|a| a.opener.token());
    assert_eq!(hold(Key::PageDown), [true; 3]);
    assert!(v.app(|a| a.opener.token()) > token + 1);
    v.until("the last one", |a| a.pending_path.is_none() && a.loaded.is_some());
    // Esc held stops the save, and leaves the tool open; and out of full
    // screen it doesn't stop the save either.
    assert!(key(win, Key::F11, NONE, false));
    s.borrow_mut().busy = true;
    heard(&s);
    assert_eq!(hold(Key::Escape), [true; 3]);
    assert!(!v.app(|a| a.full) && s.borrow().busy);
    assert_eq!(hold(Key::Escape), [true; 3]);
    assert!(!s.borrow().busy && v.app(|a| a.tools.open.len()) == 1);
    assert_eq!(heard(&s).iter().filter(|h| *h == "escape").count(), 1);
    assert_eq!(hold(Key::Escape), [true, false, false]);
    assert_eq!(heard(&s).last().unwrap(), "gone");
    v.end(dir);
}

/// The pointer held by a tool: whatever else happens, it has it to the release.
#[test]
fn the_pointer_held() {
    let (v, dir) = viewer("held");
    let win = v.win;
    let (id, s) = open(&v, |s| s.takes = true);
    let (x, y) = middle(layout(&v).canvas);
    let captured = || win.seen(|s| s.captured);
    pressed(win, x, y, true, NONE);
    // Another button, over the picture and over the toolbar, does nothing.
    let (bx, by) = button(&v, Act::Next);
    for (x, y) in [(x, y), (bx, by)] {
        pressed(win, x, y, false, NONE);
        released(win, x, y, false, NONE);
        assert!(captured() && v.app(|a| a.drag.is_none() && a.chrome.texts.down.is_none()));
    }
    // Over the toolbar it is the tool's all the same; no button gets hot.
    moved(win, bx, by, true, NONE);
    assert_eq!(v.app(|a| a.chrome.texts.hot), None);
    released(win, bx, by, true, NONE);
    assert_eq!(heard(&s), [format!("Press {x},{y}"), format!("Move {bx},{by}"), format!("Release {bx},{by}")]);
    assert!(!captured() && v.app(|a| a.pending_path.is_none()));
    // It closes while it has it: the release is nobody's, not a click elsewhere.
    pressed(win, x, y, true, NONE);
    v.app(|a| a.close_tool(id));
    moved(win, bx, by, true, NONE);
    released(win, bx, by, true, NONE);
    assert!(!captured() && v.app(|a| a.pending_path.is_none() && a.tools.held.is_none() && a.drag.is_none()));
    // Another button moves the picture: a tool hears nothing until it is up.
    let (_, s) = open(&v, |s| s.takes = true);
    v.app(|a| a.change_view(|v, g| v.set_zoom(2.0, None, g)));
    let cx = view(&v).cx;
    pressed(win, x, y, false, NONE);
    moved(win, x + 50, y, true, NONE);
    pressed(win, x + 50, y, true, NONE);
    assert_eq!((view(&v).cx, cursor()), (cx - 25.0, Some(Cursor::Grab)));
    released(win, x + 50, y, false, NONE);
    assert!(heard(&s).is_empty() && !captured());
    v.end(dir);
}

/// The panel: its place, the canvas beside it, the picture fitted anew, and
/// everything as it was once it is closed.
#[test]
fn the_panel_and_the_picture_beside_it() {
    for (dpi, maximised) in [(96, false), (144, true), (192, false)] {
        let px = |n: i32| scaled(n as f64, dpi);
        let (v, dir) = viewer_at("panel", (px(1100), px(700)), dpi);
        let win = v.win;
        win.seen(|s| s.maximised = maximised);
        sized(win);
        v.app(|a| a.refresh_chrome(true));
        quiet(&v);
        let (before, first) = (layout(&v), view(&v));
        let shot = || win.seen(|s| s.shown.clone());
        let pixels = shot();
        let what = format!("{dpi} dpi, maximised: {maximised}");
        let fitted = |v: &Viewer| v.app(|a| a.view == View::fitted(&a.geom().unwrap()));

        let (id, s) = open(&v, |s| s.width = Some(WIDTH));
        let l = layout(&v);
        let c = before.canvas;
        assert_eq!((l.toolbar, l.status), (before.toolbar, before.status), "{what}");
        assert_eq!(l.panel, Rect { x: c.w - px(357), w: px(357), ..c }, "{what}");
        assert_eq!(l.canvas, Rect { w: c.w - px(357) - px(6), ..c }, "{what}");
        assert_eq!((s.borrow().shown.panel, s.borrow().shown.canvas), (l.panel, l.canvas));
        assert!(fitted(&v) && view(&v).zoom < first.zoom, "{what}");
        let (x, y) = middle(l.canvas);
        assert_eq!(v.colour_at(x, y), half(RED), "{what}");
        assert_eq!(v.colour_at(l.canvas.w - 1, y), half(CANVAS), "{what}");
        for (x, colour) in [(l.canvas.w, WINDOW), (l.panel.x - 1, WINDOW), (l.panel.x, YELLOW), (c.w - 1, YELLOW)] {
            for y in [c.y, y, c.y + c.h - 1] {
                assert_eq!(v.colour_at(x, y), colour, "{what}, {x},{y}");
            }
        }

        // Full screen keeps it, from the top edge to the bottom.
        assert!(key(win, Key::F11, NONE, false));
        let (w, h) = win.client();
        let l = layout(&v);
        assert_eq!(l.panel, Rect { x: w - px(357), y: 0, w: px(357), h }, "{what}");
        assert_eq!(l.canvas, Rect { x: 0, y: 0, w: w - px(363), h }, "{what}");
        assert!(fitted(&v));
        assert_eq!((v.colour_at(w - 1, 0), v.colour_at(l.panel.x - 1, h - 1)), (YELLOW, WINDOW), "{what}");
        assert!(key(win, Key::F11, NONE, false));

        // A window too narrow for both: the canvas keeps 320, then the panel 68.
        for (client, canvas, panel) in [(683, 320, 357), (682, 320, 356), (500, 320, 174), (394, 320, 68), (300, 226, 68), (74, 0, 68), (60, 0, 54), (4, 0, 0)] {
            win.seen(|s| s.client = (px(client), px(400)));
            sized(win);
            let l = layout(&v);
            assert_eq!((l.canvas.w, l.panel.w), (px(canvas), px(panel)), "{what}, {client} wide");
            assert!(l.panel.w == 0 || l.panel.x + l.panel.w == px(client));
            assert!(fitted(&v), "{what}, {client} wide");
            if panel > 0 && canvas > 0 {
                assert_eq!((v.colour_at(l.panel.x, c.y), v.colour_at(l.panel.x - 1, c.y)), (YELLOW, WINDOW));
            }
        }
        win.seen(|s| s.client = (px(1100), px(700)));
        sized(win);

        // Closed: not one pixel is another than before.
        v.app(|a| a.close_tool(id));
        quiet(&v);
        assert_eq!((layout(&v), view(&v)), (before, first), "{what}");
        assert!(shot() == pixels, "{what}");
        assert_eq!(heard(&s).last().unwrap(), "gone");

        // A view of the user's own stays, but for its middle.
        v.app(|a| a.change_view(|v, g| v.set_zoom(1.5, None, g)));
        let (id, s) = open(&v, |s| s.width = Some(WIDTH));
        assert_eq!((view(&v).zoom, view(&v).fitted), (1.5, false));
        // Another width, when it says so.
        s.borrow_mut().width = Some(100.0);
        quiet(&v);
        assert_eq!(layout(&v).panel.w, px(357));
        next(&s, |d| d.relayout());
        message(win, Msg::Tool);
        assert_eq!((layout(&v).panel.w, heard(&s)), (px(100), vec!["tick".to_string(), "Layout".into()]));
        s.borrow_mut().width = None;
        next(&s, |d| d.relayout());
        message(win, Msg::Tool);
        assert_eq!(layout(&v), before);
        v.app(|a| a.close_tool(id));
        v.end(dir);
    }
}

/// The keyboard goes to the panel and back: by a click, by Tab, by the tool.
#[test]
fn the_keyboard_between_panel_and_picture() {
    let (v, dir) = viewer("focus");
    let win = v.win;
    let (_, panel) = open(&v, |s| s.width = Some(WIDTH));
    let (_, over) = open(&v, |_| ());
    let l = layout(&v);
    let ((px, py), (cx, cy)) = (middle(l.panel), middle(l.canvas));
    let here = || panel.borrow().in_panel;
    let focus = |back: bool| format!("Focus {{ back: {back} }}");
    // A click there; what is over the picture hears nothing of the panel.
    pressed(win, px, py, true, NONE);
    released(win, px, py, true, NONE);
    assert!(here() && heard(&panel) == [focus(false), format!("Press {px},{py}")]);
    assert!(heard(&over).is_empty() && v.app(|a| a.drag.is_none()));
    // The panel is asked first now, before the one on top; then the viewer.
    panel.borrow_mut().takes = true;
    assert!(key(win, Key::Char('1'), NONE, false));
    assert!(heard(&panel) == ["Char('1')"] && heard(&over).is_empty() && view(&v).fitted);
    panel.borrow_mut().takes = false;
    assert!(key(win, Key::Char('1'), NONE, false));
    assert!(heard(&panel) == ["Char('1')"] && heard(&over) == ["Char('1')"] && !view(&v).fitted);
    // A click on the picture, with any button: back to it.
    pressed(win, cx, cy, false, NONE);
    released(win, cx, cy, false, NONE);
    assert!(!here() && heard(&panel) == [focus(false)]);
    over.borrow_mut().takes = true;
    assert!(key(win, Key::Left, NONE, false) && heard(&panel).is_empty() && heard(&over) == ["Left"]);
    over.borrow_mut().takes = false;
    // Tab, and Shift+Tab, into it and out again.
    for (mods, back) in [(NONE, false), (SHIFT, true), (SHIFT, true), (NONE, false)] {
        let was = here();
        assert!(key(win, Key::Tab, mods, false));
        assert_eq!((here(), heard(&panel)), (!was, vec!["Tab".into(), focus(back)]));
    }
    // The tool gives it away itself; a panel that goes doesn't keep it.
    next(&panel, |d| d.focus(true));
    message(win, Msg::Tool);
    assert!(here() && v.app(|a| a.tools.keys.is_some()));
    next(&panel, |d| d.close());
    message(win, Msg::Tool);
    assert!(v.app(|a| a.tools.keys.is_none()));
    assert!(!key(win, Key::Tab, NONE, false));
    // Neither the wheel nor a click over a panel does anything to the picture.
    let (_, panel) = open(&v, |s| s.width = Some(WIDTH));
    let at = view(&v);
    wheel(win, px, py, 120, NONE);
    double_clicked(win, px, py, NONE);
    moved(win, px, py, false, NONE);
    assert_eq!((view(&v), v.app(|a| a.arrows[0].visible)), (at, false));
    assert_eq!(heard(&panel), [format!("wheel {px},{py} 120"), focus(false), format!("DoubleClick {px},{py}"), format!("Move {px},{py}")]);
    v.end(dir);
}

/// While a tool is busy nothing else is opened, by whatever way, and nothing said.
#[test]
fn busy() {
    let (v, dir) = viewer("busy");
    let win = v.win;
    let (_, s) = open(&v, |s| s.busy = true);
    let line = v.app(|a| a.chrome.texts.msg.clone());
    let (bx, by) = button(&v, Act::Next);
    let two = dir.join("2.tif");
    let tries = |v: &Viewer| {
        for k in [Key::PageDown, Key::PageUp] {
            assert!(key(win, k, NONE, false));
        }
        assert!(key(win, Key::Char('o'), CTRL, false));
        pressed(win, bx, by, true, NONE);
        released(win, bx, by, true, NONE);
        dropped(vec![two.clone()]);
        let two = two.clone();
        next(&s, |d| d.open(two));
        message(win, Msg::Tool);
        next(&s, |d| d.open_page(0));
        message(win, Msg::Tool);
        v.app(|a| a.pending_path.is_some())
    };
    let token = v.app(|a| a.opener.token());
    assert!(!tries(&v));
    assert_eq!((v.app(|a| a.opener.token()), win.seen(|s| s.asked.len())), (token, 0));
    assert_eq!(v.app(|a| a.chrome.texts.msg.clone()), line);
    assert!(!heard(&s).iter().any(|h| h.starts_with("dropped")));
    // The picture itself is moved as ever.
    assert!(key(win, Key::Char('1'), NONE, false) && view(&v).zoom == 1.0);
    // The window stays, too, until it is done.
    win.close();
    quiet(&v);
    assert!(!win.seen(|s| s.closed) && !closing());
    s.borrow_mut().busy = false;
    assert!(tries(&v));
    assert_eq!(win.seen(|s| s.asked.len()), 1);
    v.until("the last one asked for", |a| a.pending_path.is_none() && a.loaded.is_some());
    assert!(closing());
    v.end(dir);
}

/// The window is asked to close: the tool says no, has its question asked
/// (outside every handler), and closes the window itself: at once, or later.
#[test]
fn closing_asks() {
    let (v, dir) = viewer("closing");
    let win = v.win;
    let question = || Ask::Message { title: "Save".into(), text: "Stop it?".into(), buttons: Buttons::YesNo, error: false };
    let (_, s) = open(&v, |s| s.stays = true);
    let try_it = |answer: Answer| {
        win.seen(|s| s.answers.push_back(answer));
        next(&s, move |d| d.ask(question()));
        win.close();
    };
    try_it(Answer::No);
    quiet(&v);
    assert_eq!(win.seen(|s| std::mem::take(&mut s.asked)), [question()]);
    assert_eq!((win.seen(|s| s.modal.take()), v.app(|a| a.modal)), (Some(true), false), "known to the viewer meanwhile");
    assert_eq!(heard(&s), ["closing", "tick", "No"]);
    assert!(!win.seen(|s| s.closed) && win.seen(|s| s.places) == 0);
    // While its question is up the window can't be closed past it.
    let asked = Rc::new(RefCell::new(None));
    let a = asked.clone();
    next(&s, move |d| {
        d.outside(Box::new(move |_| {
            *a.borrow_mut() = Some(closing());
            Told::Done(true)
        }))
    });
    message(win, Msg::Tool);
    assert_eq!((*asked.borrow(), heard(&s)), (Some(false), vec!["tick".to_string(), "done: true".into()]));
    // Yes: it is done with, and the window goes by the tool's hand.
    try_it(Answer::Yes);
    let w = s.clone();
    v.until("the answer", |_| s.borrow().heard.contains(&"Yes".to_string()));
    w.borrow_mut().stays = false;
    next(&s, |d| d.close_window());
    message(win, Msg::Tool);
    assert!(!win.run(Duration::from_secs(20), || false));
    assert!(win.seen(|s| s.closed && s.places == 1));
    v.end(dir);
}

/// Esc: out of full screen, then the save that runs, then the crop tool,
/// whichever of them is on top.
#[test]
fn the_order_of_esc() {
    let (v, dir) = viewer("esc");
    let win = v.win;
    for save_on_top in [false, true] {
        let kinds: [fn(&mut State); 2] = [|s| s.busy = true, |_| ()];
        let (a, b) = if save_on_top {
            let crop = open(&v, kinds[1]).1;
            (open(&v, kinds[0]).1, crop)
        } else {
            (open(&v, kinds[0]).1, open(&v, kinds[1]).1)
        };
        assert!(key(win, Key::F11, NONE, false));
        heard(&a);
        heard(&b);
        let esc = || assert!(key(win, Key::Escape, NONE, false));
        esc();
        assert!(!v.app(|a| a.full) && a.borrow().busy);
        assert_eq!((heard(&a), heard(&b)), (vec!["Escape".to_string(), "Layout".into()], vec!["Escape".to_string(), "Layout".into()]));
        esc();
        assert!(!a.borrow().busy);
        assert_eq!((heard(&a), heard(&b)), (vec!["Escape".to_string(), "escape".into()], vec!["Escape".to_string()]));
        // (Neither is busy: the topmost first.)
        esc();
        assert_eq!(heard(if save_on_top { &a } else { &b }).last().unwrap(), "gone");
        esc();
        assert_eq!(heard(if save_on_top { &b } else { &a }).last().unwrap(), "gone");
        assert!(!key(win, Key::Escape, NONE, false), "the system's");
    }
    // What is open within a tool goes first, in full screen too.
    let (_, s) = open(&v, |s| s.takes = true);
    assert!(key(win, Key::F11, NONE, false) && !v.app(|a| a.full), "taken by the tool");
    v.app(|a| a.want_full = true);
    crate::viewer::app_events::after(win);
    assert!(key(win, Key::Escape, NONE, false) && v.app(|a| a.full));
    s.borrow_mut().takes = false;
    assert!(key(win, Key::Escape, NONE, false) && !v.app(|a| a.full));
    v.end(dir);
}

/// The tool's second window, opened from the place in `after`, and gone in
/// every order.
#[test]
fn a_second_window_of_a_tool() {
    let (v, dir) = viewer("second");
    let win = v.win;
    let ask_for = |s: &Rc<RefCell<State>>| {
        let page = s.borrow().page.clone();
        next(s, move |d| d.second("Preview".into(), (640, 480), page));
        message(win, Msg::Tool);
    };
    let closed = |s: &Rc<RefCell<State>>| s.borrow().page.borrow().closed;
    // It closes itself; the tool lives on, and then goes.
    let (id, s) = open(&v, |_| ());
    ask_for(&s);
    let w = s.borrow().window.expect("a window");
    assert_eq!((w.client(), w.title_now()), ((640, 480), "Preview".into()));
    assert_eq!(heard(&s), ["tick", "window: true"]);
    assert!(v.app(|a| !a.modal), "the viewer goes on meanwhile");
    assert!(win.run(Duration::from_secs(20), || s.borrow().page.borrow().drawn > 0));
    assert!(key(win, Key::PageDown, NONE, false));
    v.until_shown("2.tif");
    w.close();
    quiet(&v);
    assert!(win.run(Duration::from_secs(20), || closed(&s)) && w.seen(|s| s.closed));
    v.app(|a| a.close_tool(id));
    quiet(&v);
    // The tool goes first, and takes it along.
    let (id, s) = open(&v, |_| ());
    ask_for(&s);
    let w = s.borrow().window.unwrap();
    v.app(|a| a.close_tool(id));
    assert!(win.run(Duration::from_secs(20), || closed(&s)) && w.seen(|s| s.closed));
    // The tool has gone before the window is there: nobody would close it.
    let (_, s) = open(&v, |_| ());
    let page = s.borrow().page.clone();
    next(&s, move |d| {
        d.second("Preview".into(), (640, 480), page);
        d.close();
    });
    message(win, Msg::Tool);
    assert!(heard(&s) == ["tick", "gone"] && s.borrow().window.is_none());
    assert!(win.run(Duration::from_secs(20), || closed(&s)));
    // The viewer's window goes first, with both open.
    let (_, s) = open(&v, |_| ());
    ask_for(&s);
    let w = s.borrow().window.unwrap();
    win.close();
    assert!(!win.run(Duration::from_secs(20), || false));
    assert!(win.seen(|s| s.closed) && w.seen(|s| s.closed) && closed(&s));
    v.end(dir);
}

/// `[export]` and `[preview]`: read when the tool asks, and written when the
/// window closes; what nobody here knows stays in the file.
#[test]
fn settings_there_and_back() {
    let (v, dir) = viewer("settings");
    let ini = dir.join("window.ini");
    let lines = |all: &[(&str, &str)]| all.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
    std::fs::write(
        &ini,
        "; mine\n[view]\nfade=windows\n[export]\nformat=png\nquality/jpeg=71\nquality/HOLOGRAM=3\nshape=round\n\
         [preview]\nside=true\nzoom=2\n[later]\na=b\n",
    )
    .unwrap();
    placement::FOLDER.set(Some(dir.clone()));
    let model = Rc::new(RefCell::new(Model::default()));
    let (id, s) = open(&v, |_| ());
    let (m, side) = (model.clone(), Rc::new(RefCell::new(Vec::new())));
    let seen = side.clone();
    next(&s, move |d| {
        d.settings("export").iter().for_each(|(k, v)| m.borrow_mut().restore(k, v));
        *seen.borrow_mut() = d.settings("preview");
    });
    message(v.win, Msg::Tool);
    assert_eq!(model.borrow().format.key, "png");
    assert_eq!(*side.borrow(), lines(&[("side", "true"), ("zoom", "2")]));
    // Changed by the user, and the tool closed: the next one gets the new ones.
    model.borrow_mut().restore("format", "tiff");
    model.borrow_mut().restore("quality/jpeg", "88");
    s.borrow_mut().settings = vec![("export", model.borrow().settings()), ("preview", lines(&[("side", "false")]))];
    v.app(|a| a.close_tool(id));
    assert!(std::fs::read_to_string(&ini).unwrap().contains("format=png"), "written at the end only");
    let (_, s) = open(&v, |_| ());
    let again = Rc::new(RefCell::new(Model::default()));
    let m = again.clone();
    next(&s, move |d| d.settings("export").iter().for_each(|(k, v)| m.borrow_mut().restore(k, v)));
    message(v.win, Msg::Tool);
    assert_eq!(again.borrow().settings(), model.borrow().settings());
    // The window closes with the second one open, which has less to say; in
    // full screen its place is not saved, but these are.
    s.borrow_mut().settings = vec![("preview", lines(&[("side", "true")]))];
    let place = Saved { normal: Rect { x: 10, y: 20, w: 800, h: 600 }, maximized: false, dpi: 96 };
    v.win.seen(|s| s.place = Some(place));
    assert!(key(v.win, Key::F11, NONE, false) && closing());
    let export = model.borrow().settings().iter().map(|(k, v)| format!("{k}={v}\n")).collect::<String>();
    assert!(export.contains("format=tiff\n") && export.contains("quality/jpeg=88\n"), "{export}");
    let want = format!(
        "; mine\n[view]\nfade=windows\n[export]\n{export}quality/HOLOGRAM=3\nshape=round\n[preview]\nside=true\nzoom=2\n[later]\na=b\n"
    );
    assert_eq!(std::fs::read_to_string(&ini).unwrap(), want);
    // Out of it, with the place.
    assert!(key(v.win, Key::F11, NONE, false) && closing());
    assert_eq!(std::fs::read_to_string(&ini).unwrap(), placement::render(&want, &place));
    placement::FOLDER.set(None);
    v.end(dir);
}

/// Nothing runs for the tools while none is open, nor while an open one waits.
#[test]
fn no_tool_no_cost() {
    let (v, dir) = viewer("idle");
    let win = v.win;
    // (Never one open: nothing was allocated for them.)
    let empty = v.app(|a| {
        let t = &a.tools;
        (t.open.capacity(), t.jobs.capacity(), t.given.capacity(), t.stale.borrow().capacity(), t.over.is_some())
    });
    assert_eq!(empty, (0, 0, 0, 0, false));
    // (The first frame's timer has its 30 ms. The picture's zoom levels are built
    // when a view first needs them, and the window is told when they are in.)
    let settle = || {
        v.until("no timer", |_| timers(win).is_empty());
        v.until("the levels", |a| a.picture.as_ref().and_then(|p| p.levels.as_ref()).is_none_or(|l| !l.wanted() || l.all_in()));
        while win.run(Duration::from_millis(100), || !win.seen(|s| s.posted.is_empty())) {
            quiet(&v);
        }
    };
    settle();
    let idle = timers(win);
    let still = |v: &Viewer| {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let paints = win.seen(|s| s.paints);
            if !win.run(Duration::from_millis(60), || !win.seen(|s| s.posted.is_empty())) {
                assert_eq!(win.seen(|s| s.paints), paints);
                break;
            }
            // (The window's own once more after its first frame, by a thread
            // that a busy PC lets run much later; no tool can ask for one.)
            let posted = win.seen(|s| s.posted.iter().map(|p| format!("{p:?}")).collect::<Vec<_>>());
            assert!(posted.iter().all(|p| p == "Msg(Repaint)") && Instant::now() < end, "{posted:?}");
            quiet(v);
        }
        assert_eq!(timers(win), idle);
        v.app(|a| a.tools.armed.is_none())
    };
    assert!(still(&v));
    let (id, s) = open(&v, |s| s.width = Some(WIDTH));
    settle();
    assert!(still(&v) && heard(&s).is_empty());
    // One timer, once, for the time asked for; moving the pointer doesn't put it off.
    let due = Instant::now() + Duration::from_millis(80);
    s.borrow_mut().due = Some(due);
    front_changed();
    s.borrow_mut().due = Some(due);
    front_changed();
    let at = || win.seen(|s| s.timers.iter().find(|t| t.0 == TOOL_TIMER).map(|t| t.2));
    let set = at().expect("the timer");
    let (x, y) = middle(layout(&v).panel);
    moved(win, x, y, false, NONE);
    left();
    assert_eq!(at(), Some(set));
    heard(&s);
    v.until("its time", |_| !s.borrow().heard.is_empty());
    assert!(Instant::now() + Duration::from_millis(3) >= due);
    assert!(still(&v) && heard(&s) == ["tick"]);
    // It goes while its timer runs.
    s.borrow_mut().due = Some(Instant::now() + Duration::from_secs(5));
    front_changed();
    assert!(at().is_some());
    v.app(|a| a.close_tool(id));
    settle();
    assert!(still(&v) && v.app(|a| a.tools.over.is_none() && a.tools.under.is_none()));
    v.end(dir);
}

/// Drawn anew is what the tool names, and what is new beneath it.
#[test]
fn only_what_is_new_is_drawn() {
    let (v, dir) = viewer("drawing");
    let win = v.win;
    let (_, s) = open(&v, |s| s.width = Some(WIDTH));
    let (_, top) = open(&v, |_| ());
    let l = layout(&v);
    let drawn = |s: &Rc<RefCell<State>>| std::mem::take(&mut s.borrow_mut().drawn);
    drawn(&s);
    drawn(&top);
    let (x, y) = middle(l.canvas);
    let quarter = half(half(RED));
    assert_eq!(v.colour_at(x, y), quarter, "both halve it");
    // A part of the canvas, of the panel, and one across both.
    let (a, b) = (Rect { x: 100, y: 100, w: 30, h: 20 }, Rect { x: l.panel.x + 5, y: 200, w: 40, h: 10 });
    s.borrow_mut().panel = BLUE;
    next(&s, move |d| {
        d.redraw(a);
        d.redraw(b);
    });
    let paints = win.seen(|s| s.paints);
    message(win, Msg::Tool);
    assert_eq!(win.seen(|s| s.paints), paints + 1, "at once, and once");
    assert_eq!((drawn(&s), drawn(&top)), (vec![a, b], vec![a]));
    assert_eq!((v.colour_at(b.x, b.y), v.colour_at(b.x - 1, b.y)), (BLUE, YELLOW));
    s.borrow_mut().panel = YELLOW;
    next(&s, move |d| d.redraw(b));
    message(win, Msg::Tool);
    drawn(&s);
    // (Drawn over a fresh picture each time: no darker.)
    let across = Rect { x: l.canvas.w - 10, y: 200, w: 40, h: 10 };
    for _ in 0..3 {
        next(&top, move |d| d.redraw(across));
        message(win, Msg::Tool);
    }
    let piece = Rect { x: l.canvas.w - 10, y: 200, w: 10, h: 10 };
    let column = Rect { x: l.panel.x, y: 200, w: 40 - 10 - 6, h: 10 };
    assert_eq!((drawn(&s), drawn(&top)), ([piece, column].repeat(3), vec![piece; 3]));
    // Outside the window, on every side of it: nothing, and no harm.
    for (x, y) in [(-50, 100), (950, 100), (100, -500), (100, 700), (900, 641), (i32::MAX, 0)] {
        for (w, h) in [(20, 20), (20, 2000), (40, 0), (-5, 9)] {
            if (x, h) == (100, 2000) && y < 0 {
                continue; // (That one reaches in.)
            }
            next(&s, move |d| d.redraw(Rect { x, y, w, h }));
            message(win, Msg::Tool);
            assert!(drawn(&s).is_empty() && drawn(&top).is_empty(), "{x},{y} {w} x {h}");
        }
    }
    // The toolbar's own look is none of theirs.
    let (bx, by) = button(&v, Act::Fit);
    moved(win, bx, by, false, NONE);
    quiet(&v);
    assert!(drawn(&s).is_empty() && drawn(&top).is_empty());
    // The picture zoomed, dragged and paged under them: as if drawn at once.
    let whole = |v: &Viewer| {
        quiet(v);
        let parts = win.seen(|s| s.shown.clone());
        v.app(|a| {
            a.tools.over = None;
            a.invalidate(None);
        });
        quiet(v);
        let (now, w) = (win.seen(|s| s.shown.clone()).unwrap(), 900);
        let other: Vec<_> = now.chunks(4).zip(parts.unwrap().chunks(4)).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| (i % w, i / w)).collect();
        assert!(other.is_empty(), "{} pixels, from {:?} to {:?}", other.len(), other[0], other.last());
    };
    assert!(key(win, Key::Char('1'), NONE, false));
    whole(&v);
    pressed(win, x, y, true, NONE);
    for d in 1..5 {
        moved(win, x - 7 * d, y + 3 * d, true, NONE);
    }
    released(win, x, y, true, NONE);
    whole(&v);
    // An arrow over them has the tools' pixels beneath it.
    moved(win, x, y, false, NONE);
    v.until("the arrows", |a| a.arrows[0].opacity == 1.0);
    quiet(&v);
    let r = v.app(|a| a.arrow_rects()[0]);
    assert_eq!(v.colour_at(r.x, r.y), quarter, "a corner of its square");
    assert!(key(win, Key::PageDown, NONE, false));
    v.until_shown("2.tif");
    v.app(|a| a.hide_arrows());
    v.until("no arrows", |a| !a.arrows[0].visible);
    whole(&v);
    assert_eq!(v.colour_at(x, y), half(half(GREEN)));
    v.end(dir);
}

/// A film's player: it shows its own pixels in place of the picture's, and
/// goes when another picture comes.
#[test]
fn a_tool_with_the_pictures_pixels() {
    let (v, dir) = viewer("frames");
    let win = v.win;
    let (tool, s) = dummy(|s| (s.draws, s.frame) = (false, Some(BLUE.repeat(2000 * 1000))));
    v.app(|a| a.add_tool(tool, true));
    let (_, over) = open(&v, |s| s.draws = false);
    let (x, y) = middle(layout(&v).canvas);
    // Fitted (levels halved from its pixels), at 100%, and far in.
    for zoom in [None, Some(1.0), Some(9.0)] {
        if let Some(z) = zoom {
            v.app(|a| a.change_view(|v, g| v.set_zoom(z, None, g)));
        }
        quiet(&v);
        assert_eq!(v.colour_at(x, y), BLUE, "{zoom:?}");
    }
    assert!(v.app(|a| a.tools.over.is_none() && a.picture.as_ref().unwrap().levels.as_ref().is_none_or(|l| !l.wanted())));
    moved(win, x, y, false, NONE);
    let label = v.app(|a| a.chrome.texts.pixel.clone());
    assert!(label.contains("10, 60, 220") || label.contains("10 60 220"), "{label}");
    // The next frame, at its time: only the picture is presented again.
    v.app(|a| a.change_view(|v, g| *v = View::fitted(g)));
    quiet(&v);
    s.borrow_mut().frame = Some(GREEN.repeat(2000 * 1000));
    next(&s, |d| d.redraw_frame(Rect { x: 0, y: 0, w: 2000, h: 1000 }));
    let part = v.app(|a| {
        a.tools_tick(false);
        let c = a.layout.canvas;
        let r = a.win.seen(|s| std::mem::take(&mut s.invalid));
        a.invalidate(None);
        (c, r)
    });
    let (c, parts) = part;
    // (And the status line: the pointer lies over a pixel that is another now.)
    let [Some(r), Some(status)] = &parts[..] else { panic!("{parts:?}") };
    assert_eq!(*status, layout(&v).status);
    let label = v.app(|a| a.chrome.texts.pixel.clone());
    assert!(label.contains("20, 180, 60") || label.contains("20 180 60"), "{label}");
    // (A pixel more all around, for the rounding.)
    assert!(r.x == c.x + 9 && r.w == c.w - 18 && r.h <= c.w / 2 && r.y > c.y, "{r:?} of {c:?}");
    quiet(&v);
    assert_eq!((v.colour_at(x, y), v.colour_at(2, y)), (GREEN, CANVAS));
    // Not as many pixels as the picture has: not shown.
    s.borrow_mut().frame = Some(vec![0; 30]);
    next(&s, |d| d.redraw_frame(Rect { x: 0, y: 0, w: 2000, h: 1000 }));
    message(win, Msg::Tool);
    assert_eq!(v.colour_at(x, y), RED);
    // It goes with its picture; the other tool stays, and hears of the new one.
    heard(&s);
    heard(&over);
    assert!(key(win, Key::PageDown, NONE, false));
    v.until_shown("2.tif");
    assert_eq!(heard(&s).last().unwrap(), "gone");
    assert!(heard(&over)[2].starts_with("Picture 2.tif"));
    assert_eq!(v.app(|a| a.tools.open.len()), 1);
    // Closed, it leaves the picture as it is.
    let (tool, _s) = dummy(|s| (s.draws, s.frame) = (false, Some(BLUE.repeat(300 * 200))));
    let id = v.app(|a| a.add_tool(tool, true));
    quiet(&v);
    assert_eq!(v.colour_at(x, y), BLUE);
    v.app(|a| a.close_tool(id));
    quiet(&v);
    assert_eq!(v.colour_at(x, y), GREEN);
    v.end(dir);
}

/// The status line, the loading bar and the buttons that are ticked; and
/// where the arrows and the full-screen bar follow the tools.
#[test]
fn the_strips_the_arrows_and_the_bar() {
    let (v, dir) = viewer("strips");
    let win = v.win;
    let line = || v.app(|a| a.chrome.texts.msg.clone());
    let loaded = line();
    assert!(loaded.starts_with("Loaded"), "{loaded}");
    let checked = || v.app(|a| (a.chrome.texts.checked, a.bar.checked));
    assert_eq!(checked(), (false, false));
    let (_, s) = open(&v, |s| (s.hint, s.button, s.hides_arrows) = (Some("Drag it.".into()), Some(Act::Crop), true));
    assert_eq!((line(), checked()), ("Drag it.".into(), (true, true)));
    let say = |f: fn(&mut Desk)| {
        next(&s, f);
        message(win, Msg::Tool);
    };
    say(|d| d.say(Some("Saved.".into())));
    assert_eq!(line(), "Saved.");
    say(|d| d.say(None));
    assert_eq!(line(), "Drag it.");
    // How far it is: in the loading bar, also past the end of a load.
    let bar = || v.app(|a| (a.chrome.texts.bar.visible, a.chrome.texts.bar.busy, a.chrome.texts.bar.value));
    say(|d| d.progress(Progress::Percent(40)));
    assert_eq!(bar(), (true, false, 40));
    say(|d| d.progress(Progress::Unknown));
    assert!(bar().1 && timers(win).contains(&crate::viewer::BUSY_TIMER));
    say(|d| d.progress(Progress::Percent(70)));
    dropped(vec![dir.join("3.tif")]);
    v.until_shown("3.tif");
    assert_eq!((bar(), line()), ((true, false, 70), "Drag it.".into()), "not the load's");
    say(|d| d.progress(Progress::Over));
    assert_eq!(bar(), (false, false, 0));
    // Of one that closed itself first it doesn't stay, nor takes it another's away.
    say(|d| d.progress(Progress::Percent(20)));
    let (_, other) = open(&v, |_| ());
    for f in [|d: &mut Desk| d.progress(Progress::Over), |d: &mut Desk| (d.close(), d.progress(Progress::Percent(99))).1] {
        next(&other, f);
        message(win, Msg::Tool);
        assert_eq!(bar(), (true, false, 20));
    }
    say(|d| d.progress(Progress::Over));
    assert_eq!(bar(), (false, false, 0));
    // No arrows with a crop box.
    let (x, y) = middle(layout(&v).canvas);
    let arrows = || v.app(|a| a.arrows[0].visible);
    moved(win, x, y, false, NONE);
    assert!(!arrows());
    s.borrow_mut().hides_arrows = false;
    moved(win, x, y, false, NONE);
    assert!(arrows());
    // The pointer's shape: the tool's, but for the arrows' hand.
    s.borrow_mut().cursor = Some(Cursor::SizeNwSe);
    moved(win, x, y, false, NONE);
    assert_eq!((win.seen(|s| s.cursor), cursor()), (Cursor::SizeNwSe, Some(Cursor::SizeNwSe)));
    let (ax, ay) = v.app(|a| middle(a.arrow_rects()[0]));
    moved(win, ax, ay, false, NONE);
    assert_eq!((win.seen(|s| s.cursor), cursor()), (Cursor::Hand, Some(Cursor::Hand)));
    assert_eq!(heard(&s).last().unwrap(), "Left", "an arrow is not the picture");
    s.borrow_mut().cursor = None;
    moved(win, x, y, false, NONE);
    assert_eq!(cursor(), None);
    // In full screen the bar comes down and stays while a list is open.
    assert!(key(win, Key::F11, NONE, false));
    win.seen(|s| (s.in_front, s.pointer) = (true, Some((400, 0))));
    v.until("the bar down", |a| a.bar.down() && !a.bar.sliding());
    assert!(v.app(|a| a.bar.checked));
    heard(&s);
    moved(win, 700, 5, false, NONE);
    pressed(win, 700, 5, true, NONE);
    released(win, 700, 5, true, NONE);
    assert_eq!(heard(&s), ["Left"], "the bar is over them");
    s.borrow_mut().popup = true;
    win.seen(|s| s.pointer = Some((400, 900)));
    win.run(Duration::from_millis(3 * fullscreen::WATCH_MS as u64), || false);
    assert!(v.app(|a| a.bar.down()));
    s.borrow_mut().popup = false;
    v.until("the bar gone", |a| !a.bar.down() && !a.bar.sliding());
    say(|d| d.close());
    assert_eq!(checked(), (false, false));
    assert_eq!(line(), VIEW_HINT);
    v.end(dir);
}

/// The arrows are there while only the waiting preview is: the file is still
/// being opened, and can be paged from. No tool is drawn on it.
#[test]
fn arrows_over_the_waiting_preview() {
    let dir = pictures("tools-waiting", &[("1.tif", 300, 200, RED), ("2.tif", 300, 200, GREEN)]);
    std::fs::write(dir.join("0.png"), b"no picture").unwrap();
    let v = Viewer::open(Some(dir.join("0.png")), (900, 641));
    v.until("the box", |a| a.after_first_done && a.pending_path.is_none());
    quiet(&v);
    let (_, s) = open(&v, |_| ());
    let (x, y) = middle(layout(&v).canvas);
    let arrows = || v.app(|a| a.arrows[0].visible);
    moved(v.win, x, y, false, NONE);
    assert!(!arrows(), "nothing to page from");
    let kept = crate::viewer::previews::cache_path(&dir.join("1.tif")).unwrap();
    crate::viewer::previews::store(&kept, &YELLOW.repeat(300 * 200), 300, 200).unwrap();
    v.app(|a| a.opener.set_hold(true));
    dropped(vec![dir.join("1.tif")]);
    v.until("the preview", |a| a.waiting.is_some());
    quiet(&v);
    heard(&s);
    s.borrow_mut().drawn.clear();
    moved(v.win, x, y, false, NONE);
    assert!(arrows() && heard(&s) == ["Left"]);
    let seen = v.colour_at(x, y);
    assert!(seen.iter().zip(YELLOW).all(|(a, b)| a.abs_diff(b) < 6), "{seen:?} (a JPEG's yellow, not halved)");
    v.app(|a| a.opener.set_hold(false));
    v.until_shown("1.tif");
    assert_eq!(v.colour_at(x, y), half(RED));
    let _ = std::fs::remove_file(kept);
    v.end(dir);
}

/// Tools open and close tools; one can go in its own press; the panel is the
/// topmost one's; and a page the file doesn't have opens nothing.
#[test]
fn tools_of_tools() {
    let (v, dir) = viewer("tools");
    let win = v.win;
    let (_, a) = open(&v, |s| s.width = Some(WIDTH));
    let (second, b) = dummy(|s| (s.width, s.panel) = (Some(WIDTH), GREEN));
    let (px, py) = middle(layout(&v).panel);
    next(&a, move |d| {
        d.focus(true);
        d.open_tool(second);
    });
    message(win, Msg::Tool);
    quiet(&v);
    assert_eq!((v.colour_at(px, py), v.app(|a| a.tools.keys)), (GREEN, None));
    assert_eq!(heard(&a), ["tick", "Focus { back: false }", "Focus { back: false }"]);
    // It takes the press and goes with it; its release is not the other's.
    b.borrow_mut().takes = true;
    next(&b, |d| d.close());
    pressed(win, px, py, true, NONE);
    heard(&a);
    released(win, px, py, true, NONE);
    quiet(&v);
    assert!(heard(&a).is_empty() && !win.seen(|s| s.captured));
    assert_eq!((heard(&b).last().unwrap().as_str(), v.colour_at(px, py)), ("gone", YELLOW));
    // What one has asked for before it closes is done all the same.
    let (_, b) = open(&v, |_| ());
    next(&b, |d| {
        d.ask(Ask::Message { title: "Saved".into(), text: String::new(), buttons: Buttons::Ok, error: false });
        d.close();
    });
    message(win, Msg::Tool);
    quiet(&v);
    assert_eq!((win.seen(|s| std::mem::take(&mut s.asked).len()), heard(&b)), (1, vec!["tick".to_string(), "gone".into()]));
    let token = v.app(|a| a.opener.token());
    next(&a, |d| d.open_page(3));
    message(win, Msg::Tool);
    assert_eq!(v.app(|a| (a.opener.token(), a.pending_path.is_some())), (token, false));
    // Before the first frame, too: it is told the layout with that.
    drop(v);
    let v = Viewer::open(None, (900, 641));
    let (tool, s) = dummy(|s| s.width = Some(WIDTH));
    v.app(|a| a.open_tool(tool));
    quiet(&v);
    assert_eq!(heard(&s)[0], "Picture");
    assert_eq!(s.borrow().shown.panel, layout(&v).panel);
    assert_eq!((s.borrow().shown.width, s.borrow().shown.height), (0, 0));
    let (cx, cy) = middle(layout(&v).canvas);
    pressed(v.win, cx, cy, true, NONE);
    assert_eq!(heard(&s).last().unwrap(), &format!("Press {cx},{cy}"));
    v.end(dir);
}

/// Two tools with a panel, equally wide: the upper one puts its own away and
/// shows it again. Seen is the one whose it is, and the keyboard goes back to
/// the picture each time.
#[test]
fn whose_panel_it_is() {
    let (v, dir) = viewer("whose");
    let win = v.win;
    let (_, a) = open(&v, |s| s.width = Some(WIDTH));
    let (_, b) = open(&v, |s| (s.width, s.panel) = (Some(WIDTH), GREEN));
    let (px, py) = middle(layout(&v).panel);
    let turn = |s: &Rc<RefCell<State>>, width: Option<f64>| {
        s.borrow_mut().width = width;
        next(s, |d| d.relayout());
        message(win, Msg::Tool);
    };
    let focus = |s: &Rc<RefCell<State>>| {
        next(s, |d| d.focus(true));
        message(win, Msg::Tool);
        assert!(s.borrow().in_panel);
        (heard(&a), heard(&b));
    };
    for (width, colour, had_it, other) in [(None, YELLOW, &b, &a), (Some(WIDTH), GREEN, &a, &b), (None, YELLOW, &b, &a)] {
        focus(had_it);
        turn(&b, width);
        assert_eq!((v.colour_at(px, py), v.app(|a| a.tools.keys)), (colour, None));
        let told = |s: &Rc<RefCell<State>>| heard(s).iter().filter(|h| *h == "Focus { back: false }").count();
        assert_eq!((told(had_it), told(other)), (1, 0));
        assert!(!had_it.borrow().in_panel);
        // Asked for by the one below, nothing is another.
        turn(&a, Some(WIDTH));
        assert_eq!(v.colour_at(px, py), colour);
    }
    // None has one any more; the next that comes starts without the keyboard.
    focus(&a);
    turn(&a, None);
    assert_eq!((layout(&v).panel.w, v.app(|a| a.tools.keys)), (0, None));
    let (tool, c) = dummy(|s| s.width = Some(WIDTH));
    v.app(|a| a.open_tool(tool));
    assert!(!c.borrow().in_panel);
    heard(&c);
    assert!(key(win, Key::Tab, NONE, false));
    assert!(c.borrow().in_panel && heard(&c) == ["Tab", "Focus { back: false }"]);
    v.end(dir);
}

/// While another picture is being opened a tool knows it: no save starts then
/// (1.1.0). And it hears when that picture can't be had.
#[test]
fn another_picture_on_its_way() {
    let (v, dir) = viewer("opening");
    let win = v.win;
    let (_, s) = open(&v, |_| ());
    assert!(!s.borrow().opening);
    v.app(|a| a.opener.set_hold(true));
    assert!(key(win, Key::PageDown, NONE, false));
    assert_eq!(heard(&s), ["PageDown", "Opening: true"]);
    // The next asked for in its place is no news; who asks is told, though.
    assert!(key(win, Key::PageDown, NONE, false) && s.borrow().opening);
    assert_eq!(heard(&s), ["PageDown"]);
    let (tool, late) = dummy(|_| ());
    v.app(|a| a.open_tool(tool));
    assert!(late.borrow().opening && heard(&late) == ["Picture 1.tif page 0 of 1, loaded: true"]);
    v.app(|a| a.opener.set_hold(false));
    v.until_shown("3.tif");
    assert_eq!(heard(&s), ["Picture 3.tif page 0 of 1, loaded: false", "Loaded 3.tif page 0 of 1, loaded: true"]);
    assert!(!s.borrow().opening);
    std::fs::write(dir.join("bad.png"), b"no picture").unwrap();
    dropped(vec![dir.join("bad.png")]);
    v.until("the bad news", |a| a.pending_path.is_none());
    assert_eq!(heard(&s), ["dropped 1", "Opening: true", "Opening: false"]);
    assert!(!s.borrow().opening);
    v.end(dir);
}

/// A camera's RAW file, shown by the JPEG in it: a tool knows whether the
/// picture itself is still to be had. That it was given up for another file
/// that can't be opened is not the end of it.
#[test]
fn a_raw_file_and_the_jpeg_in_it() {
    let (v, dir) = viewer("raw");
    let win = v.win;
    let (file, bad) = (dir.join("4.cr2"), dir.join("bad.png"));
    std::fs::write(&bad, b"no picture").unwrap();
    // A CR2 as it begins, and its first directory: where the JPEG is.
    crate::viewer::previews::store(&file, &YELLOW.repeat(1200 * 800), 1200, 800).unwrap();
    let jpeg = std::fs::read(&file).unwrap();
    let mut raw = b"II*\0\x10\0\0\0CR\x02\0\0\0\0\0\x04\0".to_vec();
    for (tag, n) in [(0x103u16, 6), (0x106, 32803), (0x111, 70), (0x117, jpeg.len() as u32)] {
        raw.extend([tag.to_le_bytes(), 4u16.to_le_bytes()].concat());
        raw.extend([1u32.to_le_bytes(), n.to_le_bytes()].concat());
    }
    raw.extend([0; 4]);
    assert_eq!(raw.len(), 70);
    raw.extend(jpeg);
    let (_, s) = open(&v, |_| ());
    let asked = || v.app(|a| a.picture.as_ref().unwrap().real_asked);
    let show = || {
        std::fs::write(&file, &raw).unwrap();
        v.app(|a| a.opener.set_hold_raw(true));
        dropped(vec![file.clone()]);
        v.until("the JPEG in it", |a| a.pending_path.is_none() && a.loaded.is_some() && a.picture.as_ref().unwrap().real_asked);
        assert_eq!(
            heard(&s)[2..],
            ["Picture 4.cr2 page 0 of 1, loaded: false, ForNow", "Loaded 4.cr2 page 0 of 1, loaded: true, ForNow"]
        );
        // Meanwhile a file that is none; and the medium with the RAW file is taken out.
        dropped(vec![bad.clone()]);
        assert_eq!(heard(&s), ["dropped 1", "Opening: true"]);
        std::fs::rename(&file, dir.join("away")).unwrap();
    };
    // It can't be read any more: the JPEG stays.
    show();
    v.app(|a| a.opener.set_hold_raw(false));
    v.until("the end of it", |a| a.picture.as_ref().unwrap().real_failed);
    assert_eq!(heard(&s), ["Opening: false", "StandIn: ForGood"]);
    assert!(v.app(|a| !a.chrome.texts.bar.visible && a.picture.as_ref().unwrap().raw == crate::viewer::opener::Raw::Preview));
    next(&s, |d| d.real_picture());
    message(win, Msg::Tool);
    assert!(v.app(|a| a.pending_path.is_none() && a.opener.token() == a.request.as_ref().unwrap().token));
    // It can (here a picture of another kind has its name).
    dropped(vec![dir.join("1.tif")]);
    v.until_shown("1.tif");
    heard(&s);
    std::fs::remove_file(dir.join("away")).unwrap();
    show();
    std::fs::write(&file, [&b"P6 1300 870 255\n"[..], &BLUE.repeat(1300 * 870)].concat()).unwrap();
    v.app(|a| a.opener.set_hold_raw(false));
    v.until("the bad news", |a| a.pending_path.is_none());
    assert!(asked() && v.app(|a| a.chrome.texts.bar.busy && a.chrome.texts.msg.starts_with("Loading 4.cr2")));
    v.until_shown("4.cr2");
    v.until("the picture itself", |a| a.picture.as_ref().unwrap().raw == crate::viewer::opener::Raw::Real);
    quiet(&v);
    // (It comes whole.)
    assert_eq!(heard(&s), ["Opening: false", "Picture 4.cr2 page 0 of 1, loaded: true"]);
    let (x, y) = middle(layout(&v).canvas);
    assert_eq!(v.colour_at(x, y), half(BLUE));
    // Where the JPEG stays, a tool has it read.
    dropped(vec![dir.join("1.tif")]);
    v.until_shown("1.tif");
    std::fs::write(&file, crate::viewer::raw_tests::raw((900, 600), (900, 600))).unwrap();
    heard(&s);
    dropped(vec![file.clone()]);
    v.until("the JPEG in it", |a| a.pending_path.is_none() && a.picture.as_ref().unwrap().at_rest);
    quiet(&v);
    assert_eq!(heard(&s)[3..], ["Loaded 4.cr2 page 0 of 1, loaded: true, ForNow"]);
    assert!(!asked());
    next(&s, |d| d.real_picture());
    message(win, Msg::Tool);
    assert!(asked());
    heard(&s);
    v.until("the picture itself", |a| a.picture.as_ref().unwrap().raw == crate::viewer::opener::Raw::Real);
    assert_eq!(heard(&s), ["Picture 4.cr2 page 0 of 1, loaded: true"]);
    v.end(dir);
}

/// The program's end, as `win32::run` has it: each tool goes, the topmost
/// first, and with nothing of the viewer borrowed; a thread of its is waited for.
#[test]
fn the_tools_go_with_the_program() {
    struct Last(&'static str, Rc<RefCell<Vec<(&'static str, bool)>>>, Option<std::thread::JoinHandle<()>>);
    impl Tool for Last {
        fn draw(&mut self, _: &mut BackBuffer, _: Rect, _: &Shown) {}
    }
    impl Drop for Last {
        fn drop(&mut self) {
            self.2.take().unwrap().join().unwrap();
            self.1.borrow_mut().push((self.0, with_app(|_| ()).is_some()));
        }
    }
    let v = Viewer::open(None, (900, 641));
    let win = v.win;
    let (gone, done) = (Rc::new(RefCell::new(Vec::new())), std::sync::Arc::new(std::sync::Mutex::new(false)));
    for name in ["below", "on top"] {
        let done = done.clone();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            *done.lock().unwrap() = true;
        });
        v.app(|a| a.open_tool(Box::new(Last(name, gone.clone(), Some(thread)))));
    }
    win.close();
    assert!(!win.run(Duration::from_secs(20), || false) && win.seen(|s| s.closed));
    assert!(gone.borrow().is_empty());
    v.run_out();
    assert_eq!(*gone.borrow(), [("on top", true), ("below", true)]);
    assert!(*done.lock().unwrap() && with_app(|_| ()).is_none());
}

/// (For the tests of the tools to come: a desk without a window.)
#[test]
fn a_desk_for_tests() {
    let shown = Shown { dpi: 144, ..Default::default() };
    let mut desk = Desk::of_test(shown);
    desk.redraw(Rect { x: 1, y: 2, w: 3, h: 4 });
    desk.close();
    assert!(matches!(desk.wants[..], [Want::Redraw(Rect { x: 1, .. }), Want::Close]));
    assert!(desk.shown == shown && desk.settings("export").is_empty());
    let _: Option<fn(&mut App)> = None;
    assert!(with_app(|_| ()).is_none());
}
