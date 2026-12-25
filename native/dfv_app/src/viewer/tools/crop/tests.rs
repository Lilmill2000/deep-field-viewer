//! The crop tool as a user has it, on the null window: opened by its key and its
//! button, with the panel, the box, saving and the preview in it. `saves` has the
//! files that come of it, `as_before` 1.1.0's keys and clicks, `measure` the times.
//!
//! The pictures beside this file are drawn with the kit's box letters. After a change
//! that is meant to be seen, `DFV_KEEP_SHOTS=1 cargo test tools::crop` writes them
//! anew; look at them before they are committed.

use std::path::Path;
use std::time::Duration;

use super::super::panel::{id, WIDTH};
use super::super::save::tests::{photo, tiff};
use super::super::words;
use super::*;
use crate::viewer::app_events::{dpi_changed, key, left, moved, pressed, released, sized, wheel};
use crate::viewer::app_start::{pictures, Viewer};
use crate::viewer::os::{Answer, Ask, Event, Msg, Win};
use crate::viewer::ui::boxfont::BoxFont;
use crate::viewer::ui::edit::shown;
use crate::viewer::ui::style::Style;
use crate::viewer::ui::tests::{compare_in, write_png};
use crate::viewer::ui::Id;
use crate::viewer::words::{SAVE_AS_WAITS_FOR_RAW, TOOLBAR, VIEW_HINT};
use crate::viewer::App;

pub(super) const NONE: Mods = Mods { shift: false, ctrl: false };
pub(super) const SHIFT: Mods = Mods { shift: true, ctrl: false };
pub(super) const CTRL: Mods = Mods { shift: false, ctrl: true };

const RED: [u8; 3] = [200, 30, 40];
const GREEN: [u8; 3] = [20, 180, 60];
const BLUE: [u8; 3] = [10, 60, 220];

fn boxes(tree: Tree) -> Host {
    Host::with(tree, Style::dark(96), |s| Box::new(BoxFont::new(s)))
}

/// But for what rounding leaves.
fn near(a: Option<[f64; 5]>, b: [f64; 5]) -> bool {
    a.is_some_and(|a| a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 1e-6))
}

/// The tool in the window, if it has been asked for.
pub(super) fn tool_in(a: &mut App) -> Option<&mut Crop> {
    let open = a.tools.open.iter_mut().find(|o| o.tool.stands().is_some())?;
    // SAFETY: no other tool says how it stands.
    Some(unsafe { &mut *(&mut *open.tool as *mut dyn Tool as *mut Crop) })
}

/// The viewer with a picture on the screen, and a hand on the tool.
pub(super) struct Rig {
    pub v: Viewer,
    pub dir: PathBuf,
}

impl Rig {
    /// `1.tif` on the screen, two others beside it, the tool open and the crop on.
    pub fn new(test: &str, client: (i32, i32), dpi: u32) -> Rig {
        let rig = Rig::closed(test, client, dpi);
        rig.c();
        rig.click(id::CROP);
        rig
    }

    /// The same, the tool never opened.
    fn closed(test: &str, client: (i32, i32), dpi: u32) -> Rig {
        let dir = pictures(&format!("crop-{test}"), &[("1.tif", 2000, 1000, RED), ("2.tif", 300, 200, GREEN), ("3.tif", 1200, 1500, BLUE)]);
        Rig::of(dir, "1.tif", client, dpi)
    }

    /// `name` in `dir` on the screen, and a tool with the letters that are the same
    /// everywhere, closed: else as `tools_act` makes it.
    pub fn of(dir: PathBuf, name: &str, client: (i32, i32), dpi: u32) -> Rig {
        let rig = Rig::plain(dir, name, client, dpi);
        rig.v.app(|a| a.open_tool(Box::new(Crop::new(boxes))));
        rig.quiet();
        rig
    }

    /// Nobody has asked for the tool yet.
    pub fn plain(dir: PathBuf, name: &str, client: (i32, i32), dpi: u32) -> Rig {
        let v = Viewer::open_at(Some(dir.join(name)), client, dpi);
        v.until_shown(name);
        v.win.seen(|s| s.box_runs = true);
        Rig { v, dir }
    }

    pub fn win(&self) -> Win {
        self.v.win
    }

    pub fn tool<R>(&self, f: impl FnOnce(&mut Crop) -> R) -> R {
        self.v.app(|a| f(tool_in(a).expect("the tool")))
    }

    pub fn panel<R>(&self, f: impl FnOnce(&mut Panel) -> R) -> R {
        self.tool(|t| f(&mut t.panel))
    }

    pub fn is_open(&self) -> bool {
        self.v.app(|a| tool_in(a).is_some_and(|t| t.open))
    }

    /// The windows of its own that are open: a box of the saver's, and the preview's.
    pub fn others(&self) -> Vec<Win> {
        let of = |t: &mut Crop| t.saver.window().into_iter().chain(t.previewer.second()).collect();
        self.v.app(|a| tool_in(a).map_or_else(Vec::new, of))
    }

    /// Until nothing waits.
    pub fn quiet(&self) {
        let still = |w: Win| w.seen(|s| s.closed || s.posted.is_empty() && s.invalid.is_empty());
        let win = self.win();
        assert!(win.run(Duration::from_secs(20), || win.seen(|s| s.closed) || still(win) && self.others().into_iter().all(still)));
    }

    pub fn until(&self, what: &str, mut done: impl FnMut(&mut Crop) -> bool) {
        let win = self.win();
        let ok = win.run(Duration::from_secs(60), || win.seen(|s| s.closed) || self.tool(&mut done));
        assert!(ok, "never came: {what}; {}", self.line());
        self.quiet();
    }

    pub fn until_there(&self) {
        self.v.until("the picture", |a| a.pending_path.is_none() && a.loaded.is_some());
        self.quiet();
    }

    pub fn line(&self) -> String {
        self.v.app(|a| a.chrome.texts.msg.clone())
    }

    pub fn name(&self) -> String {
        self.v.app(|a| a.picture.as_ref().map_or_else(String::new, |p| p.store.header().path.file_name().unwrap().to_string_lossy().into_owned()))
    }

    // --------------------------------------------------------------- what is done

    pub fn key(&self, k: Key, mods: Mods) -> bool {
        let took = key(self.win(), k, mods, false);
        self.quiet();
        took
    }

    pub fn c(&self) {
        self.key(Key::Char('c'), NONE);
    }

    pub fn at(&self, id: Id) -> (i32, i32) {
        self.panel(|p| {
            let t = &p.host.tree;
            let r = t.scrolled(t.node(id).unwrap().hit);
            (r.x + r.w / 2, r.y + r.h / 2)
        })
    }

    pub fn click_at(&self, (x, y): (i32, i32)) {
        moved(self.win(), x, y, false, NONE);
        pressed(self.win(), x, y, true, NONE);
        released(self.win(), x, y, true, NONE);
        self.quiet();
    }

    /// Click control `id`, scrolled to before if it must be.
    pub fn click(&self, id: Id) {
        let (view, (_, y)) = (self.panel(|p| p.host.tree.view), self.at(id));
        if y < view.y || y >= view.y + view.h {
            self.panel(|p| p.host.tree.scroll_to(p.host.tree.scroll + y - view.y - view.h / 2));
            self.win().post(Msg::Tool);
            self.quiet();
        }
        self.click_at(self.at(id));
    }

