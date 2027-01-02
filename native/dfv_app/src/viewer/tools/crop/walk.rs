//! Whatever is done to the window with the tool in it, in any order: `DFV_SEED` and
//! `DFV_WALK` (how many windows, of 320 steps each) for others than each run's own.

use std::time::Duration;

use super::super::panel::id;
use super::super::save::tests::{adobe, converted, photo, tiff};
use super::super::{close, options as chosen, words};
use super::saves::options;
use super::tests::{Rig, CTRL, NONE, SHIFT};
use super::*;
use crate::viewer::app_events::{capture_lost, double_clicked, dpi_changed, left, moved, pressed, released, sized};
use crate::viewer::opener::Trigger;
use crate::viewer::os::{Answer, Event, Win};
use crate::viewer::ui::tests::Dice;

const STEPS: usize = 320;
/// An export with more pixels isn't waited for here.
const MOST: u64 = 6_000_000;

struct Walk {
    rig: Rig,
    d: Dice,
    /// The save under way: its file, the picture it is of, and what `convert` is told
    /// to write the same; and whether it was given up.
    going: Option<(String, String, String)>,
    given_up: bool,
    /// The files saved, whose picture was looked at or not.
    saved: Vec<String>,
    count: Count,
}

#[derive(Default, Debug)]
struct Count {
    steps: u32,
    saves: u32,
    same: u32,
    given_up: u32,
    previews: u32,
    pictures: u32,
    opened: u32,
    closed_while_saving: u32,
}

impl Walk {
    fn anywhere(&mut self) -> (i32, i32) {
        let (w, h) = self.rig.win().seen(|s| s.client);
        (self.d.below(w.max(1) as usize) as i32, self.d.below(h.max(1) as usize) as i32)
    }

    fn mods(&mut self) -> Mods {
        self.d.of(&[NONE, NONE, NONE, SHIFT, CTRL])
    }

    /// One of the panel's controls, if it is on.
    fn control(&mut self) -> Option<crate::viewer::ui::Id> {
        let all: Vec<_> = self.rig.panel(|p| {
            let t = &p.host.tree;
            t.nodes.iter().enumerate().filter(|(i, n)| n.shown && t.usable(*i) && n.hit.w > 0 && !matches!(n.control, Control::Label)).map(|(_, n)| n.id).collect()
        });
        (!all.is_empty()).then(|| self.d.of(&all))
    }

