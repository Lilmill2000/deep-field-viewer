//! The panel in the viewer itself, on the null window, with the crop box on the
//! picture: joined as the design's note for V12 says (4.4, "As built (P6-V11)").

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use super::super::overlay::{Overlay, Place};
use super::*;
use crate::viewer::app_events::{key, left, moved, pressed, released, sized, wheel};
use crate::viewer::app_start::{pictures, Viewer};
use crate::viewer::os::Msg;
use crate::viewer::ui::tests::Dice;
use crate::viewer::words::{Act, TOOLBAR};

const NONE: Mods = Mods { shift: false, ctrl: false };
const SHIFT: Mods = Mods { shift: true, ctrl: false };
const CTRL: Mods = Mods { shift: false, ctrl: true };

/// The panel outlives the tool.
#[derive(Default)]
struct Both {
    panel: Panel,
    over: Overlay,
}

struct Crop(Rc<RefCell<Both>>);

impl Both {
    /// After each call into the panel.
    fn obey(&mut self, desk: &mut Desk) {
        for wish in self.panel.wishes() {
            let crop = Some(self.panel.now.crop.clone()).filter(|_| wish == Wish::Crop);
            if crop.is_some() || wish == Wish::Lines {
                let (thirds, safe) = (self.panel.model.thirds, self.panel.model.trim_line());
                let ((), parts) = self.over.change(&Place::from(&desk.shown), |o| {
                    if let Some(crop) = crop {
                        o.release();
                        o.crop = crop;
                    }
                    (o.thirds, o.safe) = (thirds, safe);
                });
                parts.into_iter().for_each(|p| desk.redraw(p));
            }
        }
    }

    /// The panel first; what it leaves is the box's. After each event the box took.
    fn hand_on(&mut self, desk: &mut Desk, panel: impl FnOnce(&mut Panel, &mut Desk) -> Took, over: impl FnOnce(&mut Overlay, &mut Desk) -> Took) -> Took {
        let took = panel(&mut self.panel, desk);
        self.obey(desk);
        if took == Took::Yes {
            return took;
        }
        let took = over(&mut self.over, desk);
        if took == Took::Yes {
            self.follow(desk);
        }
        took
    }

    fn follow(&mut self, desk: &mut Desk) {
        let (crop, held) = (self.over.crop.clone(), self.over.held());
        self.panel.tell(desk, |now| (now.crop, now.held) = (crop, held));
        self.obey(desk);
    }
}

impl Tool for Crop {
    fn panel(&self) -> Option<f64> {
        self.0.borrow().panel.panel()
    }

    fn draw(&mut self, buf: &mut BackBuffer, part: Rect, shown: &Shown) {
        let both = &mut *self.0.borrow_mut();
        both.over.draw_part(&Place::from(shown), buf, part);
        both.panel.draw(buf, part, shown);
    }

    fn popup(&self) -> bool {
        self.0.borrow().panel.popup()
    }

    fn pointer(&mut self, what: Pointer, x: i32, y: i32, mods: Mods, desk: &mut Desk) -> Took {
        self.0.borrow_mut().hand_on(desk, |p, d| p.pointer(what, x, y, mods, d), |o, d| o.pointer(what, x, y, mods, d))
    }

    fn cursor(&self, x: i32, y: i32, shown: &Shown) -> Option<Cursor> {
        let both = self.0.borrow();
        both.panel.cursor(x, y, shown).or_else(|| Tool::cursor(&both.over, x, y, shown))
    }

    fn wheel(&mut self, x: i32, y: i32, delta: i32, mods: Mods, desk: &mut Desk) -> Took {
        self.0.borrow_mut().hand_on(desk, |p, d| p.wheel(x, y, delta, mods, d), |o, d| Tool::wheel(o, x, y, delta, mods, d))
    }