    pub fn typed(&self, text: &str) {
        for c in text.chars() {
            self.key(Key::Char(c), NONE);
        }
    }

    /// `text` in place of what is in field `id`, then Tab.
    pub fn put(&self, id: Id, text: &str) {
        self.click(id);
        self.key(Key::Char('a'), CTRL);
        self.typed(text);
        self.key(Key::Tab, NONE);
    }

    /// The `k`th of list `id`.
    pub fn pick(&self, id: Id, k: usize) {
        self.click(id);
        self.key(Key::Home, NONE);
        for _ in 0..k {
            self.key(Key::Down, NONE);
        }
        self.key(Key::Enter, NONE);
    }

    pub fn format(&self, key: &str) {
        self.pick(id::FORMAT, offered().iter().position(|f| f.key == key).unwrap());
        assert_eq!(self.panel(|p| p.model.format.key), key);
    }

    /// Where there is no box, in a corner of the canvas.
    pub fn beside_the_box(&self) -> (i32, i32) {
        let c = self.v.app(|a| a.layout.canvas);
        (c.x + 3, c.y + 3)
    }

    /// Where a place of the box is: (0, 0) its middle, (1, 1) its lower right corner.
    pub fn on_the_box(&self, grip: (f64, f64)) -> (i32, i32) {
        let (x, y) = self.point(grip);
        (x.floor() as i32, y.floor() as i32)
    }

    /// The same, between the pixels.
    pub fn point(&self, grip: (f64, f64)) -> (f64, f64) {
        let (ix, iy) = self.tool(|t| t.over.crop.as_ref().expect("a box").point(grip));
        self.v.app(|a| {
            let c = a.layout.canvas;
            let (x, y) = a.view.to_widget(ix, iy, c.w as f64, c.h as f64);
            (c.x as f64 + x, c.y as f64 + y)
        })
    }

    /// The toolbar's. (None in full screen.)
    pub fn button(&self, act: Act) -> Option<(i32, i32)> {
        let i = TOOLBAR.iter().position(|b| b.act == Some(act)).unwrap();
        self.v.app(|a| a.chrome.buttons.get(i).filter(|_| !a.full).map(|r| (r.x + r.w / 2, r.y + r.h / 2)))
    }

    pub fn wheel(&self, (x, y): (i32, i32), delta: i32, mods: Mods) {
        wheel(self.win(), x, y, delta, mods);
        self.quiet();
    }

    pub fn resize(&self, client: (i32, i32)) {
        self.win().seen(|s| s.client = client);
        sized(self.win());
        self.quiet();
    }

    pub fn answer(&self, a: Answer) {
        self.win().seen(|s| s.answers.push_back(a));
    }

    pub fn asked(&self) -> Vec<Ask> {
        self.win().seen(|s| std::mem::take(&mut s.asked))
    }

    /// Press button `id` of the saver's box.
    pub fn press(&self, id: Id) {
        self.there(self.tool(|t| t.saver.button_at(id)));
    }

    /// A click at `at` in the window that came last.
    pub fn there(&self, at: (i32, i32)) {
        let win = self.tool(|t| t.saver.window().or(t.previewer.second()).expect("another window"));
        for what in [Pointer::Move, Pointer::Press, Pointer::Release] {
            win.hear(Event::Pointer { what, x: at.0, y: at.1, mods: NONE });
        }
        self.quiet();
    }

    pub fn wait(&self) {
        self.until("the save's end", |t| !t.saver.busy());
    }

    pub fn keys(&self) -> bool {
        self.v.app(|a| a.tools.keys.is_some())
    }

    pub fn crop(&self) -> Option<[f64; 5]> {
        self.tool(|t| t.over.crop.as_ref().map(|b| [b.cx, b.cy, b.w, b.h, b.angle]))
    }

    fn in_the_middle(&self, x: f64, y: f64) -> bool {
        self.crop().is_some_and(|b| near(Some(b), [x, y, b[2], b[3], 0.0]))
    }

    fn angle(&self) -> (String, f64) {
        self.tool(|t| (t.panel.host.tree.text(id::ANGLE).into(), t.over.crop.as_ref().unwrap().angle))
    }

    /// What must be so after everything.
    pub fn agrees(&self) {
        let keys = self.keys();
        let (panel, over, ticked) = self.v.app(|a| (a.layout.panel.w > 0, a.tools.over.is_some(), a.chrome.texts.checked));
        let hint = self.v.app(|a| a.tools.hint().map(String::from));
        self.tool(|t| {
            let (now, m, over_, tree) = (&t.panel.now, &t.panel.model, &t.over, &t.panel.host.tree);
            assert!(keys || tree.focus.is_none(), "{:?} looks as if it had the keyboard", tree.focus);
            assert_eq!((&now.crop, now.held), (&over_.crop, over_.held()));
            let (save, preview) = (t.saver.state(), t.previewer.state());
            assert_eq!(hint.as_deref(), t.hint());
            assert_eq!(ticked, t.open);
            if !t.open {
                assert!(!panel && !over && over_.crop.is_none() && !keys && !t.panel.popup(), "{panel} {over} {keys}");
                return;
            }
            assert!(panel && t.waits.is_none());
            assert_eq!((now.busy, now.result), (save.busy || preview.busy, save.result));
            assert_eq!(over_.locked, save.busy);
            assert_eq!(over_.crop.is_some(), m.cropping && now.picture.is_some() && !now.soon, "{now:?}");
            if let Some(b) = &over_.crop {
                assert_eq!((m.thirds, m.trim_line()), (over_.thirds, over_.safe));
                assert!(tree.typed || tree.text(id::ANGLE) == shown(words::degrees(b.angle), 2), "{} {}", tree.text(id::ANGLE), b.angle);
            }
        });
    }