    fn step(&mut self) {
        let (win, open) = (self.rig.win(), self.rig.is_open());
        match self.d.below(30) {
            0..=3 => {
                let k = self.d.of(&[
                    Key::Left, Key::Right, Key::Up, Key::Down, Key::Tab, Key::Enter, Key::Escape, Key::Home, Key::End, Key::Backspace, Key::Delete,
                    Key::PageDown, Key::PageUp, Key::F11,
                ]);
                let mods = self.mods();
                self.rig.key(k, mods);
            }
            4..=6 => {
                let c = self.d.of(&"cCfF01+-=[]{} 23456789.xjptzo".chars().collect::<Vec<_>>());
                self.rig.key(Key::Char(c), NONE);
            }
            7 | 8 if !open => self.rig.c(),
            7..=11 if open => {
                if let Some(id) = self.control() {
                    self.rig.click(id);
                }
            }
            12 if open => {
                if let Some(id) = self.control() {
                    let to = self.d.of(&["3.4", "50", "-7", "1200", "900", "0", "300", "x", ""]);
                    self.rig.put(id, to);
                }
            }
            // The box, or the picture, is dragged, maybe out of the window.
            13..=16 => {
                let grips = [(0.0, 0.0), (1.0, 1.0), (-1.0, 1.0), (1.0, 0.0), (0.0, -1.0)];
                let from = if self.rig.crop().is_some() { self.rig.on_the_box(self.d.of(&grips)) } else { self.anywhere() };
                let button = !self.d.one(8);
                moved(win, from.0, from.1, false, NONE);
                pressed(win, from.0, from.1, button, NONE);
                let mut at = from;
                for _ in 0..1 + self.d.below(5) {
                    at = if self.d.one(4) { self.anywhere() } else { (at.0 + self.d.below(120) as i32 - 60, at.1 + self.d.below(90) as i32 - 45) };
                    let mods = self.mods();
                    moved(win, at.0, at.1, true, mods);
                    if self.d.one(12) {
                        self.rig.key(self.d.of(&[Key::Char('c'), Key::Escape, Key::PageDown, Key::F11]), NONE);
                        self.see_whether_given_up();
                    }
                }
                match self.d.below(12) {
                    0 => capture_lost(),
                    1 => {}
                    _ => released(win, at.0, at.1, button, NONE),
                }
            }
            17 => {
                let at = self.anywhere();
                self.rig.click_at(at);
                if self.d.one(2) {
                    double_clicked(win, at.0, at.1, NONE);
                    released(win, at.0, at.1, true, NONE);
                }
            }
            18 | 19 => {
                let (at, mods) = (self.anywhere(), self.mods());
                let delta = self.d.of(&[120, -120, 360, -240, 30]);
                self.rig.wheel(at, delta, mods);
            }
            20 | 21 => self.export(),
            22 => self.save_as(),
            23 if open && self.d.one(2) => {
                self.rig.click(id::PREVIEW);
                self.count.previews += self.rig.tool(|t| t.previewer.state().busy) as u32;
            }
            // The other windows.
            23 | 24 => {
                if let Some(other) = self.rig.others().first().copied() {
                    let key = self.d.of(&[Key::Enter, Key::Escape, Key::Tab, Key::Char(' '), Key::Char('5')]);
                    match self.d.below(5) {
                        0 => other.close(),
                        _ => other.hear(Event::Key { key, mods: NONE, repeat: false }),
                    }
                }
            }
            25 => {
                let name = self.d.of(&["1.tif", "2.tif", "3.tif", "4.tif", "gone.tif", "none.png"]);
                self.rig.v.app(|a| a.open_path(self.rig.dir.join(name), Trigger::Open));
                self.count.pictures += 1;
            }
            26 => {
                let size = self.d.of(&[(1200, 900), (1500, 1000), (700, 500), (420, 300), (0, 0)]);
                win.seen(|s| s.client = size);
                sized(win);
            }
            27 => {
                let dpi = self.d.of(&[96, 120, 144, 192]);
                win.seen(|s| s.dpi = dpi);
                dpi_changed(win, dpi, || sized(win));
            }
            28 => left(),
            _ => {
                let ms = self.d.below(60) as u64;
                win.run(Duration::from_millis(ms), || false);
            }
        }
    }

    /// (With DFV_SAY, for whoever looks for what went wrong.)
    fn say(&self, what: &str) {
        if std::env::var_os("DFV_SAY").is_some() {
            println!("{}: {what}", self.count.steps);
        }
    }

    fn picture(&self) -> Option<String> {
        // (Not one of the files it saved: they go as soon as they are looked at.)
        let own = |name: &String| ["1.tif", "2.tif", "3.tif", "4.tif"].contains(&&**name);
        self.rig.v.app(|a| a.picture.is_some() && a.pending_path.is_none()).then(|| self.rig.name()).filter(own)
    }

    fn export(&mut self) {
        let (busy, Some(picture)) = (self.rig.tool(|t| t.saver.busy() || !t.open), self.picture()) else { return };
        if busy || self.rig.panel(|p| p.popup()) {
            return;
        }
        self.ready();
        let f = self.d.of(&["jpeg", "png", "tiff", "jpeg", "jxl", "bmp", "gif", "webp"]);
        if offered().iter().any(|o| o.key == f) {
            self.rig.format(f);
        }
        if self.rig.panel(|p| p.model.cropping) && self.rig.crop().is_none() {
            return;
        }
        let small = self.rig.tool(|t| {
            let size = t.panel.now.picture.as_ref().map_or((1, 1), |p| p.size);
            t.panel.model.export(t.over.crop.as_ref(), size).is_ok_and(|o| o.width as u64 * o.height as u64 <= MOST)
        });
        if !small {
            self.rig.click(id::RESOLUTION);
            self.rig.put(id::ACROSS, "640");
            self.rig.put(id::DOWN, "360");
        }
        let name = format!("s{}{}", self.count.saves, self.rig.panel(|p| p.model.format).ext);
        let (options, _) = options(&self.rig);
        self.rig.answer(Answer::File { path: self.rig.dir.join(&name), filter: 0 });
        self.rig.click(id::EXPORT_NOW);
        self.begun(name, picture, options);
    }