    fn key(&mut self, key: Key, mods: Mods, repeat: bool, desk: &mut Desk) -> Took {
        // (What the panel leaves while it has the keyboard is not the box's.)
        let mine = !desk.in_panel;
        let over = |o: &mut Overlay, d: &mut Desk| if mine { Tool::key(o, key, mods, repeat, d) } else { Took::No };
        self.0.borrow_mut().hand_on(desk, |p, d| p.key(key, mods, repeat, d), over)
    }

    fn escape(&mut self, desk: &mut Desk) -> Took {
        desk.close();
        Took::Yes
    }

    fn news(&mut self, news: News, desk: &mut Desk) {
        let both = &mut *self.0.borrow_mut();
        both.panel.news(news, desk);
        both.obey(desk);
        let held = both.over.held();
        both.over.news(news, desk);
        if held != both.over.held() {
            both.follow(desk);
        }
    }

    fn tick(&mut self, desk: &mut Desk) {
        let both = &mut *self.0.borrow_mut();
        both.panel.tick(desk);
        both.obey(desk);
    }

    fn due(&self) -> Option<Instant> {
        self.0.borrow().panel.due()
    }

    fn settings(&self) -> Vec<Section> {
        self.0.borrow().panel.settings()
    }
}

impl Drop for Crop {
    fn drop(&mut self) {
        let both = &mut *self.0.borrow_mut();
        both.panel.closed();
        both.over.release();
        both.over.crop = None;
    }
}

struct Rig {
    v: Viewer,
    dir: PathBuf,
    both: Rc<RefCell<Both>>,
    tool: u32,
}

impl Rig {
    /// `1.tif` on the screen, two others beside it, the tool open and the crop on.
    fn new(test: &str, client: (i32, i32), dpi: u32) -> Rig {
        let dir = pictures(&format!("panel-{test}"), &[("1.tif", 2000, 1000, [200, 30, 40]), ("2.tif", 300, 200, [20, 180, 60]), ("3.tif", 1200, 1500, [10, 60, 220])]);
        let v = Viewer::open_at(Some(dir.join("1.tif")), client, dpi);
        v.until_shown("1.tif");
        let mut rig = Rig { v, dir, both: Rc::default(), tool: 0 };
        rig.open();
        rig.click(id::CROP);
        rig
    }

    fn open(&mut self) {
        let tool = Box::new(Crop(self.both.clone()));
        self.tool = self.v.app(|a| a.open_tool(tool));
        self.quiet();
    }

    fn again(&mut self) {
        self.v.app(|a| a.close_tool(self.tool));
        self.quiet();
        self.open();
    }