    /// Only these files are there: no `.part`, nothing half made.
    pub fn has(&self, more: &[&str]) {
        let mut names: Vec<_> = std::fs::read_dir(&self.dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.retain(|n| !["1.tif", "2.tif", "3.tif"].contains(&n.as_str()));
        names.sort();
        let mut more = more.to_vec();
        more.sort();
        assert_eq!(names, more);
    }

    pub fn end(self) {
        self.agrees();
        self.v.end(self.dir);
    }
}

// ---------------------------------------------------------------- open and closed

/// By its key, its button and Esc, as the program itself makes it: at the first use,
/// not before. What the window shows with it goes when it is closed.
#[test]
fn it_comes_and_goes() {
    let dir = pictures("crop-comes", &[("1.tif", 2000, 1000, RED), ("2.tif", 300, 200, GREEN)]);
    let v = Viewer::open(Some(dir.join("1.tif")), (1200, 900));
    v.until_shown("1.tif");
    let there = |v: &Viewer| v.app(|a| tool_in(a).is_some());
    let shown = |v: &Viewer| v.app(|a| (a.layout.panel.w, a.tools.over.is_some(), a.chrome.texts.checked, a.view.fitted));
    assert!(!there(&v));
    let before = v.app(|a| (a.layout, a.view, a.buf.as_ref().unwrap().copy_rect(a.layout.canvas)));
    let rig = Rig { v, dir };
    let ways: [&dyn Fn(&Rig); 4] = [&|r| r.c(), &|r| r.click_at(r.button(Act::Crop).unwrap()), &|r| assert!(r.key(Key::Char('C'), SHIFT)), &|r| assert!(r.key(Key::Escape, NONE))];
    for (k, (open, close)) in [(0, 0), (1, 1), (0, 3), (1, 0), (2, 1), (1, 3)].into_iter().enumerate() {
        ways[open](&rig);
        assert!(there(&rig.v));
        assert_eq!(shown(&rig.v), (357, true, true, true), "{k}");
        // The crop is off until it is ticked, and stays as it was then.
        if k == 0 {
            assert_eq!((rig.crop(), rig.line()), (None, VIEW_HINT.into()));
            rig.click(id::CROP);
        }
        assert!(near(rig.crop(), [1000.0, 500.0, 1777.7777777777778, 1000.0, 0.0]) && rig.line() == CROP_HINT, "{k}: {:?} {}", rig.crop(), rig.line());
        ways[close](&rig);
        assert_eq!(shown(&rig.v), (0, false, false, true), "{k}");
        assert_eq!(rig.line(), VIEW_HINT);
        assert!(before == rig.v.app(|a| (a.layout, a.view, a.buf.as_ref().unwrap().copy_rect(a.layout.canvas))), "{k}: the window as before");
        assert_eq!(rig.v.app(|a| a.tools.open.len()), 1, "one for good");
    }
    assert!(!rig.key(Key::Escape, NONE), "Esc is nobody's now");
    // Not before the first frame.
    rig.v.app(|a| {
        a.after_first_done = false;
        assert!(!a.act(Act::Crop) && !a.act(Act::SaveAs));
        a.after_first_done = true;
    });
    assert_eq!(shown(&rig.v).0, 0);
    rig.end();
}

/// Without a picture the panel is there and says so, and nothing can be saved.
#[test]
fn without_a_picture() {
    let v = Viewer::open(None, (1200, 900));
    v.until("the window", |a| a.after_first_done);
    let rig = Rig { v, dir: pictures("crop-none", &[]) };
    assert!(rig.key(Key::Char('s'), CTRL));
    assert!(rig.asked().is_empty());
    rig.c();
    assert!(rig.is_open());
    assert_eq!(rig.panel(|p| (p.host.tree.node(id::PICTURE).unwrap().words.clone(), p.host.tree.usable(id::EXPORT_NOW as usize))), (words::NO_IMAGE.into(), false));
    rig.click(id::CROP);
    assert_eq!((rig.crop(), rig.line()), (None, VIEW_HINT.into()));
    std::fs::write(rig.dir.join("1.tif"), crate::viewer::app_start::tiff(2000, 1000, |_, _| RED)).unwrap();
    rig.v.app(|a| a.open_path(rig.dir.join("1.tif"), crate::viewer::opener::Trigger::Open));
    rig.until_there();
    assert_eq!((rig.crop().is_some(), rig.line()), (true, CROP_HINT.into()));
    rig.end();
}

/// The line of what the format can't keep of the picture: of the one that is there and
/// the format that is chosen; of a drawing once it is known whether anything in it is
/// clear.
#[test]
fn what_the_format_loses() {
    use dfv_engine::rich::{Picture, Samples};
    let dir = pictures("crop-loses", &[("1.tif", 200, 100, RED)]);
    let svg = |wide| format!("<svg xmlns='http://www.w3.org/2000/svg' width='90' height='60'><rect width='{wide}' height='60' fill='#406080'/></svg>");
    std::fs::write(dir.join("2.svg"), svg(50)).unwrap();
    std::fs::write(dir.join("3.svg"), svg(90)).unwrap();
    let deep = Picture { width: 90, height: 60, alpha: true, samples: Samples::U16((0..90 * 60 * 4).map(|i| (i * 11) as u16).collect()) };
    let none = std::sync::atomic::AtomicI32::new(0);
    dfv_engine::export::png::write_rich(&dir.join("4.png"), &deep, [0, 0, 90, 60], None, 96.0, 1, &none).unwrap();
    let rig = Rig::of(dir, "1.tif", (1200, 1000), 96);
    rig.c();
    let line = || rig.panel(|p| (p.now.loses.clone(), p.host.tree.node(id::LOSES).unwrap().words.clone()));
    let is = |want: &str| assert_eq!(line(), (want.to_string(), want.to_string()), "{}", rig.name());
    let to = |name: &str| {
        rig.v.app(|a| a.open_path(rig.dir.join(name), crate::viewer::opener::Trigger::Open));
        rig.until_there();
        rig.until("its load", |_| true);
        assert_eq!(rig.name(), name);
    };
    rig.format("jpeg");
    is("");
    to("2.svg");
    is("JPEG keeps no transparency.");
    rig.format("png");
    is("");
    rig.format("jpeg");
    is("JPEG keeps no transparency.");
    to("3.svg");
    is("");
    to("4.png");
    is("JPEG keeps 8 of the 16 bits, and no transparency.");
    rig.format("tga");
    is("TGA keeps 8 of the 16 bits.");
    rig.format("hdr");
    is("Radiance HDR keeps about 8 of the 16 bits, and no transparency.");
    rig.format("tiff");
    is("");
    rig.format("jpeg");
    to("1.tif");
    is("");
    rig.end();
}

/// It opens again as it was, but with the keyboard on the picture and a new box, and
/// has nothing to say of the result once another picture is there.
#[test]
fn it_opens_again() {
    let rig = Rig::new("again", (1200, 1000), 96);
    let state = |rig: &Rig| rig.panel(|p| (p.host.tree.focus, p.popup(), p.now.result, p.now.progress, p.host.tree.usable(id::OPEN_RESULT as usize)));
    let saved = (None, false, true, Progress::Percent(100), true);
    // (With the keyboard in a number C is no letter for it, and an open list keeps it:
    // by the button.)
    let again = |rig: &Rig| {
        for _ in 0..2 {
            rig.click_at(rig.button(Act::Crop).unwrap());
            rig.agrees();
        }
    };
    rig.click(id::PRINT);
    rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
    rig.click(id::EXPORT_NOW);
    rig.wait();
    assert_eq!(state(&rig), (Some(id::EXPORT_NOW), false, true, Progress::Percent(100), true));
    rig.click(id::WIDTH);
    rig.key(Key::Char('a'), CTRL);
    rig.key(Key::Char('9'), NONE);
    rig.key(Key::Char('0'), NONE);
    again(&rig);
    assert_eq!((state(&rig), rig.keys(), rig.panel(|p| p.model.print[0].clone())), (saved, false, "90".into()));
    rig.agrees();
    rig.click(id::FORMAT);
    assert!(rig.panel(|p| p.popup()));
    again(&rig);
    assert_eq!((state(&rig), rig.keys()), (saved, false));

    // By Esc, with the keyboard in the panel.
    rig.click(id::LARGEST);
    assert!(rig.keys());
    rig.key(Key::Escape, NONE);
    assert!(!rig.is_open());
    rig.c();
    assert_eq!((state(&rig), rig.keys()), (saved, false));
    rig.agrees();

    // Another picture came meanwhile.
    rig.key(Key::Escape, NONE);
    rig.key(Key::PageDown, NONE);
    rig.until_there();
    rig.c();
    assert_eq!(state(&rig), (None, false, false, Progress::Over, false));
    assert_eq!(rig.panel(|p| p.now.picture.as_ref().map(|p| p.name.clone())), Some("2.tif".into()));
    rig.end();
}

/// The panel of a tool under it was as wide: nothing about the window is new then.
#[test]
fn it_has_its_place_over_another_panel() {
    struct Column;
    impl Tool for Column {
        fn panel(&self) -> Option<f64> {
            Some(WIDTH)
        }
        fn draw(&mut self, _: &mut BackBuffer, _: Rect, _: &Shown) {}
    }
    let rig = Rig::closed("over", (1200, 1000), 96);
    let id = rig.v.app(|a| a.add_tool(Box::new(Column), true));
    rig.quiet();
    let place = rig.v.app(|a| a.layout.panel);
    rig.c();
    assert!(place.w > 0);
    assert_eq!((rig.panel(|p| p.host.tree.view), rig.v.app(|a| a.layout.panel)), (place, place));
    rig.v.app(|a| a.close_tool(id));
    rig.end();
}

// ------------------------------------------------------- the panel beside the box

/// Over a list the wheel brings the keyboard from the picture, and a click on the
/// picture takes it away.
#[test]
fn the_wheel_brings_the_keyboard() {
    let rig = Rig::new("wheel", (1200, 1000), 96);
    let format = || rig.panel(|p| (p.model.format.key, p.host.tree.focus));
    rig.click_at(rig.beside_the_box());
    assert!(!rig.keys());
    let before = rig.crop();
    // (Not over a button.)
    rig.wheel(rig.at(id::LEVEL), -120, NONE);
    assert_eq!((format(), rig.keys()), (("jpeg", None), false));
    rig.wheel(rig.at(id::FORMAT), -120, NONE);
    assert_eq!((format(), rig.keys()), (("png", Some(id::FORMAT)), true));
    rig.key(Key::Up, NONE);
    assert_eq!((format(), rig.crop()), (("jpeg", Some(id::FORMAT)), before));
    rig.agrees();
    rig.click_at(rig.beside_the_box());
    assert_eq!((format(), rig.keys()), (("jpeg", None), false));
    rig.key(Key::Char(']'), NONE);
    assert_ne!(rig.crop(), before);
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
            rig.typed(typed);
            rig.wheel(rig.on_the_box((0.0, 0.0)), 1200, CTRL);
            assert_eq!(rig.angle(), (typed.into(), 5.0));
            match end {
                0 => drop(rig.key(Key::Enter, NONE)),
                1 => drop(rig.key(Key::Tab, NONE)),
                _ => rig.click_at(rig.beside_the_box()),
            }
            assert_eq!(rig.angle(), (format!("{is:.2}"), is), "{typed:?}, {end}");
            rig.agrees();
        }
    }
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