    /// The panel can be clicked: no button is held any more, and it has room.
    fn ready(&self) {
        released(self.rig.win(), 1, 1, true, NONE);
        self.rig.resize((1500, 1100));
    }

    fn save_as(&mut self) {
        let Some(picture) = self.picture() else { return };
        if self.rig.tool(|t| t.saver.busy()) {
            return;
        }
        let filter = self.d.below(4);
        let f = offered()[filter];
        let name = format!("s{}{}", self.count.saves, f.ext);
        self.rig.answer(Answer::File { path: self.rig.dir.join(&name), filter });
        self.rig.key(Key::Char('s'), CTRL);
        if self.rig.tool(|t| t.saver.window()).is_some() {
            if self.d.one(4) {
                return self.rig.press(chosen::id::CANCEL);
            }
            self.rig.press(chosen::id::SAVE);
        }
        let (quality, lossless) = self.rig.panel(|p| p.model.quality(f));
        let more = if lossless { " --lossless".into() } else if f.quality > 0 { format!(" --quality {quality}") } else { String::new() };
        self.begun(name, picture, format!("--format {}{more}", f.key));
    }

    /// A save has begun, unless the picture's own size or anything else forbade it.
    fn begun(&mut self, name: String, picture: String, options: String) {
        let there = self.rig.dir.join(&name).exists();
        self.say(&format!("begun {name} there {there} {:?} {}", self.rig.tool(|t| t.saver.state()), self.rig.line()));
        if there || self.rig.tool(|t| t.saver.state().busy) {
            // (The one before may have ended in this same step.)
            self.saved();
            self.count.saves += 1;
            (self.going, self.given_up) = (Some((name, picture, options)), false);
        }
    }

    /// After each step.
    fn look(&mut self) {
        self.rig.win().seen(|s| (s.answers.clear(), s.asked.clear()));
        if self.rig.win().seen(|s| s.client.0 > 0) {
            self.rig.agrees();
        }
        self.see_whether_given_up();
        if !self.rig.tool(|t| t.saver.state().busy) {
            self.saved();
        }
    }

    fn see_whether_given_up(&mut self) {
        let line = self.rig.line();
        self.given_up |= self.going.is_some() && (line.starts_with("Cancelling") || line == words::CANCELLED);
    }

    /// The save has ended: its file is right, or there is none.
    fn saved(&mut self) {
        self.see_whether_given_up();
        let Some((name, picture, options)) = self.going.take() else { return };
        self.say(&format!("ended {name} {} {options}", self.given_up));
        let file = self.rig.dir.join(&name);
        assert!(file.exists() || self.given_up, "{name} was not saved: {}; {options}", self.rig.line());
        assert!(!self.rig.dir.join(format!("{name}.part")).exists());
        if !file.exists() {
            self.count.given_up += 1;
            return;
        }
        let from = self.rig.dir.join(picture);
        assert!(std::fs::read(&file).unwrap() == converted(&from, &name, &options), "{name}: other bytes; {options}");
        self.count.same += 1;
        std::fs::remove_file(&file).unwrap();
        self.saved.push(name);
    }