    /// Until nothing waits.
    fn quiet(&self) {
        let win = self.v.win;
        assert!(win.run(Duration::from_secs(20), || win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())));
    }

    fn panel<R>(&self, f: impl FnOnce(&mut Panel) -> R) -> R {
        f(&mut self.both.borrow_mut().panel)
    }

    fn angle(&self) -> (String, f64) {
        let both = self.both.borrow();
        (both.panel.host.tree.text(id::ANGLE).into(), both.over.crop.as_ref().unwrap().angle)
    }

    fn at(&self, id: Id) -> (i32, i32) {
        self.panel(|p| {
            let t = &p.host.tree;
            let r = t.scrolled(t.node(id).unwrap().hit);
            (r.x + r.w / 2, r.y + r.h / 2)
        })
    }

    fn click_at(&self, (x, y): (i32, i32)) {
        moved(self.v.win, x, y, false, NONE);
        pressed(self.v.win, x, y, true, NONE);
        released(self.v.win, x, y, true, NONE);
        self.quiet();
    }

    fn click(&self, id: Id) {
        self.click_at(self.at(id));
    }

    /// Where there is no box, in a corner of the canvas.
    fn beside_the_box(&self) -> (i32, i32) {
        let c = self.v.app(|a| a.layout.canvas);
        (c.x + 3, c.y + 3)
    }

    /// (None in full screen.)
    fn button(&self, act: Act) -> Option<(i32, i32)> {
        let i = TOOLBAR.iter().position(|b| b.act == Some(act)).unwrap();
        self.v.app(|a| a.chrome.buttons.get(i).map(|r| (r.x + r.w / 2, r.y + r.h / 2)))
    }

    fn key(&self, k: Key, mods: Mods) {
        key(self.v.win, k, mods, false);
        self.quiet();
    }

    fn wheel(&self, (x, y): (i32, i32), delta: i32, mods: Mods) {
        wheel(self.v.win, x, y, delta, mods);
        self.quiet();
    }

    fn until_there(&self) {
        self.v.until("the picture", |a| a.pending_path.is_none() && a.loaded.is_some());
        self.quiet();
    }

    fn keys(&self) -> bool {
        self.v.app(|a| a.tools.keys.is_some())
    }

    /// What must be so after everything.
    fn agrees(&self) {
        let keys = self.keys();
        let both = self.both.borrow();
        let (now, m, over, t) = (&both.panel.now, &both.panel.model, &both.over, &both.panel.host.tree);
        assert!(keys || t.focus.is_none(), "{:?} looks as if it had the keyboard", t.focus);
        assert_eq!((&now.crop, now.held), (&over.crop, over.held()));
        if let Some(b) = &over.crop {
            assert_eq!((m.thirds, m.trim_line()), (over.thirds, over.safe));
            assert!(t.typed || t.text(id::ANGLE) == shown(words::degrees(b.angle), 2), "{} {}", t.text(id::ANGLE), b.angle);
        }
    }

    fn end(self) {
        self.agrees();
        self.v.app(|a| a.close_tool(self.tool));
        self.v.end(self.dir);
    }
}

/// Over a list the wheel brings the keyboard from the picture, and a click on the
/// picture takes it away.
#[test]
fn the_wheel_brings_the_keyboard() {
    let rig = Rig::new("wheel", (1200, 1000), 96);
    let (format, crop) = (|| rig.panel(|p| (p.model.format.key, p.host.tree.focus)), || rig.both.borrow().over.crop.clone());
    rig.click_at(rig.beside_the_box());
    assert!(!rig.keys());
    let before = crop();
    // (Not over a button.)
    rig.wheel(rig.at(id::LEVEL), -120, NONE);
    assert_eq!((format(), rig.keys()), (("jpeg", None), false));
    rig.wheel(rig.at(id::FORMAT), -120, NONE);
    assert_eq!((format(), rig.keys()), (("png", Some(id::FORMAT)), true));
    rig.key(Key::Up, NONE);
    assert_eq!((format(), crop()), (("jpeg", Some(id::FORMAT)), before.clone()));
    rig.agrees();
    rig.click_at(rig.beside_the_box());
    assert_eq!((format(), rig.keys()), (("jpeg", None), false));
    rig.key(Key::Char(']'), NONE);
    assert_ne!(crop(), before);
    rig.end();
}

/// The box is turned with the wheel while the angle is half typed.
#[test]
fn the_angle_is_the_boxs() {
    let rig = Rig::new("angle", (1200, 1000), 96);
    for (typed, is) in [("0", 0.0), ("", 5.0), ("-", 5.0)] {
        for end in 0..3 {
            rig.click(id::LEVEL);
            rig.click(id::ANGLE);
            rig.key(Key::Char('a'), CTRL);
            rig.key(Key::Backspace, NONE);
            typed.chars().for_each(|c| rig.key(Key::Char(c), NONE));
            let c = rig.v.app(|a| a.layout.canvas);
            rig.wheel((c.x + c.w / 2, c.y + c.h / 2), 1200, CTRL);
            assert_eq!(rig.angle(), (typed.into(), 5.0));
            match end {
                0 => rig.key(Key::Enter, NONE),
                1 => rig.key(Key::Tab, NONE),
                _ => rig.click_at(rig.beside_the_box()),
            }
            assert_eq!(rig.angle(), (format!("{is:.2}"), is), "{typed:?}, {end}");
            rig.agrees();
        }
    }
    rig.end();
}