/// So does one when a button there only zooms, or does nothing at all; and the panel
/// keeps the keyboard, the button what it does.
#[test]
fn a_list_closes_when_the_toolbar_is_clicked() {
    let rig = Rig::new("elsewhere", (1200, 1000), 96);
    let zoom = |rig: &Rig| rig.v.app(|a| a.view.zoom);
    for (act, zooms) in [(Act::ZoomIn, true), (Act::Fit, true), (Act::Fit, false)] {
        rig.click(id::FORMAT);
        assert!(rig.panel(|p| p.popup()), "{act:?}");
        let (keys, was) = (rig.keys(), zoom(&rig));
        rig.click_at(rig.button(act).unwrap());
        assert_eq!((rig.panel(|p| p.popup()), rig.keys(), zoom(&rig) != was), (false, keys, zooms), "{act:?}");
        rig.agrees();
    }
    rig.end();
}

/// The box is dragged: the panel follows, no arrow comes over the picture, and the
/// tool closed in the middle of it ends it.
#[test]
fn the_box_is_dragged() {
    let rig = Rig::new("dragged", (1200, 900), 96);
    rig.wheel(rig.on_the_box((0.0, 0.0)), 360, SHIFT);
    let was = rig.crop().unwrap();
    let (x, y) = rig.on_the_box((0.0, 0.0));
    moved(rig.win(), x, y, false, NONE);
    assert_eq!((rig.v.app(|a| a.cursor()), rig.v.app(|a| a.arrows.iter().all(|a| !a.visible))), (Some(Cursor::Move), true));
    pressed(rig.win(), x, y, true, NONE);
    moved(rig.win(), x + 30, y - 10, true, NONE);
    rig.quiet();
    assert!(rig.panel(|p| p.now.held) && rig.v.app(|a| a.drag.is_none()));
    let now = rig.crop().unwrap();
    assert!(now[0] > was[0] && now[1] < was[1] && now[2..] == was[2..], "{was:?} {now:?}");
    rig.agrees();
    assert_eq!(rig.line(), CROP_HINT);
    // Over the panel too, and it ends there.
    let (px, py) = rig.at(id::PRINT);
    moved(rig.win(), px, py, true, NONE);
    let over = rig.crop();
    assert_ne!(over, Some(now));
    released(rig.win(), px, py, true, NONE);
    for (x, y) in [(px, py - 5), (x, y)] {
        moved(rig.win(), x, y, false, NONE);
    }
    rig.quiet();
    assert_eq!((rig.crop(), rig.panel(|p| (p.now.held, p.model.mode))), (over, (false, super::super::model::Mode::Screen)));
    rig.agrees();
    let (x, y) = rig.on_the_box((0.0, 0.0));
    moved(rig.win(), x, y, false, NONE);
    pressed(rig.win(), x, y, true, NONE);
    rig.c();
    moved(rig.win(), x + 60, y - 10, true, NONE);
    assert_eq!((rig.v.app(|a| (a.drag, a.view.fitted)), rig.v.app(|a| a.cursor())), ((None, true), None), "no drag of the picture");
    released(rig.win(), x + 60, y - 10, true, NONE);
    rig.quiet();
    rig.agrees();
    rig.end();
}

// ----------------------------------------------------------------- "Save as"

/// It needs no panel: the question, the options, the file; what was chosen is there
/// the next time, and in the panel.
#[test]
fn save_as_without_the_panel() {
    let rig = Rig::closed("as", (1200, 900), 96);
    let file = rig.dir.join("x");
    let filter = offered().iter().position(|f| f.key == "jxl").unwrap();
    let way = |rig: &Rig, k: usize| match k {
        0 => assert!(rig.key(Key::Char('s'), CTRL)),
        _ => rig.click_at(rig.button(Act::SaveAs).unwrap()),
    };
    for k in 0..2 {
        rig.answer(Answer::File { path: file.clone(), filter });
        way(&rig, k);
        let asked = rig.asked();
        let [Ask::Save { title, start, chosen, .. }] = &asked[..] else { panic!("{asked:?}") };
        assert_eq!((title.as_str(), start.file_name().unwrap().to_str().unwrap()), ("Save as", ["1.png", "1.jxl"][k]));
        assert_eq!(*chosen, [offered().iter().position(|f| f.key == "png").unwrap(), filter][k]);
        assert!(!rig.is_open() && rig.v.app(|a| a.layout.panel.w == 0 && a.tools.busy()));
        assert_eq!(rig.others().len(), 1, "its options");
        rig.press(super::super::options::id::SAVE);
        rig.wait();
        assert!(rig.line().starts_with("Saved x.jxl"), "{}", rig.line());
        rig.has(&["x.jxl"]);
        std::fs::remove_file(rig.dir.join("x.jxl")).unwrap();
        rig.agrees();
    }
    rig.c();
    assert_eq!(rig.panel(|p| (p.now.result, p.now.progress)), (true, Progress::Percent(100)));
    // What is typed in the panel counts for it, and it has no box.
    rig.click(id::CROP);
    rig.format("jxl");
    rig.click(id::QUALITY);
    rig.key(Key::Char('a'), CTRL);
    rig.key(Key::Char('5'), NONE);
    rig.key(Key::Char('5'), NONE);
    rig.answer(Answer::File { path: file.clone(), filter });
    assert!(rig.key(Key::Char('s'), CTRL));
    rig.press(super::super::options::id::SAVE);
    rig.wait();
    let store = dfv_engine::Store::open(&rig.dir.join("x.jxl"), dfv_engine::Budget::now()).unwrap();
    assert_eq!((store.header().width, store.header().height), (2000, 1000));
    assert_eq!(rig.panel(|p| p.model.quality(p.model.format)), (55, false));
    drop(store);
    rig.end();
}