    /// The window is closed, whatever is going on.
    fn close(mut self) -> (Dice, Count, PathBuf) {
        let win = self.rig.win();
        if self.d.one(2) {
            self.rig.resize((1200, 900));
            if self.rig.v.app(|a| a.full) {
                self.rig.key(Key::F11, NONE);
            }
            (self.rig.v.app(|a| a.tools.keys.is_some()), self.rig.key(Key::Escape, NONE));
            self.see_whether_given_up();
            if self.rig.tool(|t| t.waits.is_none() && !t.saver.busy()) && self.picture().is_some() {
                if !self.rig.is_open() {
                    self.rig.c();
                }
                self.export();
            }
        }
        let gone = |win: Win| win.seen(|s| s.closed);
        for round in 0.. {
            assert!(round < 20, "it doesn't close: {}", self.rig.line());
            if gone(win) {
                break;
            }
            win.close();
            win.run(Duration::from_secs(1), || gone(win) || self.rig.tool(|t| t.saver.window()).is_some());
            if gone(win) {
                break;
            }
            let Some(_) = self.rig.tool(|t| t.saver.window()) else { continue };
            let asks_to_close = self.rig.tool(|t| t.saver.asks_to_close());
            if !asks_to_close {
                self.rig.press(chosen::id::CANCEL);
                continue;
            }
            self.count.closed_while_saving += 1;
            let button = self.d.of(&[close::FINISH, close::STOP, close::KEEP]);
            self.given_up |= button == close::STOP;
            self.say(&format!("closing, {button}: {}", self.rig.line()));
            self.rig.press(button);
            if button != close::KEEP {
                // (It stayed open three times on 2026-12-27, on a PC without memory to spare, and in none of
                // 15,000 closings since with threads held up or a limit: if it does again, this says why.)
                let pressed = self.rig.tool(|t| t.saver.stands());
                let closes = gone(win) || win.run(Duration::from_secs(60), || gone(win));
                let now = || (self.rig.tool(|t| t.saver.stands()), self.rig.v.app(|a| (a.modal, a.tools.busy())));
                assert!(closes, "{button} pressed: {}; {pressed}; {:?}", self.rig.line(), now());
            }
        }
        self.saved();
        let Walk { rig, d, count, .. } = self;
        let Rig { v, dir } = rig;
        drop(v);
        (d, count, dir)
    }
}

/// 3,200 steps at random in ten windows: keys, clicks, drags, the wheel, saves,
/// previews, other pictures, new sizes and scales, full screen, and each window closed
/// in the middle of it. Nothing panics or hangs, the panel, the box, the save and the
/// preview agree after each step, each file is the one `convert` writes, and nothing
/// else stays in the folder.
#[test]
fn any_order() {
    let set = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let (mut d, windows) = (Dice(set("DFV_SEED", 872_210)), set("DFV_WALK", 10));
    let mut dir = crate::viewer::app_start::pictures("crop-walk", &[]);
    for (name, w, h) in [("1.tif", 1500, 1000), ("2.tif", 300, 200), ("3.tif", 700, 1100), ("4.tif", 40, 30)] {
        let profile = adobe();
        std::fs::write(dir.join(name), tiff(w, h, 8, (name == "3.tif").then_some(&profile[..]), photo)).unwrap();
    }
    let mut count = Count::default();
    let counts = windows == 10 && std::env::var_os("DFV_SEED").is_none();
    let mut n = 0;
    // (Whether a save is still going when a window is closed is up to the machine: in ten windows it was so in none on
    // an Intel Mac, 2027-01-02. It has to be seen, so then there are more windows.)
    while n < windows || counts && count.closed_while_saving == 0 && n < 4 * windows {
        n += 1;
        let rig = Rig::of(dir, "1.tif", (1200, 900), 96);
        let mut walk = Walk { rig, d, going: None, given_up: false, saved: vec![], count };
        for _ in 0..STEPS {
            walk.count.steps += 1;
            walk.step();
            walk.rig.quiet();
            walk.look();
        }
        (d, count, dir) = walk.close();
        count.opened += 1;
        let enough = [count.saves > 60, count.same > 40, count.given_up > 2, count.previews > 10];
        assert!(!counts || n != windows || enough == [true; 4], "{count:?}");
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["1.tif", "2.tif", "3.tif", "4.tif"]);
        // Nobody has one of them open for longer than a load takes to end.
        let began = std::time::Instant::now();
        while let Some(held) = names.iter().map(|n| dir.join(n)).find(|p| std::fs::rename(p, p).is_err()) {
            assert!(began.elapsed() < Duration::from_secs(20), "{} is open still, {count:?}", held.display());
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    println!("{count:?}");
    assert!(!counts || count.closed_while_saving > 0, "{count:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}