/// It opens again as it was, but with the keyboard on the picture and a new box, and
/// has nothing to say of the result once another picture is there.
#[test]
fn it_opens_again() {
    let mut rig = Rig::new("again", (1200, 1000), 96);
    let state = |rig: &Rig| rig.panel(|p| (p.host.tree.focus, p.popup(), p.now.result, p.now.progress, p.host.tree.usable(id::OPEN_RESULT as usize)));
    let saved = (None, false, true, Progress::Percent(100), true);
    rig.click(id::PRINT);
    rig.panel(|p| (p.now.result, p.now.progress) = (true, Progress::Percent(100)));
    rig.click(id::WIDTH);
    rig.key(Key::Char('a'), CTRL);
    rig.key(Key::Char('9'), NONE);
    rig.key(Key::Char('0'), NONE);
    rig.again();
    assert_eq!((state(&rig), rig.keys(), rig.panel(|p| p.model.print[0].clone())), (saved, false, "90".into()));
    rig.agrees();
    rig.click(id::FORMAT);
    assert!(rig.panel(|p| p.popup()));
    rig.again();
    assert_eq!((state(&rig), rig.keys()), (saved, false));

    // By Esc, with the keyboard in the panel.
    rig.click(id::LARGEST);
    assert!(rig.keys());
    rig.key(Key::Escape, NONE);
    assert!(rig.v.app(|a| a.tools.open.is_empty()));
    assert_eq!(state(&rig), saved);
    rig.open();
    assert_eq!((state(&rig), rig.keys()), (saved, false));
    rig.agrees();

    // Another picture came meanwhile.
    rig.key(Key::Escape, NONE);
    rig.key(Key::PageDown, NONE);
    rig.until_there();
    rig.open();
    assert_eq!(state(&rig), (None, false, false, Progress::Over, false));
    assert_eq!(rig.panel(|p| p.now.picture.as_ref().map(|p| p.name.clone())), Some("2.tif".into()));
    rig.end();
}

/// The panel of a tool under it was as wide: nothing about the window is new then.
#[test]
fn it_has_its_place_over_another_panel() {
    let rig = Rig::new("over", (1200, 1000), 96);
    let first = rig.panel(|p| p.host.tree.view);
    let both: Rc<RefCell<Both>> = Rc::default();
    let tool = Box::new(Crop(both.clone()));
    let tool = rig.v.app(|a| a.open_tool(tool));
    rig.quiet();
    assert!(first.w > 0 && both.borrow().panel.host.tree.view == first);
    rig.v.app(|a| a.close_tool(tool));
    rig.end();
}

/// The toolbar is not the panel's: a list that is open closes when that brings
/// another picture.
#[test]
fn a_list_closes_when_the_toolbar_goes_on() {
    let rig = Rig::new("next", (1200, 1000), 96);
    rig.click(id::FORMAT);
    assert!(rig.panel(|p| p.popup()));
    rig.click_at(rig.button(Act::Next).unwrap());
    rig.until_there();
    assert_eq!(rig.panel(|p| (p.popup(), p.model.format.key, p.now.picture.as_ref().map(|p| p.name.clone()))), (false, "jpeg", Some("2.tif".into())));
    rig.end();
}