/// The panel is put away and brought back while a file is saved: the save goes on,
/// the box is fixed, and Esc is the save's first.
#[test]
fn the_panel_goes_while_it_saves() {
    let rig = Rig::new("goes", (1200, 900), 96);
    rig.tool(|t| t.saver.hold(true));
    rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
    rig.click(id::EXPORT_NOW);
    let saving = rig.line();
    assert!(saving.starts_with("Saving x.jpg"), "{saving}");
    rig.agrees();
    let was = rig.crop();
    rig.click_at(rig.on_the_box((0.3, 0.2)));
    rig.key(Key::Char(']'), NONE);
    rig.wheel(rig.on_the_box((0.0, 0.0)), 120, SHIFT);
    assert_eq!(rig.crop(), was);
    rig.key(Key::PageDown, NONE);
    assert_eq!(rig.name(), "1.tif");
    for open in [false, true, false] {
        rig.c();
        assert_eq!((rig.is_open(), rig.line()), (open, saving.clone()));
        rig.agrees();
    }
    assert!(rig.v.app(|a| a.tools.busy()));
    assert!(rig.key(Key::Escape, NONE));
    assert!(rig.line().starts_with("Cancelling"), "{}", rig.line());
    Saver::let_go();
    rig.wait();
    assert_eq!(rig.line(), words::CANCELLED);
    rig.c();
    assert_eq!(rig.panel(|p| (p.now.busy, p.now.progress, p.now.result)), (false, Progress::Over, false));
    assert!(rig.key(Key::Escape, NONE));
    assert!(!rig.is_open());
    rig.has(&[]);
    rig.end();
}

/// The window is closed during a save, and its user keeps it open.
#[test]
fn keep_open_keeps_the_window() {
    let dir = pictures("crop-keep", &[]);
    std::fs::write(dir.join("1.tif"), crate::viewer::app_start::tiff(6000, 4000, super::super::save::tests::photo)).unwrap();
    let rig = Rig::of(dir, "1.tif", (1200, 900), 96);
    rig.c();
    rig.format("png");
    rig.answer(Answer::File { path: rig.dir.join("x.png"), filter: 0 });
    rig.click(id::EXPORT_NOW);
    assert!(rig.tool(|t| t.saver.state().busy));
    rig.win().close();
    rig.quiet();
    assert_eq!(rig.others().len(), 1, "it asks");
    rig.press(super::super::close::KEEP);
    assert!(rig.others().is_empty() && rig.tool(|t| t.saver.state().busy) && rig.line().starts_with("Saving x.png"));
    rig.wait();
    assert!(!rig.win().seen(|s| s.closed) && rig.line().starts_with("Saved x.png"), "{}", rig.line());
    rig.has(&["x.png"]);
    rig.agrees();
    // Nothing is in the way now.
    rig.win().close();
    assert!(rig.win().run(Duration::from_secs(5), || rig.win().seen(|s| s.closed)) || rig.win().seen(|s| s.closed));
    let Rig { v, dir } = rig;
    v.end(dir);
}

// ----------------------------------------------------------------- the preview

/// The preview from the panel, and the settings in both windows. A save gives it up,
/// and its window outlives the panel.
#[test]
fn the_preview() {
    let rig = Rig::new("preview", (1200, 900), 96);
    rig.click(id::PREVIEW);
    rig.until("the preview", |t| !t.previewer.state().busy);
    let [window] = rig.others()[..] else { panic!("no window") };
    assert!(rig.line().starts_with("Preview ready: JPEG, quality 95"), "{}", rig.line());
    assert_eq!(rig.panel(|p| (p.now.busy, p.now.progress)), (false, Progress::Over));
    // Its quality is the panel's.
    window.hear(Event::Key { key: Key::Escape, mods: NONE, repeat: false });
    rig.quiet();
    assert!(rig.others().is_empty(), "Esc closes it");
    rig.click(id::PREVIEW);
    rig.until("the preview", |t| !t.previewer.state().busy);
    let [(quality, at), _] = rig.tool(|t| t.previewer.quality_and_update());
    assert_eq!(quality, "95");
    rig.there(at);
    let window = rig.others()[0];
    for (key, mods) in [(Key::Char('a'), CTRL), (Key::Char('4'), NONE), (Key::Char('0'), NONE), (Key::Tab, NONE)] {
        window.hear(Event::Key { key, mods, repeat: false });
        rig.quiet();
    }
    assert_eq!(rig.panel(|p| (p.model.quality(p.model.format).0, p.host.tree.text(id::QUALITY).to_string())), (40, "40".into()));
    rig.put(id::QUALITY, "77");
    assert_eq!(rig.tool(|t| t.previewer.quality_and_update())[0].0, "77");
    // Given up by a save.
    rig.click(id::PREVIEW);
    rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
    assert!(rig.key(Key::Char('s'), CTRL));
    assert!(!rig.tool(|t| t.previewer.state().busy) && rig.others().len() == 2, "the options, and the preview's window");
    rig.press(super::super::options::id::SAVE);
    rig.wait();
    rig.agrees();
    rig.c();
    assert_eq!((rig.is_open(), rig.others().len()), (false, 1));
    // "Update" there while the panel is away, with the crop on: there is no box.
    rig.asked();
    let [_, (_, at)] = rig.tool(|t| t.previewer.quality_and_update());
    rig.there(at);
    let asked = rig.asked();
    assert!(matches!(&asked[..], [Ask::Message { text, error: true, .. }] if text == words::NO_BOX), "{asked:?}");
    rig.has(&["x.jpg"]);
    rig.end();
}

// ------------------------------------------------------------- a refused picture

/// What can't be read is said in a box, in the reader's words, and that is all: the
/// picture on the screen stays, and every tool works on it as before.
#[test]
fn after_a_refused_picture() {
    let rig = Rig::closed("refused", (1200, 900), 96);
    // (LERC in a TIFF, which is not read; and no picture at all.)
    let mut lerc = crate::viewer::app_start::tiff(300, 200, |_, _| RED);
    let method = lerc.windows(4).position(|tag| tag == [3, 1, 3, 0]).unwrap() + 8;
    lerc[method..method + 2].copy_from_slice(&34887u16.to_le_bytes());
    let line = rig.line();
    for (name, bytes) in [("lerc.tif", &lerc[..]), ("text.png", b"no picture at all"), ("1.tif", b"")] {
        if bytes.is_empty() {
            // One that goes wrong as it is read.
            rig.v.app(|a| a.fail_load("Error -3".into()));
            rig.win().post(Msg::Tool);
        } else {
            std::fs::write(rig.dir.join(name), bytes).unwrap();
            rig.v.app(|a| a.open_path(rig.dir.join(name), crate::viewer::opener::Trigger::Open));
            rig.v.until("the refusal", |a| a.pending_path.is_none());
        }
        rig.quiet();
        let (asked, says) = (rig.asked(), if bytes.is_empty() { "Couldn't read" } else { "Can't open" });
        assert!(matches!(&asked[..], [Ask::Message { text, .. }] if text.starts_with(&format!("{says} {name}:\n"))), "{asked:?}");
        assert_eq!((rig.name(), rig.line() == line), ("1.tif".into(), !bytes.is_empty()), "{}", rig.line());
        assert!(rig.v.app(|a| !a.chrome.texts.bar.visible && a.paging_from.is_some()));

        rig.c();
        if rig.crop().is_none() {
            rig.click(id::CROP);
        }
        assert!(rig.in_the_middle(1000.0, 500.0), "{:?}", rig.crop());
        rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
        rig.click(id::EXPORT_NOW);
        rig.wait();
        assert!(rig.line().starts_with("Saved x.jpg"), "{}", rig.line());
        rig.click(id::PREVIEW);
        rig.until("the preview", |t| !t.previewer.state().busy);
        assert_eq!(rig.others().len(), 1, "{}", rig.line());
        rig.others()[0].close();
        rig.quiet();
        rig.c();
        rig.asked();
        rig.answer(Answer::File { path: rig.dir.join("y.jpg"), filter: 0 });
        assert!(rig.key(Key::Char('s'), CTRL));
        rig.press(super::super::options::id::SAVE);
        rig.wait();
        let store = dfv_engine::Store::open(&rig.dir.join("y.jpg"), dfv_engine::Budget::now()).unwrap();
        assert_eq!((store.header().width, store.header().height), (2000, 1000));
        drop(store);
        rig.asked();
        for made in ["x.jpg", "y.jpg"] {
            std::fs::remove_file(rig.dir.join(made)).unwrap();
        }
    }
    rig.end();
}

// ------------------------------------------------------------------- RAW files

/// A CR2 as it begins, and its first directory: where the JPEG in it is.
pub(super) fn raw_with(file: &Path, (w, h): (u32, u32)) -> Vec<u8> {
    crate::viewer::previews::store(file, &[230, 200, 20].repeat((w * h) as usize), w, h).unwrap();
    let jpeg = std::fs::read(file).unwrap();
    let mut raw = b"II*\0\x10\0\0\0CR\x02\0\0\0\0\0\x04\0".to_vec();
    for (tag, n) in [(0x103u16, 6), (0x106, 32803), (0x111, 70), (0x117, jpeg.len() as u32)] {
        raw.extend([tag.to_le_bytes(), 4u16.to_le_bytes()].concat());
        raw.extend([1u32.to_le_bytes(), n.to_le_bytes()].concat());
    }
    raw.extend([0; 4]);
    raw.extend(jpeg);
    raw
}

/// `file`, which is `raw`, on the screen by the JPEG in it, its own picture held back.
pub(super) fn show_raw(rig: &Rig, file: &Path, raw: &[u8]) {
    std::fs::write(file, raw).unwrap();
    rig.v.app(|a| a.opener.set_hold_raw(true));
    rig.v.app(|a| a.open_path(file.into(), crate::viewer::opener::Trigger::Open));
    rig.v.until("the JPEG in it", |a| a.pending_path.is_none() && a.loaded.is_some() && a.picture.as_ref().unwrap().real_asked);
    rig.quiet();
}

/// That picture comes now. (One of another kind has its name: 1300 x 870.)
pub(super) fn raw_comes(rig: &Rig, file: &Path) {
    std::fs::write(file, [&b"P6 1300 870 255\n"[..], &BLUE.repeat(1300 * 870)].concat()).unwrap();
    rig.v.app(|a| a.opener.set_hold_raw(false));
    rig.v.until("the picture itself", |a| a.picture.as_ref().unwrap().raw == crate::viewer::opener::Raw::Real && a.loaded.is_some());
    rig.quiet();
}

/// A RAW file is shown by the JPEG in it at first. The crop tool, "Save as", Export and
/// the preview ask for the picture itself, say so, and begin when it is there, with
/// its size.
#[test]
fn a_raw_file_is_waited_for() {
    let rig = Rig::closed("raw", (1200, 900), 96);
    let file = rig.dir.join("4.cr2");
    let raw = raw_with(&file, (600, 400));
    let show = |rig: &Rig| show_raw(rig, &file, &raw);
    let comes = |rig: &Rig| {
        assert!(rig.v.app(|a| a.picture.as_ref().unwrap().real_asked), "asked for");
        raw_comes(rig, &file);
    };
    let size = |rig: &Rig| rig.panel(|p| p.host.tree.node(id::PICTURE).unwrap().words.clone());

    // C.
    show(&rig);
    rig.c();
    assert_eq!((rig.is_open(), rig.line()), (false, CROP_WAITS_FOR_RAW.into()));
    // Once more, or Esc: it is off.
    rig.c();
    assert_ne!(rig.line(), CROP_WAITS_FOR_RAW);
    rig.c();
    assert!(rig.key(Key::Escape, NONE) && rig.line() != CROP_WAITS_FOR_RAW);
    rig.c();
    comes(&rig);
    assert!(rig.is_open() && size(&rig).starts_with("4.cr2\n1,300 \u{d7} 870 px"), "{}", size(&rig));
    rig.click(id::CROP);
    assert!(rig.in_the_middle(650.0, 435.0), "{:?}", rig.crop());

    // Another RAW file with the tool open: no box until its size is known; Export and
    // Preview wait.
    for wish in [id::EXPORT_NOW, id::PREVIEW] {
        show(&rig);
        assert_eq!((rig.crop(), size(&rig)), (None, "4.cr2".into()));
        rig.agrees();
        rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
        rig.click(wish);
        let says = if wish == id::PREVIEW { "Making the preview once the RAW data is in\u{2026}" } else { words::EXPORT_WAITS_FOR_RAW };
        assert_eq!((rig.line(), rig.asked().len()), (says.into(), 0));
        assert!(!rig.v.app(|a| a.tools.busy()));
        comes(&rig);
        rig.until("the end", |t| !t.saver.busy() && !t.previewer.state().busy);
        assert!(rig.in_the_middle(650.0, 435.0), "{:?}", rig.crop());
        if wish == id::EXPORT_NOW {
            assert!(rig.line().starts_with("Saved x.jpg"), "{}", rig.line());
            let store = dfv_engine::Store::open(&rig.dir.join("x.jpg"), dfv_engine::Budget::now()).unwrap();
            assert_eq!((store.header().width, store.header().height), (1920, 1080));
            drop(store);
            std::fs::remove_file(rig.dir.join("x.jpg")).unwrap();
        } else {
            assert_eq!(rig.others().len(), 1, "{} {:?}", rig.line(), rig.asked());
            rig.others()[0].close();
        }
        rig.win().seen(|s| s.answers.clear());
        rig.asked();
        rig.agrees();
    }

    // Closed while an export waits: it would have no box.
    show(&rig);
    rig.click(id::EXPORT_NOW);
    rig.key(Key::Escape, NONE);
    assert_eq!((rig.is_open(), rig.line() == words::EXPORT_WAITS_FOR_RAW), (true, false), "the wait first");
    rig.click(id::EXPORT_NOW);
    rig.click_at(rig.button(Act::Crop).unwrap());
    assert!(!rig.is_open());

    // "Save as": the whole picture.
    assert!(rig.key(Key::Char('s'), CTRL));
    assert_eq!((rig.line(), rig.asked().len()), (SAVE_AS_WAITS_FOR_RAW.into(), 0));
    comes(&rig);
    assert!(matches!(rig.asked()[..], [Ask::Save { .. }]));

    // C, and the picture itself can't be had: the JPEG is what there is.
    show(&rig);
    rig.c();
    std::fs::remove_file(&file).unwrap();
    rig.v.app(|a| a.opener.set_hold_raw(false));
    rig.v.until("the end of it", |a| a.picture.as_ref().unwrap().real_failed);
    rig.quiet();
    assert!(rig.is_open() && size(&rig).contains("600 \u{d7} 400 px"), "{}", size(&rig));
    assert!(rig.in_the_middle(300.0, 200.0), "{:?}", rig.crop());
    rig.agrees();
    rig.c();
    rig.c();
    assert!(rig.is_open(), "at once from then on");

    // C, and then another picture: that has nothing to do with it.
    rig.c();
    show(&rig);
    rig.c();
    rig.v.app(|a| a.opener.set_hold_raw(false));
    rig.v.app(|a| a.open_path(rig.dir.join("2.tif"), crate::viewer::opener::Trigger::Open));
    rig.v.until_shown("2.tif");
    assert!(!rig.is_open() && rig.line() != CROP_WAITS_FOR_RAW, "{}", rig.line());
    rig.end();
}