/// Whatever is done to the panel, the picture and the window: panel and box say the
/// same, and only one of them looks as if it had the keyboard. (Others with
/// `DFV_SEED=` any number, more with `DFV_STEPS_N=`.)
#[test]
fn they_agree_whatever_is_done() {
    let of = |name: &str| std::env::var(name).ok().and_then(|s| s.parse::<u64>().ok());
    let d = &mut Dice(of("DFV_SEED").unwrap_or(77).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let mut rig = Rig::new("any", (1000, 800), 96);
    let win = rig.v.win;
    for _ in 0..of("DFV_STEPS_N").unwrap_or(1500) {
        if rig.v.app(|a| a.tools.open.is_empty()) {
            rig.open();
        }
        if !rig.panel(|p| p.model.cropping) && d.one(4) {
            rig.panel(|p| p.host.tree.scroll_to(0));
            rig.click(id::CROP);
        }
        let node = d.below(rig.panel(|p| p.host.tree.nodes.len())) as Id;
        let (canvas, panel) = rig.v.app(|a| (a.layout.canvas, a.layout.panel));
        let any = |d: &mut Dice, r: Rect| (r.x + d.below(r.w.max(1) as usize) as i32, r.y + d.below(r.h.max(1) as usize) as i32);
        // On the box and its corners, on the picture, on a control or anywhere in the panel.
        let grip = d.of(&[(0.0, 0.0), (1.0, 1.0), (-1.0, 1.0), (1.0, 0.0), (0.3, 0.2)]);
        let on_box = rig.both.borrow().over.crop.as_ref().map(|b| {
            let (ix, iy) = b.point(grip);
            let (x, y) = rig.v.app(|a| a.view).to_widget(ix, iy, canvas.w as f64, canvas.h as f64);
            (canvas.x + x as i32, canvas.y + y as i32)
        });
        let at = match (d.below(6), on_box) {
            (0 | 1, Some(at)) => at,
            (0..=2, _) => any(d, canvas),
            (3, _) => any(d, panel),
            _ => rig.at(node),
        };
        match d.below(17) {
            0..=4 => rig.click_at(at),
            5..=7 => {
                pressed(win, at.0, at.1, true, NONE);
                for _ in 0..3 {
                    moved(win, at.0 + d.below(200) as i32 - 100, at.1 + d.below(200) as i32 - 100, true, d.of(&[NONE, SHIFT]));
                    if d.one(5) {
                        key(win, d.of(&[Key::Char(' '), Key::Enter, Key::Left, Key::Char(']')]), NONE, false);
                    }
                    rig.quiet();
                    rig.agrees();
                }
                if d.one(8) { win.capture(false) } else { released(win, at.0, at.1, true, NONE) }
            }
            8 | 9 => rig.wheel(at, d.of(&[120, -120, 40, 1200]), d.of(&[NONE, NONE, SHIFT, CTRL])),
            10..=12 => {
                let some = [Key::Tab, Key::Tab, Key::Char(' '), Key::Enter, Key::Left, Key::Up, Key::Down, Key::Char(']'), Key::Home, Key::End, Key::Backspace, Key::Char('3'), Key::Char('0'), Key::Char('-'), Key::Char('a'), Key::Char('x'), Key::Char('v')];
                rig.key(d.of(&some), d.of(&[NONE, NONE, NONE, SHIFT, CTRL]));
            }
            13 => {
                rig.key(Key::Char('a'), CTRL);
                d.of(&["12", "8.5", "0", "-4", "-", "720"]).chars().for_each(|c| rig.key(Key::Char(c), NONE));
            }
            14 if d.one(3) => rig.key(Key::Escape, NONE),
            14 if d.one(3) => {
                let size = d.of(&[(1000, 800), (900, 400), (500, 300)]);
                win.seen(|s| s.client = size);
                sized(win);
            }
            14 => left(),
            15 if d.one(4) => {
                match rig.button(d.of(&[Act::Next, Act::Previous, Act::Fit])).filter(|_| d.one(2)) {
                    Some(at) => rig.click_at(at),
                    None => rig.key(d.of(&[Key::PageDown, Key::PageUp]), NONE),
                }
                if d.one(2) {
                    rig.until_there();
                }
            }
            15 => rig.again(),
            _ => {
                win.seen(|s| s.timers.iter_mut().for_each(|t| t.2 = Instant::now()));
                win.post(Msg::Tool);
            }
        }
        rig.quiet();
        rig.agrees();
    }
    rig.until_there();
    rig.end();
}