// ------------------------------------------------------- the picture and the window

/// Whatever happens to the window and the picture, the box stays where it is on the
/// picture, and a new picture gets a new one.
#[test]
fn the_window_and_the_picture_change() {
    let rig = Rig::new("window", (1200, 900), 96);
    rig.wheel(rig.on_the_box((0.0, 0.0)), 360, SHIFT);
    rig.key(Key::Char('}'), NONE);
    let was = rig.crop();
    let drawn = |rig: &Rig| {
        // The box is where the picture has it: its outline is white there.
        let (x, y) = rig.on_the_box((0.0, 1.0));
        let near = (-2..=2).any(|d| rig.v.colour_at(x, y + d).iter().all(|c| *c > 180));
        assert!(near, "no line at {x} {y}");
        rig.agrees();
        assert_eq!(rig.crop(), was);
    };
    drawn(&rig);
    for size in [(900, 700), (1500, 800), (640, 480), (1200, 900)] {
        rig.resize(size);
        drawn(&rig);
    }
    // Full screen has the panel too.
    assert!(rig.key(Key::F11, NONE));
    assert_eq!(rig.v.app(|a| (a.full, a.layout.panel.w, a.layout.canvas.h)), (true, 357, 1080));
    drawn(&rig);
    rig.key(Key::Char('}'), NONE);
    rig.key(Key::Char('{'), NONE);
    drawn(&rig);
    assert!(rig.key(Key::Escape, NONE));
    assert!(rig.is_open() && rig.v.app(|a| !a.full), "Esc leaves full screen first");
    drawn(&rig);
    // Minimised, and back.
    rig.win().seen(|s| s.client = (0, 0));
    app_layout_only(&rig);
    rig.key(Key::Char('}'), NONE);
    rig.key(Key::Char('{'), NONE);
    rig.c();
    rig.c();
    rig.resize((1200, 900));
    let new = rig.crop();
    assert!(near(new, [1000.0, 500.0, 1777.7777777777778, 1000.0, 0.0]), "a new box, as it was closed meanwhile: {new:?}");
    rig.agrees();
    // Another scale.
    rig.key(Key::Char('}'), NONE);
    let was = rig.crop();
    for (dpi, size) in [(192, (1800, 1500)), (120, (1300, 1000)), (96, (1200, 900))] {
        rig.win().seen(|s| (s.dpi, s.client) = (dpi, size));
        dpi_changed(rig.win(), dpi, || sized(rig.win()));
        rig.quiet();
        assert_eq!((rig.crop(), rig.v.app(|a| a.layout.panel.w)), (was, crate::viewer::render::scaled(WIDTH, dpi)));
        rig.agrees();
    }
    // Paging, there and back, held down: the last one asked for gets its box.
    for (k, n, name) in [(Key::PageDown, 1, "2.tif"), (Key::PageDown, 1, "3.tif"), (Key::PageUp, 2, "1.tif")] {
        for _ in 0..n {
            key(rig.win(), k, NONE, false);
        }
        rig.until_there();
        assert_eq!(rig.name(), name);
        let (w, h) = rig.v.app(|a| (a.picture.as_ref().unwrap().store.header().width, a.picture.as_ref().unwrap().store.header().height));
        let [cx, cy, bw, bh, angle] = rig.crop().unwrap();
        assert!(near(rig.crop(), [w as f64 / 2.0, h as f64 / 2.0, bw, bh, 0.0]), "{name}: {cx} {cy} {angle}");
        assert!((bw - w as f64).abs() < 1e-6 || (bh - h as f64).abs() < 1e-6);
        assert_eq!(rig.line(), CROP_HINT);
        rig.agrees();
    }
    // The next one has vanished: the picture and its box stay.
    rig.key(Key::Char('}'), NONE);
    let was = rig.crop();
    // (While it is read ahead it can't be deleted by others, as any file that DFV maps.)
    rig.v.until("the end of reading ahead", |a| a.cache.report().inflight.is_none());
    let began = std::time::Instant::now();
    while let Err(e) = std::fs::remove_file(rig.dir.join("2.tif")) {
        assert!(e.raw_os_error() == Some(32) && !crate::tries::over_for_one_that_gives_way(began, Duration::from_secs(2)), "somebody keeps it: {e}");
        std::thread::sleep(Duration::from_millis(5));
    }
    rig.v.app(|a| a.open_path(rig.dir.join("2.tif"), crate::viewer::opener::Trigger::Open));
    rig.until_there();
    assert_eq!((rig.name(), rig.crop()), ("1.tif".into(), was));
    assert!(rig.panel(|p| !p.now.waits && p.host.tree.usable(id::EXPORT_NOW as usize)));
    // And so has this one: it is in memory, so it can be saved.
    std::fs::rename(rig.dir.join("1.tif"), rig.dir.join("gone")).unwrap_or_default();
    rig.asked();
    rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
    rig.click(id::EXPORT_NOW);
    rig.wait();
    assert!(rig.line().starts_with("Saved x.jpg"), "{} {:?}", rig.line(), rig.asked());
    rig.end();
}

/// The window is minimised: it says its size is (0, 0), and nothing else.
fn app_layout_only(rig: &Rig) {
    rig.v.app(|a| a.tell(News::Layout));
    rig.quiet();
}

// ------------------------------------------------------------------ how it looks

/// The whole window with the tool in it.
#[test]
fn the_window_as_it_is_drawn() {
    for (dpi, client) in [(96, (1200, 860)), (192, (2400, 1720))] {
        let dir = pictures(&format!("crop-look{dpi}"), &[]);
        std::fs::write(dir.join("1.tif"), crate::viewer::app_start::tiff(3000, 2000, |x, y| [(x / 16) as u8, (y / 12) as u8, 90])).unwrap();
        let rig = Rig::of(dir, "1.tif", client, dpi);
        rig.c();
        rig.click(id::CROP);
        rig.click(id::THIRDS);
        rig.put(id::ANGLE, "3.4");
        rig.click_at(rig.beside_the_box());
        left();
        rig.quiet();
        rig.v.app(|a| {
            assert!(a.compose());
            // (The strips' own words are in the system's letters.)
            let (canvas, panel) = (a.layout.canvas, a.layout.panel);
            let area = Rect { w: panel.x + panel.w - canvas.x, ..canvas };
            compare_in("tools/crop", a.front().unwrap(), area, &format!("window-{dpi}"));
        });
        rig.end();
    }
}

/// The whole window in the system's letters as PNG files, to look at beside 1.1.0's:
/// `DFV_LOOK=folder`, `DFV_PICTURE=file` (else one made here).
#[test]
#[ignore = "writes pictures to look at"]
fn to_look_at() {
    let Some(look) = std::env::var_os("DFV_LOOK").map(PathBuf::from) else { return };
    for (dpi, client) in [(96, (1500, 960)), (192, (3000, 1920))] {
        let dir = pictures(&format!("crop-look-at{dpi}"), &[]);
        match std::env::var_os("DFV_PICTURE") {
            Some(file) => drop(std::fs::copy(file, dir.join("1.tif")).unwrap()),
            None => std::fs::write(dir.join("1.tif"), tiff(3000, 2000, 8, None, photo)).unwrap(),
        }
        let rig = Rig::plain(dir, "1.tif", client, dpi);
        let save = |what: &str| {
            left();
            rig.quiet();
            let rgb: Vec<u8> = rig.win().seen(|s| s.shown.as_ref().unwrap().chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect());
            write_png(&look.join(format!("{what}_{dpi}.png")), (client.0 as usize, client.1 as usize), &rgb);
        };
        rig.c();
        save("open");
        rig.click(id::CROP);
        rig.put(id::ANGLE, "3.4");
        rig.wheel(rig.on_the_box((0.0, 0.0)), 240, SHIFT);
        save("cropping");
        rig.click(id::PRINT);
        save("print");
        rig.click(id::FREEFORM);
        rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
        rig.click(id::EXPORT_NOW);
        rig.wait();
        save("saved");
        rig.key(Key::F11, NONE);
        rig.key(Key::F11, NONE);
        rig.key(Key::Escape, NONE);
        save("closed");
        rig.end();
    }
}

/// A RAW file that is looked at by the JPEG in it, which stays (P6-V13; `DFV_RAW=file`:
/// that one): each of the four has the sensor's picture developed, once, says so,
/// speaks of its size, and what is saved is `convert`'s, byte for byte.
#[test]
fn a_raw_file_at_rest() {
    use super::super::save::tests::converted;
    let given = std::env::var_os("DFV_RAW").map(PathBuf::from);
    let name = given.as_ref().map_or("1.dng".into(), |f| format!("1.{}", f.extension().unwrap().to_string_lossy()));
    for what in ["Crop", "Save as", "Export", "Preview"] {
        let dir = pictures("crop-rest", &[("0.tif", 300, 200, RED)]);
        let file = dir.join(&name);
        match &given {
            Some(from) => drop(std::fs::copy(from, &file).unwrap()),
            None => std::fs::write(&file, crate::viewer::raw_tests::raw((960, 640), (900, 600))).unwrap(),
        }
        let rig = Rig::of(dir, "0.tif", (1500, 960), 96);
        let size = |rig: &Rig| rig.v.app(|a| a.picture.as_ref().map(|p| (p.store.header().width, p.store.header().height))).unwrap();
        let reals = |rig: &Rig| rig.v.app(|a| a.opener.counts().reals);
        rig.v.app(|a| a.opener.set_hold_raw(true));
        // (These two are in the panel. If that is open as the file comes, it has the
        // sensor's picture developed at once: there is no box on the JPEG.)
        let panel = matches!(what, "Export" | "Preview");
        if panel {
            rig.c();
        }
        rig.v.app(|a| a.open_path(file.clone(), crate::viewer::opener::Trigger::Open));
        rig.v.until("the JPEG", |a| a.pending_path.is_none() && a.loaded.is_some() && a.picture.as_ref().is_some_and(|p| if panel { p.real_asked } else { p.at_rest }));
        rig.quiet();
        rig.v.win.run(Duration::from_millis(50), || false);
        let (jpeg, began) = (size(&rig), std::time::Instant::now());
        assert_eq!((reals(&rig), rig.v.app(|a| a.picture.as_ref().unwrap().real_asked)), (0, panel), "{what}");
        let says = match what {
            "Save as" => {
                rig.answer(Answer::File { path: rig.dir.join("x.png"), filter: 0 });
                assert!(rig.key(Key::Char('s'), CTRL));
                SAVE_AS_WAITS_FOR_RAW
            }
            "Export" => {
                rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
                rig.click(id::EXPORT_NOW);
                words::EXPORT_WAITS_FOR_RAW
            }
            "Preview" => {
                rig.click(id::PREVIEW);
                "Making the preview once the RAW data is in\u{2026}"
            }
            _ => {
                rig.c();
                CROP_WAITS_FOR_RAW
            }
        };
        assert_eq!(rig.line(), says);
        assert!(rig.asked().is_empty() && rig.v.app(|a| a.picture.as_ref().unwrap().real_asked));
        rig.v.app(|a| a.opener.set_hold_raw(false));
        rig.v.until("the sensor's picture", |a| a.picture.as_ref().unwrap().raw == crate::viewer::opener::Raw::Real);
        rig.quiet();
        let (there, real) = (began.elapsed().as_millis(), size(&rig));
        assert!(real != jpeg || given.is_some(), "{real:?}");
        let mut saved = None;
        match what {
            "Crop" => {
                let words = rig.panel(|p| p.host.tree.node(id::PICTURE).unwrap().words.clone());
                let px = format!("{} \u{d7} {} px", crate::viewer::words::thousands(real.0 as u64), crate::viewer::words::thousands(real.1 as u64));
                assert!(words.contains(&px), "{words:?}, not {px:?}");
                rig.click(id::CROP);
                assert!(rig.in_the_middle(real.0 as f64 / 2.0, real.1 as f64 / 2.0), "{:?}", rig.crop());
                rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
                let (options, _) = super::saves::options(&rig);
                rig.click(id::EXPORT_NOW);
                saved = Some(("x.jpg", options));
            }
            "Save as" => {
                // (A PNG is saved without a question.)
                saved = Some(("x.png", "--format png".into()));
            }
            "Export" => saved = Some(("x.jpg", super::saves::options(&rig).0)),
            _ => {}
        }
        rig.until("the end", |t| !t.saver.busy() && !t.previewer.state().busy);
        if let Some((name, options)) = saved {
            assert!(rig.line().starts_with(&format!("Saved {name}")), "{}", rig.line());
            let made = std::fs::read(rig.dir.join(name)).unwrap();
            assert!(made == converted(&file, name, &options), "{what}, {options}: other bytes");
            println!("{what}: {} bytes as convert's, {options}", made.len());
        } else {
            assert_eq!(rig.others().len(), 1, "{}", rig.line());
        }
        println!("{what}: JPEG {jpeg:?}, the sensor's {real:?} after {there} ms");
        assert_eq!((reals(&rig), size(&rig)), (1, real), "{what}");
        rig.end();
    }
}
