//! The panel, handled as the window handles it: pointer, wheel and keys at the
//! places of its controls, on a desk of its own.
//!
//! `{name}.png` is how it is drawn, with the box font, so the same on every
//! system. After a change that is meant to be seen, `DFV_KEEP_SHOTS=1 cargo test
//! tools::panel` writes them anew; look at them before they are committed.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use dfv_engine::export::formats;
use dfv_engine::meta::KEEP_LOCATION;
use dfv_engine::{Budget, Frame, Store};

use super::super::slot::Want;
use super::*;
use crate::viewer::os::Win;
use crate::viewer::render::WINDOW;
use crate::viewer::ui::boxfont::BoxFont;
use crate::viewer::ui::paint::SystemFont;
use crate::viewer::ui::style::{themes, unreadable, Style, Wants};
use crate::viewer::ui::tests::{check_places, compare_in, random_letter, random_text, write_png, Dice};
use crate::viewer::ui::{combo, Letters};

const NONE: Mods = Mods { shift: false, ctrl: false };
const SHIFT: Mods = Mods { shift: true, ctrl: false };
const CTRL: Mods = Mods { shift: false, ctrl: true };

/// A panel in a window of its own that is only thought of.
struct Rig {
    panel: Panel,
    win: Win,
    shown: Shown,
    in_panel: bool,
    now: Instant,
    /// What it wanted drawn again.
    stale: Vec<Rect>,
    /// A picture read from a file.
    picture: Option<(Arc<Store>, Arc<Frame>, StandIn)>,
}

fn boxes(style: &Style) -> Box<dyn Letters> {
    Box::new(BoxFont::new(style))
}

fn system(style: &Style) -> Box<dyn Letters> {
    Box::new(SystemFont::new(style).unwrap())
}

/// The formats 1.1.0 has, as it has them. (Its PDF is a JPEG page and no other, and its
/// JPEG XR has no tick for no loss; ours came with P6-E1 and P6-F12.)
fn of_1_1_0() -> Vec<&'static SaveFormat> {
    static THERE: LazyLock<Vec<SaveFormat>> = LazyLock::new(|| {
        let with_loss = |f: &SaveFormat| matches!(f.key, "pdf" | "jxr");
        formats::SAVE[..16].iter().map(|f| SaveFormat { lossless: f.lossless && !with_loss(f), ..*f }).collect()
    });
    THERE.iter().collect()
}

fn photo() -> Picture {
    Picture { name: "DSC_0001.NEF".into(), size: (6000, 4000), bits: 14, profile: Some("Adobe RGB (1998)".into()), shown_as_srgb: true }
}

impl Rig {
    /// `text`: the size of the words. The panel is `h` pixels high at 96 dpi.
    fn new(dpi: u32, text: f64, h: f64, font: fn(&Style) -> Box<dyn Letters>) -> Rig {
        Rig::wanted(dpi, Wants { contrast: None, text }, h, font)
    }

    /// As the user has set it.
    fn wanted(dpi: u32, wants: Wants, h: f64, font: fn(&Style) -> Box<dyn Letters>) -> Rig {
        let style = Style::of(dpi, &wants);
        let mut panel = Panel::new(of_1_1_0(), |tree| Host::with(tree, style.clone(), font));
        // (Whichever way round `KEEP_LOCATION` is.)
        panel.model.no_location = false;
        let win = Win::open((800, 600), dpi);
        let shown = Shown { panel: Rect { x: 40, y: 30, w: style.px(WIDTH), h: style.px(h) }, dpi, ..Shown::default() };
        let mut rig = Rig { panel, win, shown, in_panel: false, now: Instant::now(), stale: Vec::new(), picture: None };
        rig.does(|p, d| p.news(News::Picture, d));
        rig.does(|p, d| p.news(News::Layout, d));
        rig
    }

    fn does<R>(&mut self, f: impl FnOnce(&mut Panel, &mut Desk) -> R) -> R {
        let picture = self.picture.as_ref().map(|(store, frame, stand_in)| Showing { store, frame, colour: None, loaded: true, stand_in: *stand_in });
        let mut desk = Desk { win: self.win, now: self.now, in_panel: self.in_panel, picture, ..Desk::of_test(self.shown) };
        let out = f(&mut self.panel, &mut desk);
        for want in desk.wants {
            match want {
                Want::Redraw(r) => self.stale.push(r),
                Want::Focus(here) => self.focus(here, false),
                _ => panic!("the panel asks for no more than to be drawn, and the keyboard"),
            }
        }
        out
    }

    fn open(&mut self, picture: Picture) {
        self.does(|p, d| p.picture(Some(picture), d));
    }

    fn tell(&mut self, f: impl FnOnce(&mut Now)) {
        self.does(|p, d| p.tell(d, f));
    }

    /// The middle of a control, or of what of it is clicked, where it is now.
    fn at(&self, id: Id) -> (i32, i32) {
        let t = &self.panel.host.tree;
        let r = t.scrolled(t.node(id).unwrap().hit);
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    fn point(&mut self, what: Pointer, (x, y): (i32, i32)) -> Took {
        if matches!(what, Pointer::Press | Pointer::DoubleClick) {
            if self.panel.pressed {
                // (The next press comes after a release.)
                self.does(|p, d| p.pointer(Pointer::Release, x, y, NONE, d));
            }
            self.focus(inside(self.shown.panel, x, y), false);
        }
        self.does(|p, d| p.pointer(what, x, y, NONE, d))
    }

    /// The window gives the keyboard to the panel (`here`) or to the picture; it says
    /// so only when that is new.
    fn focus(&mut self, here: bool, back: bool) {
        if std::mem::replace(&mut self.in_panel, here) != here {
            self.does(|p, d| p.news(News::Focus { back }, d));
        }
    }

    /// The tool closes, and opens again: the picture has the keyboard.
    fn again(&mut self) {
        self.panel.closed();
        self.in_panel = false;
        self.does(|p, d| p.news(News::Picture, d));
        self.does(|p, d| p.news(News::Layout, d));
    }

    fn click(&mut self, id: Id) {
        let at = self.at(id);
        for what in [Pointer::Move, Pointer::Press, Pointer::Release] {
            assert_eq!(self.point(what, at), Took::Yes);
        }
    }

    /// Down and up at the right end of a control: a list's or a number's arrows.
    fn arrow(&mut self, id: Id, up: bool) {
        let r = self.panel.host.tree.scrolled(self.panel.host.tree.node(id).unwrap().rect);
        let at = (r.x + r.w - 4, if up { r.y + r.h / 4 } else { r.y + r.h * 3 / 4 });
        self.point(Pointer::Press, at);
        self.point(Pointer::Release, at);
    }

    /// True: it was the panel's (or it went from the picture to it, or back).
    fn key(&mut self, key: Key, mods: Mods) -> bool {
        let taken = self.does(|p, d| p.key(key, mods, false, d)) == Took::Yes;
        if !taken && key == Key::Tab {
            self.focus(!self.in_panel, mods.shift);
            return true;
        }
        taken
    }

    fn type_in(&mut self, text: &str) {
        for c in text.chars() {
            assert!(self.key(Key::Char(c), NONE), "{c}");
        }
    }

    /// The time goes on, and the timer comes if one was wanted by then.
    fn after(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
        if self.panel.due().is_some_and(|t| t <= self.now) {
            self.does(|p, d| p.tick(d));
        }
    }

    /// Whether a control is shown and can be used.
    fn on(&self, id: Id) -> bool {
        let t = &self.panel.host.tree;
        t.index(id).is_some_and(|i| t.usable(i))
    }

    /// With a photo open, and the crop on in this mode.
    fn cropping(mode: Id) -> Rig {
        let mut rig = Rig::new(96, 1.0, 860.0, boxes);
        rig.open(photo());
        rig.click(id::CROP);
        rig.click(mode);
        rig.panel.wishes();
        rig
    }

    fn node(&self, id: Id) -> &Node {
        self.panel.host.tree.node(id).unwrap()
    }

    /// The words of a label.
    fn says(&self, id: Id) -> &str {
        &self.node(id).words
    }

    /// What is in a field, a number or a list that can be typed in.
    fn text(&self, id: Id) -> &str {
        self.panel.host.tree.text(id)
    }

    /// All of it, drawn anew.
    fn drawn(&mut self) -> BackBuffer {
        let r = self.shown.panel;
        let mut buf = BackBuffer::new(r.x + r.w + 20, r.y + r.h + 20).unwrap();
        let (w, h) = (buf.w, buf.h);
        buf.fill(Rect { x: 0, y: 0, w, h }, WINDOW);
        self.panel.draw(&mut buf, r, &self.shown);
        buf
    }
}

/// Every control is where its name says.
#[test]
fn each_control_has_its_place() {
    let rig = Rig::new(96, 1.0, 900.0, boxes);
    let nodes = &rig.panel.host.tree.nodes;
    assert!(nodes.len() == id::SHOW_IN_FOLDER as usize + 1 && nodes.iter().enumerate().all(|(i, n)| n.id as usize == i));
}

/// Its words have room in the system's font. (On Linux `os::text_linux` has it
/// tried with every font there is.)
#[test]
pub fn its_words_have_their_places() {
    for dpi in [96, 144, 192] {
        let mut rig = Rig::new(dpi, 1.0, 860.0, system);
        rig.open(photo());
        rig.click(id::CROP);
        for mode in [id::RESOLUTION, id::PRINT, id::FREEFORM] {
            rig.click(mode);
            let host = &rig.panel.host;
            check_places(&host.tree, host.tree.view, host.style(), &*system(host.style()), &format!("the panel at {dpi} dpi, mode {mode}"));
        }
    }
}

/// The panel with the system's font as PNG files, to look at: `DFV_LOOK=folder`.
#[test]
#[ignore = "writes pictures to look at"]
fn to_look_at() {
    let Some(dir) = std::env::var_os("DFV_LOOK").map(PathBuf::from) else { return };
    for (dpi, text, name) in [(96, 1.0, "96"), (192, 1.0, "192"), (96, 1.5, "96_big_words")] {
        let mut rig = Rig::new(dpi, text, 860.0, system);
        let save = |rig: &mut Rig, what: &str| {
            let r = rig.shown.panel;
            let rgb: Vec<u8> = rig.drawn().copy_rect(r).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            write_png(&dir.join(format!("{what}_{name}.png")), (r.w as usize, r.h as usize), &rgb);
        };
        rig.open(photo());
        save(&mut rig, "no_crop");
        rig.click(id::CROP);
        save(&mut rig, "resolution");
        rig.click(id::PRINT);
        save(&mut rig, "print");
        rig.click(id::FREEFORM);
        save(&mut rig, "freeform");
        rig.click(id::FORMAT);
        save(&mut rig, "formats_open");
        rig.key(Key::Escape, NONE);
        rig.tell(|n| (n.busy, n.progress) = (true, Progress::Percent(40)));
        save(&mut rig, "saving");
    }
}

// ------------------------------------------------------------- against 1.1.0

/// `tables/panel_steps.txt`: 1.1.0's own panel (`tables/make_panel.py` says what
/// stands where); or another one, `DFV_STEPS=file`.
fn table() -> impl Iterator<Item = Vec<&'static str>> {
    let text = match std::env::var_os("DFV_STEPS") {
        Some(file) => std::fs::read_to_string(file).unwrap(),
        None => include_str!("../tables/panel_steps.txt").into(),
    };
    // (1.1.0 saved every picture as 8-bit.)
    let text = text.replace("(shown and saved as 8-bit)", "(shown as 8-bit)");
    // (And a PDF of one page.)
    let text = text.replace("PDF (one page)", "PDF").replace("A single page at the size and PPI chosen.", "At the size and PPI chosen.");
    // (Its GIFs had bands, and its icons one size.)
    let text = text.replace("photos will show banding.", "photos may look grainy.").replace("Shrunk onto a square 256 px icon.", "Fitted onto square icons of up to 256 px.");
    let text: &str = String::leak(text);
    text.lines().map(|l| l.split('\t').collect())
}

/// What 1.1.0's panel hasn't, or has no place in its rows.
fn is_ours(n: &Node) -> bool {
    matches!(n.id, id::MANY..=id::MANY_GO | id::LOSES | id::NO_LOCATION | id::NO_DETAILS)
}

fn is_room(n: &Node) -> bool {
    n.control == Control::Label && n.beside && n.grow && n.words.is_empty()
}

fn is_group(n: &Node) -> bool {
    matches!(n.control, Control::Group { .. })
}

/// The same groups, rows, words, lists and tips, in the same order.
#[test]
fn it_has_what_1_1_0_has() {
    let rig = Rig::new(96, 1.0, 900.0, boxes);
    let nodes = &rig.panel.host.tree.nodes;
    let kind = |n: &Node| match &n.control {
        _ if is_room(n) => "room",
        Control::Label => "label",
        Control::Button => "button",
        Control::Tick { .. } => "tick",
        Control::Radio { .. } => "radio",
        Control::Combo { typed: false, .. } => "list",
        Control::Combo { .. } => "typed",
        Control::Field { .. } => "field",
        Control::Number { .. } => "number",
        Control::Progress { .. } => "bar",
        other => panic!("{other:?}"),
    };
    let mut ours: Vec<String> = Vec::new();
    for row in nodes.iter().filter(|n| !is_ours(n)).collect::<Vec<_>>().chunk_by(|_, n| n.beside) {
        // What a control says; a label that says another thing each time, nothing.
        let says = |n: &Node| match n.control {
            Control::Label if n.grow => String::new(),
            Control::Label | Control::Button | Control::Tick { .. } | Control::Radio { .. } => format!(" {}", n.words),
            _ => String::new(),
        };
        ours.push(match &row[0].control {
            Control::Group { on } => format!("group{}\t{}", if on.is_some() { "?" } else { "" }, row[0].words),
            _ => "row".to_string() + &row.iter().map(|n| format!("\t{}{}", kind(n), says(n))).collect::<String>(),
        });
        for (k, n) in row.iter().enumerate() {
            if let Control::Combo { items, .. } = &n.control {
                ours.push(format!("items\t{}\t{}", row[k - 1].words, items.join("\t")));
            } else if !n.tip.is_empty() {
                ours.push(format!("tip\t{}\t{}", n.words, n.tip.replace('\n', "\\n")));
            }
        }
        assert!(row.iter().all(|n| n.inside == row[0].inside));
    }
    let theirs: Vec<String> = table().take_while(|l| l[0] != "do").map(|l| l.join("\t")).collect();
    assert_eq!(ours, theirs);
    for (i, n) in nodes.iter().enumerate().filter(|(_, n)| is_ours(n)) {
        assert_eq!(rig.panel.host.tree.seen(i), n.id > id::MANY_GO && n.id != id::LOSES);
    }
}

/// What the controls say, in the table's order.
fn values(rig: &Rig) -> String {
    let on = |id: Id| match rig.node(id).control {
        Control::Tick { on } | Control::Radio { on } | Control::Group { on: Some(on) } => on,
        _ => unreachable!(),
    };
    let item = |id: Id| match &rig.node(id).control {
        Control::Combo { items, chosen, .. } => items[chosen.unwrap()].clone(),
        _ => unreachable!(),
    };
    let text = |id: Id| match &rig.node(id).control {
        Control::Number { text, suffix, .. } => format!("{text}{suffix}"),
        _ => rig.text(id).to_string(),
    };
    let tick = |id: Id| (on(id) as u8).to_string();
    let mode = ["screen", "print", "free"].into_iter().zip([id::RESOLUTION, id::PRINT, id::FREEFORM]).filter(|m| on(m.1)).map(|m| m.0);
    let format = rig.panel.formats.iter().find(|f| f.label == item(id::FORMAT)).unwrap().key;
    let Control::Combo { chosen: Some(colour), .. } = rig.node(id::COLOUR).control else { unreachable!() };
    [
        mode.collect::<String>(),
        text(id::WIDTH),
        text(id::HEIGHT),
        item(id::SIZE),
        text(id::PPI),
        text(id::ACROSS),
        text(id::DOWN),
        item(id::SCREEN),
        text(id::SCALE),
        text(id::ANGLE),
        tick(id::CROP),
        tick(id::THIRDS),
        tick(id::SAFE),
        format.into(),
        text(id::QUALITY),
        tick(id::LOSSLESS),
        colour.to_string(),
        tick(id::LINEAR),
    ]
    .join("|")
}

/// The same from the model; the angle isn't its own.
fn of_the_model(m: &Model, angle: &str) -> String {
    let (quality, lossless) = m.quality(m.format);
    let tick = |on: bool| (on as u8).to_string();
    [
        ["screen", "print", "free"][m.mode as usize].into(),
        m.print[0].clone(),
        m.print[1].clone(),
        m.size.map_or(words::CUSTOM, |k| words::SIZES[k]).into(),
        m.ppi.clone(),
        m.screen[0].clone(),
        m.screen[1].clone(),
        m.known_screen.map_or(words::CUSTOM.into(), |k| words::screen(words::SCREENS[k])),
        format!("{} %", m.scale),
        format!("{angle}°"),
        tick(m.cropping),
        tick(m.thirds),
        tick(m.safe),
        m.format.key.into(),
        quality.to_string(),
        tick(lossless),
        tick(m.srgb),
        tick(m.linear),
    ]
    .join("|")
}

/// Every step of the table does the same to the model, the box and all that is
/// seen, and asks the window for the same.
#[test]
fn it_does_what_1_1_0_does() {
    let mut rig = Rig::new(96, 1.0, 1100.0, boxes);
    // (Tab stops at our own ticks too.)
    rig.panel.details = false;
    rig.panel.follow();
    let style = Style::dark(96);
    // The table counts what stands in the rows; of the groups too it says whether they are on.
    let of = |f: &dyn Fn(&&Node) -> bool| rig.panel.host.tree.nodes.iter().filter(|n| !is_room(n) && !is_ours(n) && f(n)).map(|n| n.id).collect::<Vec<Id>>();
    let (ids, all) = (of(&|n| !is_group(n)), of(&|_| true));
    let mut want = vec![String::new(); 10];
    let mut steps = 0;
    let mut wrong = Vec::new();
    for line in table().filter(|l| l[0] == "do") {
        for (old, new) in want.iter_mut().zip(&line[3..]).filter(|(_, new)| **new != "~") {
            *old = new.replace("\\n", "\n");
        }
        steps += 1;
        let (what, how) = line[1].split_once(' ').unwrap_or((line[1], ""));
        let word: Vec<&str> = how.split(' ').collect();
        let place = || if word[0] == "crop" { id::CROP } else { ids[word[0].parse::<usize>().unwrap()] };
        let f = |i: usize| word[i].parse::<f64>().unwrap();
        match what {
            "start" => {}
            "click" => rig.click(place()),
            "pick" => {
                rig.arrow(place(), false);
                let t = &rig.panel.host.tree;
                let r = combo::place(t, Some(f(1) as usize), &style, &BoxFont::new(&style)).unwrap();
                for what in [Pointer::Move, Pointer::Press, Pointer::Release] {
                    rig.point(what, (r.x + 20, r.y + r.h / 2));
                }
                assert!(!rig.panel.popup());
            }
            "wheel" => {
                let (x, y) = rig.at(place());
                assert_eq!(rig.does(|p, d| p.wheel(x, y, f(1) as i32 * 120, NONE, d)), Took::Yes);
            }
            "up" | "down" => rig.arrow(place(), what == "up"),
            "into" => {
                rig.click(place());
                assert!(rig.key(Key::Char('a'), CTRL), "step {steps} {}: {:?} {:?}", line[1], rig.panel.host.tree.focus, rig.node(place()));
            }
            "keys" => rig.type_in(how),
            "key" => {
                let (key, mods) = match how {
                    "Tab" => (Key::Tab, NONE),
                    "Backtab" => (Key::Tab, SHIFT),
                    "Enter" => (Key::Enter, NONE),
                    "Space" => (Key::Char(' '), NONE),
                    "Up" => (Key::Up, NONE),
                    "Down" => (Key::Down, NONE),
                    "Left" => (Key::Left, NONE),
                    "Right" => (Key::Right, NONE),
                    "PageUp" => (Key::PageUp, NONE),
                    "PageDown" => (Key::PageDown, NONE),
                    "Home" => (Key::Home, NONE),
                    "End" => (Key::End, NONE),
                    "Backspace" => (Key::Backspace, NONE),
                    _ => panic!("{how}"),
                };
                rig.key(key, mods);
            }
            "leave" => rig.focus(false, false),
            "open" => {
                let profile = (word[3] != "-").then(|| word[3].replace('_', " "));
                rig.open(Picture { name: word[5..].join(" "), size: (f(0) as u32, f(1) as u32), bits: f(2) as u8, profile, shown_as_srgb: word[4] == "1" });
            }
            "box" => {
                let was = rig.panel.now.crop.clone().unwrap();
                let aspect = if was.free { f(2) / f(3) } else { was.aspect };
                let crop = CropBox { cx: f(0), cy: f(1), w: f(2), h: f(3), angle: f(4), aspect, ..was };
                rig.tell(|n| (n.crop, n.held) = (Some(crop), true));
                rig.tell(|n| n.held = false);
            }
            "progress" => rig.tell(|n| n.progress = if f(0) < 0.0 { Progress::Unknown } else { Progress::Percent(f(0) as u32) }),
            "saved" => rig.tell(|n| (n.busy, n.progress, n.result) = (false, Progress::Percent(100), true)),
            "failed" => rig.tell(|n| (n.busy, n.progress) = (false, Progress::Over)),
            _ => panic!("{what}"),
        }
        let asked: Vec<&str> = rig.panel.wishes().into_iter().filter_map(|w| match w {
            Wish::Preview => Some("preview"),
            Wish::Export => Some("export"),
            Wish::Cancel => Some("cancel"),
            Wish::OpenResult => Some("open"),
            Wish::ShowInFolder => Some("show"),
            _ => None,
        }).collect();
        // (A save begins when its dialog was answered.)
        let (busy, bar) = want[9].split_once(' ').unwrap();
        let busy = busy == "1";
        if busy && !rig.panel.now.busy {
            rig.tell(|n| (n.busy, n.progress) = (true, Progress::Percent(0)));
        }

        let t = &rig.panel.host.tree;
        let crop = rig.panel.now.crop.as_ref().map(|b| [b.cx, b.cy, b.w, b.h, b.angle]);
        let theirs: Vec<f64> = want[1].split(' ').filter(|s| !s.is_empty()).map(|s| s.parse().unwrap()).collect();
        let near = crop.is_some() != theirs.is_empty() && crop.iter().flatten().zip(&theirs).all(|(a, b)| (a - b).abs() <= 1e-9 * b.abs().max(1.0));
        let says = |id: Id| if t.node(id).unwrap().shown { t.node(id).unwrap().words.clone() } else { String::new() };
        let colour = match rig.node(id::NOTE).role {
            _ if says(id::NOTE).is_empty() => "",
            Role::Good => "good ",
            Role::Warn => "warn ",
            Role::Bad => "bad ",
            other => panic!("{other:?}"),
        };
        let flags: String = all.iter().zip(want[7].chars()).map(|(&id, want)| {
            let i = t.index(id).unwrap();
            match (t.seen(i), t.usable(i)) {
                // A read-out without words has no line here.
                _ if [id::OUTPUT, id::NOTE, id::SOURCE].contains(&id) && says(id).is_empty() => want,
                (false, _) => '-',
                // While a file is saved the sizes and the crop are off here.
                (true, false) if busy && (id < id::OUTPUT || id >= id::CROP && id <= id::SOURCE) => want,
                (true, on) => if on { '1' } else { '0' },
            }
        }).collect();
        let focus = match t.focus {
            _ if want[8] == "?" => "?".into(),
            _ if !rig.in_panel => "out".into(),
            Some(id::CROP) => "crop".into(),
            Some(id) => ids.iter().position(|&k| k == id).unwrap().to_string(),
            None => "none".into(),
        };
        let shown_bar = match rig.node(id::PROGRESS).control {
            Control::Progress { percent: Some(p) } => p.to_string(),
            _ => "-1".into(),
        };
        let ours = [
            values(&rig),
            if near { want[1].clone() } else { format!("{crop:?}") },
            says(id::PICTURE),
            says(id::OUTPUT),
            format!("{colour}{}", says(id::NOTE)),
            says(id::SOURCE),
            says(id::ABOUT_FORMAT),
            flags,
            focus,
            format!("{} {shown_bar}", busy as u8),
        ];
        let _ = bar;
        for (k, (ours, want)) in ours.iter().zip(&want).enumerate() {
            let new = line[3 + k] != "~" || line[1].starts_with("wheel") || k == 8;
            if ours != want && new {
                wrong.push(format!("step {steps} {}, column {k}:\n  ours {ours}\n  want {want}", line[1]));
            }
        }
        if asked.join(" ") != line[2] {
            wrong.push(format!("step {steps} {}: asked {asked:?} not {}", line[1], line[2]));
        }
        if !t.typed {
            let model = of_the_model(&rig.panel.model, rig.text(id::ANGLE));
            if model != want[0] {
                wrong.push(format!("step {steps} {}, model:\n  ours {model}\n  want {}", line[1], want[0]));
            }
        }
        // The next one begins with their numbers.
        if let Some(b) = rig.panel.now.crop.as_mut().filter(|_| near) {
            (b.cx, b.cy, b.w, b.h, b.angle) = (theirs[0], theirs[1], theirs[2], theirs[3], theirs[4]);
        }
        if wrong.len() > 12 {
            break;
        }
    }
    assert!(wrong.is_empty(), "{steps} steps\n{}", wrong.join("\n"));
    assert!(steps > 2000, "{steps}");
}

// ------------------------------------------------------------- how it looks

/// The pictures that were dropped, above all else: offered, on the way, and over.
#[test]
fn many_were_dropped() {
    let mut rig = Rig::new(96, 1.0, 860.0, boxes);
    rig.open(photo());
    let before = rig.drawn().copy_rect(rig.shown.panel);
    let to = words::many_go("D:\\Photos\\Converted", "JPEG, quality 90", true);
    let offer = Many { list: "a.tif\nb.tif\nholiday 2024.png".into(), to, button: words::convert_many(3), percent: None };
    rig.tell(|n| n.many = Some(offer.clone()));
    compare_in("tools/panel", &rig.drawn(), rig.shown.panel, "dropped_96");
    rig.panel.wishes();
    rig.click(id::MANY_GO);
    assert_eq!(rig.panel.wishes(), [Wish::Many]);
    // Another picture on the screen leaves them there.
    rig.open(Picture { name: "b.png".into(), ..photo() });
    assert_eq!(rig.panel.now.many.as_ref(), Some(&offer));
    rig.tell(|n| n.many = Some(Many { list: "2 of 3 pictures".into(), button: words::STOP_MANY.into(), percent: Some(66), ..offer }));
    compare_in("tools/panel", &rig.drawn(), rig.shown.panel, "converting_96");
    let over = "Saved 2 pictures in D:\\Photos\\Converted\n\nCan't open b.tif:\nThe file is damaged.";
    rig.tell(|n| n.many = Some(Many { list: over.into(), button: words::OK.into(), ..Many::default() }));
    assert!(!rig.node(id::MANY_TO).shown && !rig.node(id::MANY_PROGRESS).shown);
    rig.open(photo());
    rig.tell(|n| n.many = None);
    rig.does(|p, d| p.news(News::Left, d));
    assert!(rig.drawn().copy_rect(rig.shown.panel) == before);
}

/// `{mode}_{dpi}.png`. (Beside the same in the system's font it was held against
/// 1.1.0's: `to_look_at`.)
#[test]
fn it_looks_as_it_did() {
    let modes = [("resolution", id::RESOLUTION), ("print", id::PRINT), ("freeform", id::FREEFORM)];
    for (dpi, text, name, modes) in [(96, 1.0, "96", &modes[..]), (192, 1.0, "192", &modes), (144, 1.0, "144", &modes[1..2]), (96, 1.5, "96_big_words", &modes[1..2])] {
        let mut rig = Rig::new(dpi, text, 860.0, boxes);
        rig.open(photo());
        rig.click(id::CROP);
        for (mode, radio) in modes {
            rig.click(*radio);
            compare_in("tools/panel", &rig.drawn(), rig.shown.panel, &format!("{mode}_{name}"));
        }
    }
    // While a file is saved, with all lines that can be there.
    let mut rig = Rig::cropping(id::PRINT);
    rig.click(id::FORMAT);
    rig.key(Key::Escape, NONE);
    rig.panel.act(Change::Ticked(id::NO_DETAILS, true));
    rig.tell(|n| (n.busy, n.progress, n.loses) = (true, Progress::Percent(40), "JPEG keeps 8 of the 14 bits, and no transparency.".into()));
    compare_in("tools/panel", &rig.drawn(), rig.shown.panel, "saving_96");
}

/// In a contrast theme, a light and a dark one, and with words half as large again:
/// `{theme}_{dpi}.png` and `{theme}_large_{dpi}.png`. All of it is to be seen, nothing
/// is cut off or over another, and every colour can be told from what is behind it.
#[test]
fn as_the_user_has_set_it() {
    for (theme, contrast) in [("light", Some(themes::DESERT)), ("dark", Some(themes::NIGHT)), ("usual", None)] {
        for (text, large) in [(1.0, ""), (1.5, "_large"), (2.25, "")] {
            let wants = Wants { contrast, text };
            for dpi in [96, 192] {
                let mut rig = Rig::wanted(dpi, wants, if text > 2.0 { 2300.0 } else { 900.0 * text }, boxes);
                assert_eq!(unreadable(rig.panel.host.style()), [""; 0]);
                rig.open(photo());
                rig.click(id::CROP);
                rig.click(id::PRINT);
                rig.tell(|n| (n.busy, n.progress, n.loses) = (true, Progress::Percent(40), "JPEG keeps 8 of the 14 bits, and no transparency.".into()));
                let host = &rig.panel.host;
                check_places(&host.tree, host.tree.view, host.style(), host.letters().unwrap(), theme);
                assert!(host.tree.height <= host.tree.view.h, "{} of {}", host.tree.height, host.tree.view.h);
                if text < 2.0 && (contrast.is_some() || text > 1.0) {
                    compare_in("tools/panel", &rig.drawn(), rig.shown.panel, &format!("{theme}{large}_{dpi}"));
                }
            }
        }
    }
    // The same with the system's font.
    for text in [1.5, 2.25] {
        for dpi in [96, 144, 192] {
            let mut rig = Rig::wanted(dpi, Wants { contrast: None, text }, 900.0 * text, system);
            rig.open(photo());
            rig.click(id::CROP);
            for mode in [id::RESOLUTION, id::PRINT, id::FREEFORM] {
                rig.click(mode);
                let host = &rig.panel.host;
                check_places(&host.tree, host.tree.view, host.style(), &*system(host.style()), &format!("{text} at {dpi} dpi, mode {mode}"));
            }
        }
    }
}

// --------------------------------------------------------- what it is told, and tells

#[test]
fn what_goes_on_outside_decides_what_can_be_done() {
    let mut rig = Rig::new(96, 1.0, 860.0, boxes);
    let buttons = |rig: &Rig| [id::PREVIEW, id::EXPORT_NOW, id::CANCEL, id::OPEN_RESULT, id::SHOW_IN_FOLDER].map(|id| rig.on(id));
    assert_eq!((rig.says(id::PICTURE), buttons(&rig)), (words::NO_IMAGE, [false; 5]));
    rig.open(photo());
    assert_eq!(rig.says(id::PICTURE), "DSC_0001.NEF\n6,000 \u{d7} 4,000 px, 14-bit (shown as 8-bit)\nAdobe RGB (1998) (shown as sRGB)");
    assert_eq!(buttons(&rig), [true, true, false, false, false]);
    assert_eq!(rig.panel.wishes(), [Wish::Crop]);

    // The box is gone, but not the crop: what would be saved?
    rig.click(id::CROP);
    rig.tell(|n| n.crop = None);
    assert_eq!(buttons(&rig), [false; 5]);
    rig.click(id::CROP);
    assert_eq!(buttons(&rig), [true, true, false, false, false]);

    // Another one is being opened: none can be saved now.
    rig.does(|p, d| {
        d.opening = true;
        p.news(News::Opening, d);
    });
    assert_eq!((rig.panel.now.waits, buttons(&rig)), (true, [false; 5]));
    rig.does(|p, d| p.news(News::Opening, d));
    assert_eq!((rig.panel.now.waits, buttons(&rig)), (false, [true, true, false, false, false]));

    // A save: the box and the sizes stay as they are, the format can be chosen.
    rig.click(id::CROP);
    rig.click(id::PRINT);
    rig.panel.wishes();
    rig.click(id::EXPORT_NOW);
    assert_eq!(rig.panel.wishes(), [Wish::Export]);
    rig.tell(|n| (n.busy, n.progress) = (true, Progress::Unknown));
    assert_eq!(buttons(&rig), [false, false, true, false, false]);
    assert_eq!([id::CROP, id::LARGEST, id::THIRDS, id::PRINT, id::SIZE, id::PPI].map(|id| rig.on(id)), [false; 6]);
    assert_eq!([id::FORMAT, id::QUALITY, id::COLOUR].map(|id| rig.on(id)), [true; 3]);
    let bar = |rig: &Rig| rig.node(id::PROGRESS).control.clone();
    assert_eq!(bar(&rig), Control::Progress { percent: None });
    for (is, shows) in [(Progress::Percent(7), 7), (Progress::Percent(1000), 100), (Progress::Over, 0)] {
        rig.tell(|n| n.progress = is);
        assert_eq!(bar(&rig), Control::Progress { percent: Some(shows) });
    }
    rig.click(id::CANCEL);
    assert_eq!(rig.panel.wishes(), [Wish::Cancel]);
    // (A RAW file's own picture comes: the save goes on.)
    rig.tell(|n| n.progress = Progress::Percent(30));
    rig.open(photo());
    assert_eq!((bar(&rig), buttons(&rig)), (Control::Progress { percent: Some(30) }, [false, false, true, false, false]));
    rig.panel.wishes();
    rig.tell(|n| (n.busy, n.progress, n.result) = (false, Progress::Percent(100), true));
    assert_eq!(buttons(&rig), [true, true, false, true, true]);
    rig.click(id::OPEN_RESULT);
    rig.click(id::SHOW_IN_FOLDER);
    rig.click(id::PREVIEW);
    assert_eq!(rig.panel.wishes(), [Wish::OpenResult, Wish::ShowInFolder, Wish::Preview]);

    // What the format can't keep, and that it is another one now.
    assert!(!rig.node(id::LOSES).shown);
    rig.tell(|n| n.loses = "JPEG keeps no transparency.".into());
    assert!(rig.node(id::LOSES).shown && rig.says(id::LOSES) == "JPEG keeps no transparency.");
    rig.click(id::FORMAT);
    rig.key(Key::Down, NONE);
    rig.key(Key::Enter, NONE);
    assert_eq!((rig.panel.wishes(), rig.panel.model.format.key), (vec![Wish::Format], "png"));

    // The next picture: nothing of the one before is left.
    rig.open(Picture { name: "b.png".into(), ..photo() });
    assert_eq!((bar(&rig), buttons(&rig)), (Control::Progress { percent: Some(0) }, [true, true, false, false, false]));
    assert!(!rig.node(id::LOSES).shown && rig.panel.now.crop.is_some());
    rig.does(|p, d| p.picture(None, d));
    assert_eq!((rig.says(id::PICTURE), buttons(&rig), rig.panel.now.crop.is_none()), (words::NO_IMAGE, [false; 5], true));
}

/// What it says of a picture comes from the file's own header. A RAW file that is
/// shown by its JPEG for now has no size yet, and no box; Export and Preview wait
/// for the picture itself, so they are on.
#[test]
fn a_picture_as_the_viewer_gives_it() {
    let dir = std::env::temp_dir().join(format!("dfv-panel-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Gr\u{fc}\u{df}e \u{1f600}.png");
    write_png(&file, (5, 3), &[9; 45]);
    let store = Arc::new(Store::open(&file, Budget::now()).unwrap());
    let frame = Arc::new(Frame::new(5, 3).unwrap());
    let mut rig = Rig::new(96, 1.0, 860.0, boxes);
    rig.panel.model.cropping = true;
    for (stand_in, known) in [(StandIn::ForNow, false), (StandIn::ForGood, true), (StandIn::ForNow, false), (StandIn::No, true)] {
        rig.picture = Some((store.clone(), frame.clone(), stand_in));
        rig.does(|p, d| p.news(if stand_in == StandIn::ForGood { News::StandIn } else { News::Picture }, d));
        let of = Picture { name: "Gr\u{fc}\u{df}e \u{1f600}.png".into(), size: (5, 3), bits: 8, profile: None, shown_as_srgb: false };
        assert_eq!((rig.panel.now.picture.as_ref(), rig.on(id::EXPORT_NOW), rig.on(id::PREVIEW)), (Some(&of), true, true), "{stand_in:?}");
        assert_eq!((rig.panel.now.crop.is_some(), rig.says(id::OUTPUT).is_empty(), rig.panel.wishes()), (known, !known, vec![Wish::Crop]), "{stand_in:?}");
        let says = if known { "Gr\u{fc}\u{df}e \u{1f600}.png\n5 \u{d7} 3 px\nno colour profile" } else { "Gr\u{fc}\u{df}e \u{1f600}.png" };
        assert_eq!(rig.says(id::PICTURE), says);
    }
    drop((rig, store));
    std::fs::remove_dir_all(dir).unwrap();
}

/// What is done to the box is asked for, and each line on it.
#[test]
fn the_box_on_the_picture_hears_of_it() {
    let mut rig = Rig::cropping(id::PRINT);
    rig.panel.wishes();
    rig.tell(|n| n.crop.as_mut().unwrap().place(1000.0, 1000.0, 700.0));
    let asked = |rig: &mut Rig, id| {
        rig.click(id);
        (rig.panel.wishes(), rig.panel.now.crop.clone().map(|b| (b.cx, b.cy, b.angle)), rig.panel.model.thirds, rig.panel.model.trim_line())
    };
    let trim = Some((1.0 - 2.0 * 0.25 / 36.0, 1.0 - 2.0 * 0.25 / 24.0));
    assert_eq!(asked(&mut rig, id::THIRDS), (vec![Wish::Lines], Some((1000.0, 1000.0, 0.0)), true, None));
    assert_eq!(asked(&mut rig, id::SAFE), (vec![Wish::Lines], Some((1000.0, 1000.0, 0.0)), true, trim));
    assert_eq!(asked(&mut rig, id::THIRDS), (vec![Wish::Lines], Some((1000.0, 1000.0, 0.0)), false, trim));
    assert_eq!(asked(&mut rig, id::CENTRE), (vec![Wish::Crop], Some((3000.0, 2000.0, 0.0)), false, trim));
    rig.arrow(id::ANGLE, true);
    assert_eq!((rig.panel.wishes(), rig.panel.now.crop.as_ref().unwrap().angle), (vec![Wish::Crop], 0.5));
    assert_eq!(asked(&mut rig, id::LEVEL), (vec![Wish::Crop], Some((3000.0, 2000.0, 0.0)), false, trim));
    assert_eq!(asked(&mut rig, id::LARGEST).0, [Wish::Crop]);
    assert_eq!(rig.panel.now.crop.as_ref().map(|b| (b.w, b.h)), Some((6000.0, 4000.0)));
    // "Custom" is a name for what is there.
    rig.click(id::SIZE);
    rig.key(Key::End, NONE);
    rig.key(Key::Enter, NONE);
    assert_eq!((rig.panel.wishes(), rig.panel.model.size), (vec![], None));
    assert_eq!(asked(&mut rig, id::CROP), (vec![Wish::Crop], None, false, trim));
    rig.click(id::CROP);

    // Another box: the drag of the one before is over. (By a key while the box is held.)
    let others: [fn(&mut Rig); 4] = [
        |rig| _ = rig.key(Key::Char(' '), NONE),
        |rig| rig.panel.act(Change::Ticked(id::CROP, true)),
        |rig| rig.does(|p, d| p.new_box(d)),
        |rig| rig.open(photo()),
    ];
    for (k, other) in others.into_iter().enumerate() {
        rig.click(id::LARGEST);
        rig.panel.wishes();
        rig.tell(|n| n.held = true);
        other(&mut rig);
        assert_eq!((rig.panel.now.held, rig.panel.wishes()), (false, vec![Wish::Crop]), "{k}");
    }
}

/// The tool closes with something typed, held or open, and opens again: nothing of
/// that is left, what was typed counts, and the last result is there while the picture
/// is the same.
#[test]
fn it_can_be_closed_and_opened_again() {
    let quiet = |rig: &Rig| {
        let t = &rig.panel.host.tree;
        (t.focus, t.active, t.hot, t.part, t.list, t.typed) == (None, None, None, None, None, false) && rig.panel.due().is_none() && !rig.in_panel
    };
    let result = |rig: &Rig| (rig.on(id::OPEN_RESULT), rig.on(id::SHOW_IN_FOLDER), rig.node(id::PROGRESS).control.clone());
    let there = (true, true, Control::Progress { percent: Some(100) });
    let mut rig = Rig::cropping(id::PRINT);
    rig.tell(|n| (n.result, n.progress, n.loses) = (true, Progress::Percent(100), "JPEG keeps no transparency.".into()));

    rig.click(id::HEIGHT);
    rig.key(Key::Char('a'), CTRL);
    rig.type_in("30");
    rig.tell(|n| n.crop.as_mut().unwrap().place(1000.0, 1000.0, 500.0));
    rig.panel.wishes();
    rig.panel.closed();
    assert_eq!((rig.panel.wishes(), rig.panel.model.print[1].as_str()), (vec![], "30"));
    rig.again();
    let across = rig.panel.now.crop.as_ref().map(|b| (b.w, b.h));
    assert_eq!((rig.panel.wishes(), rig.text(id::HEIGHT), across), (vec![Wish::Crop], "30", Some((4800.0, 4000.0))));
    assert!(quiet(&rig) && result(&rig) == there && rig.node(id::LOSES).shown);

    let begin: [fn(&mut Rig); 4] = [
        |rig| rig.click(id::FORMAT),
        |rig| _ = rig.point(Pointer::Press, rig.at(id::EXPORT_NOW)),
        |rig| {
            let r = rig.panel.host.tree.scrolled(rig.node(id::ANGLE).rect);
            rig.point(Pointer::Press, (r.x + r.w - 4, r.y + r.h / 4));
            assert!(rig.panel.due().is_some());
        },
        |rig| _ = rig.point(Pointer::Move, rig.at(id::PREVIEW)),
    ];
    let looks = |rig: &mut Rig| rig.drawn().copy_rect(rig.shown.panel);
    rig.again();
    let before = looks(&mut rig);
    for (k, begin) in begin.into_iter().enumerate() {
        begin(&mut rig);
        rig.again();
        // (Nothing is held: the pointer beside it is another's.)
        assert_eq!(rig.point(Pointer::Move, (rig.shown.panel.x - 30, rig.shown.panel.y + 200)), Took::No, "{k}");
        rig.click(id::LEVEL);
        rig.again();
        assert!(quiet(&rig) && result(&rig) == there, "{k}");
        assert!(looks(&mut rig) == before, "{k}");
        // The button comes up where nothing is held any more.
        rig.panel.wishes();
        rig.point(Pointer::Release, rig.at(id::EXPORT_NOW));
        assert_eq!(rig.panel.wishes(), []);
        rig.does(|p, d| p.news(News::Left, d));
    }

    // The Tab key was pressed on the picture, and another tool took it.
    rig.does(|p, d| p.key(Key::Tab, NONE, false, d));
    rig.again();
    assert!(!rig.panel.tab);

    // A save that is given up with it.
    rig.tell(|n| (n.busy, n.progress) = (true, Progress::Percent(7)));
    (rig.panel.now.busy, rig.panel.now.progress) = (false, Progress::Over);
    rig.again();
    assert!(rig.on(id::EXPORT_NOW) && !rig.on(id::CANCEL));

    // The same picture opened again while the tool is there: all anew, as in 1.1.0.
    rig.tell(|n| (n.result, n.progress) = (true, Progress::Percent(100)));
    assert!(result(&rig) == there);
    rig.does(|p, d| p.news(News::Picture, d));
    assert_eq!(result(&rig), (false, false, Control::Progress { percent: Some(0) }));
}

/// What is typed and not finished counts for whatever uses it: also in the list
/// that is opened by the same click.
#[test]
fn what_is_typed_counts_in_time() {
    let mut rig = Rig::cropping(id::PRINT);
    rig.click(id::WIDTH);
    rig.key(Key::Char('a'), CTRL);
    rig.type_in("8.5");
    assert_eq!((rig.panel.wishes(), rig.panel.model.print[0].as_str()), (vec![], "36"));
    rig.click(id::EXPORT_NOW);
    assert_eq!((rig.panel.wishes(), rig.panel.model.print[0].as_str()), (vec![Wish::Crop, Wish::Export], "8.5"));

    // Ctrl+S on the picture, from the panel or not: the keyboard stays.
    rig.click(id::HEIGHT);
    rig.key(Key::Char('a'), CTRL);
    rig.type_in("11");
    rig.does(|p, d| p.take(d));
    assert_eq!((rig.panel.model.print.clone(), rig.panel.host.tree.focus), (["8.5".into(), "11".into()], Some(id::HEIGHT)));

    // The list says "Custom" by the time it opens.
    let custom = words::SIZES.len();
    rig.click(id::SIZE);
    rig.key(Key::Home, NONE);
    rig.key(Key::Enter, NONE);
    assert_eq!(rig.panel.model.size, Some(0));
    rig.click(id::WIDTH);
    rig.type_in("1");
    rig.arrow(id::SIZE, false);
    assert_eq!((rig.panel.model.size, rig.panel.host.tree.list.unwrap().pick), (None, Some(custom)));
    rig.key(Key::Escape, NONE);

    // And before the next picture comes: its box has that shape.
    rig.click(id::HEIGHT);
    rig.key(Key::Char('a'), CTRL);
    rig.type_in("5.5");
    rig.open(photo());
    let across: f64 = rig.panel.model.print[0].parse().unwrap();
    assert_eq!((rig.panel.model.print[1].as_str(), rig.panel.now.crop.as_ref().unwrap().aspect), ("5.5", across / 5.5));

    // The PPI counts from its first letter.
    rig.click(id::PPI);
    rig.key(Key::Char('a'), CTRL);
    rig.type_in("7");
    assert_eq!(rig.panel.model.ppi, "7");
    // With its list open: that stays until a row is chosen.
    rig.arrow(id::PPI, false);
    let row = |rig: &Rig, k| combo::place(&rig.panel.host.tree, Some(k), &Style::dark(96), &BoxFont::new(&Style::dark(96))).unwrap();
    let r = row(&rig, 3);
    rig.point(Pointer::Press, (r.x + 20, r.y + r.h / 2));
    rig.point(Pointer::Release, (r.x + 20, r.y + r.h / 2));
    assert_eq!((rig.panel.model.ppi.as_str(), rig.panel.popup()), (words::PPI_CHOICES[3], false));

    // A box that changes writes over nothing that is being typed.
    for (id, shows, angle) in [(id::WIDTH, "12", 20.0), (id::ANGLE, "3", 30.0), (id::PPI, "42", 40.0)] {
        rig.click(id);
        rig.key(Key::Char('a'), CTRL);
        rig.type_in(shows);
        rig.tell(|n| n.crop.as_mut().unwrap().set_angle(angle, None));
        assert_eq!(rig.text(id), shows);
        rig.key(Key::Enter, NONE);
        assert!(rig.text(id).starts_with(shows), "{}", rig.text(id));
    }

    // A RAW file's own picture comes while a size is typed: that goes on.
    rig.click(id::WIDTH);
    rig.key(Key::Char('a'), CTRL);
    rig.type_in("6");
    rig.open(photo());
    assert_eq!(rig.panel.model.print[0], "6");
    rig.type_in("0");
    rig.key(Key::Enter, NONE);
    assert_eq!(rig.panel.model.print[0], "60");
}

/// The box is turned on the picture while the angle is half typed: at the end field
/// and box say the same, what was typed if it is a number.
#[test]
fn an_angle_typed_while_the_box_is_turned() {
    let ends: [fn(&mut Rig); 4] = [
        |rig| _ = rig.key(Key::Enter, NONE),
        |rig| _ = rig.key(Key::Tab, NONE),
        |rig| rig.click(id::THIRDS),
        |rig| rig.focus(false, false),
    ];
    for (typed, is) in [("0", 0.0), ("", 5.0), ("-", 5.0), ("5", 5.0), ("7.5", 7.5)] {
        for (k, end) in ends.iter().enumerate() {
            let mut rig = Rig::cropping(id::PRINT);
            rig.click(id::ANGLE);
            rig.key(Key::Char('a'), CTRL);
            rig.key(Key::Backspace, NONE);
            rig.type_in(typed);
            rig.tell(|n| n.crop.as_mut().unwrap().set_angle(5.0, None));
            assert_eq!(rig.text(id::ANGLE), typed);
            end(&mut rig);
            assert_eq!((rig.text(id::ANGLE), rig.panel.now.crop.as_ref().unwrap().angle), (&*format!("{is:.2}"), is), "{typed:?}, {k}");
        }
    }
    // An arrow goes on from what is typed, or if that is none from the box's.
    for (typed, is) in [("0", 0.5), ("-", 5.0)] {
        let mut rig = Rig::cropping(id::PRINT);
        rig.click(id::ANGLE);
        rig.key(Key::Char('a'), CTRL);
        rig.type_in(typed);
        rig.tell(|n| n.crop.as_mut().unwrap().set_angle(5.0, None));
        rig.arrow(id::ANGLE, true);
        assert_eq!((rig.text(id::ANGLE), rig.panel.now.crop.as_ref().unwrap().angle), (&*format!("{is:.2}"), is), "{typed:?}");
    }
}

/// "Custom" is over when a size counts that is one of the list: after Enter always,
/// and when the keyboard leaves it, if something set it since it counted last.
#[test]
fn a_size_can_count_when_nobody_typed() {
    let named = |rig: &Rig, list| if list == id::SIZE { rig.panel.model.size } else { rig.panel.model.known_screen };
    // These are chosen, then "Custom", and the keyboard is in the height.
    let custom = |rig: &mut Rig, list, picks: &[usize]| {
        let (field, all) = if list == id::SIZE { (id::HEIGHT, words::SIZES.len()) } else { (id::DOWN, words::SCREENS.len()) };
        for &k in picks.iter().chain(&[all]) {
            rig.arrow(list, false);
            rig.key(Key::Home, NONE);
            (0..k).for_each(|_| _ = rig.key(Key::Down, NONE));
            rig.key(Key::Enter, NONE);
        }
        rig.click(field);
        assert_eq!(named(rig, list), None);
    };
    for (mode, list) in [(id::PRINT, id::SIZE), (id::RESOLUTION, id::SCREEN)] {
        let mut rig = Rig::cropping(mode);
        for picks in [&[0][..], &[]] {
            custom(&mut rig, list, picks);
            rig.key(Key::Enter, NONE);
            assert_eq!(named(&rig, list), Some(0), "{picks:?}");
        }
        for (picks, name) in [(&[][..], None), (&[2, 0], Some(0)), (&[], None), (&[0], Some(0))] {
            custom(&mut rig, list, picks);
            rig.focus(false, false);
            assert_eq!(named(&rig, list), name, "{picks:?}");
            custom(&mut rig, list, picks);
            rig.click(id::PREVIEW);
            assert_eq!(named(&rig, list), name, "{picks:?}");
            custom(&mut rig, list, picks);
            rig.again();
            assert_eq!(named(&rig, list), name, "{picks:?}");
        }
    }

    // A picture that lies the other way turns the print, which sets both.
    let mut rig = Rig::cropping(id::PRINT);
    custom(&mut rig, id::SIZE, &[0]);
    rig.key(Key::Enter, NONE);
    custom(&mut rig, id::SIZE, &[]);
    rig.does(|p, d| p.picture(Some(Picture { size: (4000, 6000), ..photo() }), d));
    assert_eq!(rig.panel.model.size, None);
    rig.focus(false, false);
    assert_eq!(rig.panel.model.size, Some(0));

    // The wheel brings the keyboard to a list, which goes on from that name; over a
    // button it doesn't.
    custom(&mut rig, id::SIZE, &[0]);
    let wheel = |rig: &mut Rig, id| {
        let at = rig.at(id);
        rig.does(|p, d| p.wheel(at.0, at.1, -120, NONE, d));
        rig.panel.model.size
    };
    assert_eq!((wheel(&mut rig, id::PREVIEW), rig.panel.host.tree.focus), (None, Some(id::HEIGHT)));
    assert_eq!(wheel(&mut rig, id::SIZE), Some(1));
    // From the picture, too, also where another tool has just taken the Tab key.
    rig.focus(false, false);
    assert_eq!((wheel(&mut rig, id::PREVIEW), rig.in_panel), (Some(1), false));
    rig.does(|p, d| p.key(Key::Tab, NONE, false, d));
    assert_eq!((wheel(&mut rig, id::SIZE), rig.in_panel, rig.panel.host.tree.focus), (Some(2), true, Some(id::SIZE)));
}

/// An open list closes when the user goes to another picture, not when a RAW file's
/// own picture comes.
#[test]
fn a_list_closes_when_another_picture_comes() {
    let mut rig = Rig::cropping(id::PRINT);
    let of = rig.panel.model.format.key;
    let open = |rig: &mut Rig| {
        rig.click(id::FORMAT);
        rig.key(Key::Down, NONE);
        assert!(rig.panel.popup());
    };
    open(&mut rig);
    rig.open(photo());
    rig.does(|p, d| p.news(News::Opening, d));
    assert!(rig.panel.popup());
    rig.open(Picture { name: "b.png".into(), ..photo() });
    assert!(!rig.panel.popup());
    open(&mut rig);
    rig.does(|p, d| {
        d.opening = true;
        p.news(News::Opening, d);
    });
    assert_eq!((rig.panel.popup(), rig.panel.model.format.key), (false, of));
}

/// While the box is dragged the read-outs follow, and nothing below them moves.
#[test]
fn a_dragged_box_moves_no_control() {
    let mut rig = Rig::cropping(id::PRINT);
    let places = |rig: &Rig| rig.panel.host.tree.nodes.iter().map(|n| n.rect).collect::<Vec<_>>();
    let (before, first) = (places(&rig), rig.says(id::NOTE).to_string());
    let mut box_ = rig.panel.now.crop.clone().unwrap();
    // As small as it goes: what is said of it is another each time.
    for w in (64..2000).rev().step_by(16) {
        box_.place(3000.0, 2000.0, w as f64);
        rig.tell(|n| (n.crop, n.held) = (Some(box_.clone()), true));
        assert_eq!(places(&rig), before, "{w}");
    }
    assert_ne!(rig.says(id::NOTE), first);
    // (That it is not held any more can close a line.)
    rig.tell(|n| n.held = false);
    assert!(!rig.says(id::NOTE).ends_with('\n'));
    assert_eq!(rig.panel.wishes(), []);
    // No more than the lines of words, and "Linear-light", are drawn again.
    rig.stale.clear();
    box_.place(3000.0, 2000.0, 100.0);
    rig.tell(|n| (n.crop, n.held) = (Some(box_), true));
    let drawn: i32 = rig.stale.iter().map(|r| r.w * r.h).sum();
    assert!(drawn > 0 && drawn < rig.shown.panel.w * 150, "{:?}", rig.stale);

    // In large type a warning needs more lines than praise: none goes while the box
    // grows, only when it is let go.
    let mut rig = Rig::new(96, 1.5, 860.0, boxes);
    rig.open(photo());
    rig.click(id::CROP);
    let high = |rig: &Rig| rig.node(id::NOTE).rect.h;
    let mut was = 0;
    for w in (64..6000).step_by(59) {
        box_ = rig.panel.now.crop.clone().unwrap();
        box_.place(3000.0, 2000.0, w as f64);
        rig.tell(|n| (n.crop, n.held) = (Some(box_), true));
        assert!(high(&rig) >= was, "{w}");
        was = high(&rig);
    }
    rig.tell(|n| n.held = false);
    assert!(high(&rig) > 0 && high(&rig) < was);
}

/// The two ticks of 6.4: without all details there is no location either.
#[test]
fn details_can_be_left_out() {
    let mut rig = Rig::cropping(id::PRINT);
    assert!(rig.node(id::NO_LOCATION).shown && rig.node(id::NO_DETAILS).shown);
    let said = |rig: &Rig| [id::NO_LOCATION, id::NO_DETAILS].map(|id| (rig.node(id).control.clone(), rig.node(id).enabled));
    let tick = |on| Control::Tick { on };
    rig.panel.act(Change::Ticked(id::NO_DETAILS, true));
    rig.panel.follow();
    assert_eq!(said(&rig), [(tick(true), false), (tick(true), true)]);
    assert!(rig.panel.model.no_details && !rig.panel.model.no_location);
    rig.panel.act(Change::Ticked(id::NO_DETAILS, false));
    rig.panel.act(Change::Ticked(id::NO_LOCATION, true));
    rig.panel.follow();
    assert_eq!(said(&rig), [(tick(true), true), (tick(false), true)]);
}

// ----------------------------------------------------------------- the keyboard

/// Tab goes through all that can be used and on to the picture, with Shift the
/// other way round; each is where it can be seen, also in a low window.
#[test]
fn tab_goes_through_all_and_out() {
    let mut all = [
        id::PRINT, id::SIZE, id::SWAP_PRINT, id::WIDTH, id::HEIGHT, id::PPI, id::CROP, id::LARGEST, id::CENTRE, id::ANGLE, id::LEVEL,
        id::THIRDS, id::SAFE, id::FORMAT, id::QUALITY, id::COLOUR, id::ABOUT, id::NO_LOCATION, id::NO_DETAILS, id::PREVIEW, id::EXPORT_NOW,
    ];
    for mods in [NONE, SHIFT] {
        let mut rig = Rig::cropping(id::PRINT);
        rig.focus(false, false);
        rig.shown.panel.h = 120;
        rig.does(|p, d| p.news(News::Layout, d));
        let mut went = Vec::new();
        // (Tab on the picture is the window's: it brings the keyboard here.)
        while rig.key(Key::Tab, mods) && rig.in_panel {
            let t = &rig.panel.host.tree;
            let id = t.focus.unwrap();
            went.push(id);
            let (r, v) = (t.scrolled(t.node(id).unwrap().hit), t.view);
            assert!(r.y >= v.y && r.y + r.h.min(v.h) <= v.y + v.h, "{id}: {r:?} in {v:?}");
            assert!(went.len() < 99);
        }
        assert_eq!(went, all);
        assert_eq!(rig.panel.host.tree.focus, None);
        all.reverse();
    }
}

/// What is pressed in the panel is its own wherever it is let go, and nothing else
/// beside it is.
#[test]
fn it_keeps_to_its_place() {
    let mut rig = Rig::cropping(id::PRINT);
    let beside = (rig.shown.panel.x - 30, rig.shown.panel.y + 200);
    let wheel = |rig: &mut Rig| rig.does(|p, d| p.wheel(beside.0, beside.1, -120, NONE, d));
    assert_eq!([rig.point(Pointer::Move, beside), rig.point(Pointer::Press, beside), wheel(&mut rig)], [Took::No; 3]);

    rig.point(Pointer::Press, rig.at(id::EXPORT_NOW));
    assert_eq!([rig.point(Pointer::Move, beside), rig.point(Pointer::Release, beside)], [Took::Yes; 2]);
    assert_eq!((rig.panel.wishes(), rig.panel.host.tree.active, rig.point(Pointer::Move, beside)), (vec![], None, Took::No));
    // The system takes the pointer away: it isn't held any more.
    for news in [News::Lost, News::Left] {
        rig.point(Pointer::Press, rig.at(id::EXPORT_NOW));
        rig.does(|p, d| p.news(news, d));
        assert_eq!((rig.panel.host.tree.active, rig.point(Pointer::Move, beside)), (None, Took::No));
    }
    // The wheel is an open list's from anywhere.
    rig.click(id::FORMAT);
    assert_eq!((wheel(&mut rig), rig.panel.popup()), (Took::Yes, true));
}

/// A click brings the keyboard to what was clicked, and nothing scrolls away under
/// it because the keyboard was elsewhere before.
#[test]
fn a_click_hits_what_is_there() {
    let mut rig = Rig::new(96, 1.0, 200.0, boxes);
    rig.open(photo());
    for by_tab in [true, false] {
        rig.focus(true, true);
        rig.panel.host.enter(true);
        rig.does(|p, d| p.tell(d, |_| ()));
        assert_eq!(rig.panel.host.tree.focus, Some(id::EXPORT_NOW));
        rig.click(id::EXPORT_NOW);
        let scroll = rig.panel.host.tree.scroll;
        if by_tab {
            // Out of the panel at its end.
            assert!(rig.key(Key::Tab, NONE) && !rig.in_panel);
        } else {
            // On the picture, where another tool takes it.
            rig.focus(false, false);
            rig.does(|p, d| p.key(Key::Tab, NONE, false, d));
        }
        rig.panel.wishes();
        let at = rig.at(id::EXPORT_NOW);
        if !by_tab {
            rig.point(Pointer::Move, at);
        }
        rig.point(Pointer::Press, at);
        rig.point(Pointer::Release, at);
        assert_eq!((rig.panel.wishes(), rig.panel.host.tree.scroll), (vec![Wish::Export], scroll), "{by_tab}");
        assert!(scroll > 300, "{scroll}");
    }
    // Minimised, and back: the column is where it was.
    let (scroll, shown) = (rig.panel.host.tree.scroll, rig.shown);
    rig.stale.clear();
    for panel in [Rect::default(), shown.panel] {
        rig.shown.panel = panel;
        rig.does(|p, d| p.news(News::Layout, d));
        assert!(rig.stale.is_empty());
    }
    assert_eq!((rig.panel.host.tree.scroll, rig.panel.host.tree.focus), (scroll, Some(id::EXPORT_NOW)));
}

#[test]
fn escape_closes_a_list_first() {
    let mut rig = Rig::cropping(id::RESOLUTION);
    let on = rig.panel.model.format.key;
    rig.click(id::FORMAT);
    assert!(rig.panel.popup());
    rig.key(Key::Down, NONE);
    assert!(rig.key(Key::Escape, NONE) && !rig.panel.popup());
    assert_eq!(rig.panel.model.format.key, on);
    // Then it is the tool's or the window's, and so are the keys that no control has.
    assert!(!rig.key(Key::Escape, NONE));
    for (key, mods) in [(Key::Char('s'), CTRL), (Key::F11, NONE), (Key::Char('c'), CTRL)] {
        assert!(!rig.key(key, mods), "{key:?}");
    }
    // With the keyboard on the picture none is the panel's.
    rig.focus(false, false);
    assert!(!rig.key(Key::Char(' '), NONE) && !rig.key(Key::Down, NONE));
}

#[test]
fn it_copies_cuts_and_pastes() {
    let mut rig = Rig::cropping(id::PRINT);
    rig.win.set_clipboard("the user's own");
    let clip = |rig: &Rig| rig.win.clipboard().unwrap();
    // Nothing is selected.
    rig.click(id::WIDTH);
    assert!(rig.key(Key::Char('c'), CTRL) && rig.key(Key::Char('x'), CTRL));
    assert_eq!((clip(&rig).as_str(), rig.text(id::WIDTH)), ("the user's own", "36"));
    rig.key(Key::Char('a'), CTRL);
    rig.key(Key::Char('c'), CTRL);
    assert_eq!((clip(&rig).as_str(), rig.text(id::WIDTH)), ("36", "36"));
    rig.click(id::HEIGHT);
    rig.key(Key::Char('a'), CTRL);
    rig.key(Key::Char('x'), CTRL);
    assert_eq!((clip(&rig).as_str(), rig.text(id::HEIGHT)), ("24", ""));
    rig.key(Key::Char('v'), CTRL);
    rig.key(Key::Char('v'), CTRL);
    rig.key(Key::Enter, NONE);
    assert_eq!((rig.panel.model.print[1].as_str(), rig.panel.model.size), ("2424", None));
    // In the list that can be typed in what is pasted counts at once.
    rig.click(id::PPI);
    rig.key(Key::Char('a'), CTRL);
    rig.key(Key::Char('v'), CTRL);
    assert_eq!(rig.panel.model.ppi, "24");
    // A number takes what can be one.
    rig.win.set_clipboard("-12.5\u{b0}");
    rig.click(id::ANGLE);
    rig.key(Key::Char('a'), CTRL);
    rig.key(Key::Char('v'), CTRL);
    rig.key(Key::Enter, NONE);
    assert_eq!(rig.panel.now.crop.as_ref().unwrap().angle, if rig.text(id::ANGLE) == "-12.50" { -12.5 } else { 0.0 });
}

// --------------------------------------------------------------------- the timer

/// A tip after the pointer has rested, an arrow that is held; no timer else.
#[test]
fn it_sleeps_while_nothing_goes_on() {
    let mut rig = Rig::cropping(id::PRINT);
    rig.focus(false, false);
    assert_eq!(rig.panel.due(), None);
    rig.point(Pointer::Move, rig.at(id::OUTPUT));
    assert_eq!(rig.panel.due(), None);
    let at = rig.at(id::PRINT);
    rig.point(Pointer::Move, at);
    assert_eq!(rig.panel.due(), Some(rig.now + Duration::from_millis(700)));
    let before = rig.drawn();
    rig.stale.clear();
    rig.after(699);
    assert!(rig.stale.is_empty() && rig.panel.due().is_some());
    rig.after(1);
    assert!(!rig.stale.is_empty() && rig.panel.due().is_none());
    let r = rig.shown.panel;
    assert!(rig.drawn().copy_rect(r) != before.copy_rect(r));
    rig.does(|p, d| p.news(News::Left, d));
    // The "?" shows its at once.
    rig.click(id::ABOUT);
    let tip = rig.drawn();
    rig.key(Key::Tab, NONE);
    assert!(rig.panel.due().is_none() && rig.drawn().copy_rect(r) != tip.copy_rect(r));

    rig.click(id::FREEFORM);
    let r = rig.panel.host.tree.scrolled(rig.node(id::SCALE).rect);
    let up = (r.x + r.w - 4, r.y + r.h / 4);
    rig.click(id::SCALE);
    rig.key(Key::Down, NONE);
    rig.key(Key::Down, NONE);
    rig.point(Pointer::Press, up);
    assert_eq!(rig.panel.model.scale, 99.0);
    rig.after(499);
    assert_eq!(rig.panel.model.scale, 99.0);
    rig.after(1);
    rig.after(150);
    assert_eq!(rig.panel.model.scale, 101.0);
    // The system takes the pointer away: no release comes.
    rig.does(|p, d| p.news(News::Lost, d));
    assert_eq!(rig.panel.due(), None);
}

// ------------------------------------------------------------------- window.ini

#[test]
fn its_settings_come_back() {
    let mut rig = Rig::cropping(id::PRINT);
    let choose = |rig: &mut Rig, k: usize, quality: &str| {
        rig.panel.act(Change::Chosen(id::FORMAT, k));
        rig.panel.follow();
        rig.click(id::QUALITY);
        rig.key(Key::Char('a'), CTRL);
        rig.type_in(quality);
    };
    // (Of those with a quality one that the engine writes too: the others are left out.)
    let other = |f: &&SaveFormat| f.quality != 0 && f.key != "jpeg" && offered().iter().any(|o| o.key == f.key);
    let other = of_1_1_0().iter().position(other).unwrap();
    choose(&mut rig, other, "33");
    choose(&mut rig, 0, "71");
    rig.panel.model.no_location = true;
    let all = rig.panel.settings();
    assert_eq!((all.len(), all[0].0), (1, "export"));
    let read = |given: &[Section]| {
        let mut rig = Rig::new(96, 1.0, 860.0, boxes);
        rig.panel = Panel::new(of_1_1_0(), |tree| Host::with(tree, Style::dark(96), boxes));
        let mut desk = Desk { win: rig.win, given, ..Desk::of_test(rig.shown) };
        rig.panel.news(News::Picture, &mut desk);
        rig.panel.news(News::Layout, &mut desk);
        rig
    };
    let again = read(&all);
    assert_eq!(again.panel.settings(), all);
    assert_eq!((again.panel.model.format.key, again.text(id::QUALITY)), ("jpeg", "71"));
    assert!(again.panel.model.no_location && !again.panel.model.no_details);

    // Lines that make no sense: as if they weren't there.
    let bad = ["format=exe", "format", "=", "quality/jpeg=many", "quality/jpeg", "quality/exe=50", "lossless/webp=perhaps", "remove_location=2", "remove_details=", "\u{1f30c}=\u{1f30c}", "quality/=5"];
    let bad = bad.map(|l| l.split_once('=').map_or((l.into(), String::new()), |(a, b)| (a.to_string(), b.to_string())));
    let new = read(&[("export", bad.to_vec())]);
    let old = read(&[]);
    assert_eq!(values(&new), values(&old));
    assert_eq!((new.panel.model.no_location, new.panel.model.no_details), (!KEEP_LOCATION, false));
}

// ------------------------------------------------------------------ anything at all

/// Whatever is done, and whatever goes on outside, in windows of any size: it
/// goes on, says what the model says, wants no timer for nothing, and what it
/// wants drawn again is all that changed. (Others with `DFV_SEED=` any number.)
#[test]
fn nothing_stops_it() {
    let seed: u64 = std::env::var("DFV_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(0x2545_f491_4f6c_dd1d);
    std::thread::scope(|s| {
        for k in 1..=4 {
            s.spawn(move || any_steps(&mut Dice(seed.wrapping_mul(2 * k + 1)), 27_000));
        }
    });
}

fn any_steps(d: &mut Dice, steps: usize) {
    let mut rig = Rig::new(96, 1.0, 600.0, boxes);
    let mut buf = BackBuffer::new(1, 1).unwrap();
    let mut round = 0;
    for step in 0..steps {
        if step % 300 == 0 {
            // Now and then a fresh one, with all formats there are.
            rig.panel = Panel::new(offered(), |tree| Host::with(tree, Style { text: d.of(&[1.0, 1.0, 1.5]), ..Style::dark(96) }, boxes));
            (rig.in_panel, round) = (false, round + 1);
            rig.does(|p, d| p.news(News::Picture, d));
            place(&mut rig, &mut buf, d, true);
        }
        let any = d.below(rig.panel.host.tree.nodes.len()) as Id;
        let p = rig.shown.panel;
        let at = match d.below(9) {
            0 => (d.next() as i32, d.next() as i32),
            1 | 2 => (p.x + d.below(400) as i32 - 20, p.y + d.below(700) as i32 - 20),
            _ => rig.at(any),
        };
        let what = d.below(40);
        match what {
            0..=6 => {
                let what = d.of(&[Pointer::Press, Pointer::Release, Pointer::Move, Pointer::DoubleClick]);
                rig.point(what, at);
            }
            7..=14 => {
                rig.point(Pointer::Move, at);
                rig.point(Pointer::Press, at);
                rig.point(Pointer::Release, at);
            }
            15..=22 => {
                let some = [Key::Tab, Key::Char(' '), Key::Enter, Key::Left, Key::Right, Key::Up, Key::Down, Key::PageUp, Key::PageDown, Key::Home, Key::End, Key::Backspace, Key::Delete, Key::Escape, Key::F11];
                let key = if d.one(3) { Key::Char(random_letter(d)) } else if d.one(3) { Key::Char(d.of(&['a', 'c', 'x', 'v', '1', '.'])) } else { d.of(&some) };
                let mods = Mods { shift: d.one(4), ctrl: d.one(4) };
                if d.one(9) {
                    rig.win.set_clipboard(&random_text(d));
                }
                rig.key(key, mods);
            }
            23 | 24 => {
                let delta = d.of(&[120, -120, -7, i32::MAX, i32::MIN]);
                rig.does(|p, d| p.wheel(at.0, at.1, delta, NONE, d));
            }
            25 => {
                let (here, back) = (d.one(2), d.one(2));
                rig.focus(here, back);
            }
            26 => rig.after(d.of(&[1, 150, 500, 700, 90_000_000])),
            27 | 28 => {
                let side = |d: &mut Dice| d.of(&[1, 2, 7, 640, 6000, 100_000, 1 << 24, 4_000_000_000, u32::MAX]);
                let profile = [None, Some(random_text(d))];
                let new = Picture { name: random_text(d), size: (side(d), side(d)), bits: d.next() as u8, profile: d.of(&profile), shown_as_srgb: d.one(2) };
                rig.does(|p, desk| p.picture(Some(new).filter(|_| !d.one(6)), desk));
            }
            29..=31 => {
                // The box is dragged, or let go.
                let f = |d: &mut Dice| (d.below(2_000_001) as f64 / 1e6 - 0.5) * d.of(&[1.0, 1e-9, 1e3]);
                let v = [f(d), f(d), f(d), f(d)];
                let held = !d.one(3);
                rig.tell(|n| {
                    n.held = held;
                    if let Some(b) = &mut n.crop {
                        b.angle = v[3] * 90.0;
                        b.place(v[0] * b.sw, v[1] * b.sh, v[2] * b.sw);
                    }
                });
            }
            32 => {
                let progress = d.of(&[Progress::Over, Progress::Unknown, Progress::Percent(5), Progress::Percent(u32::MAX)]);
                let (busy, result, loses) = (d.one(2), d.one(2), if d.one(2) { random_text(d) } else { String::new() });
                rig.tell(|n| (n.progress, n.busy, n.result, n.loses) = (progress, busy, result, loses));
            }
            33 => {
                let news = d.of(&[News::Left, News::Lost, News::Loaded, News::Opening, News::StandIn, News::Front, News::Layout, News::Dpi]);
                let opening = d.one(2);
                rig.does(|p, d| {
                    d.opening = opening;
                    p.news(news, d);
                });
            }
            34 => place(&mut rig, &mut buf, d, false),
            35 => _ = rig.does(|p, d| p.take(d)),
            36 => {
                rig.again();
                let t = &rig.panel.host.tree;
                assert_eq!((t.focus, t.active, t.hot, t.list, rig.panel.due(), rig.panel.now.held), (None, None, None, None, None, false));
                // (The window draws all of it.)
                if rig.shown.panel.w > 0 {
                    buf = rig.drawn();
                }
                rig.stale.clear();
            }
            37 => _ = rig.panel.cursor(at.0, at.1, &rig.shown),
            _ => {
                rig.key(Key::Char('a'), CTRL);
                for c in d.of(&["12", "8.5", "0", "1e3", "-4", "nan", "720", "999999999999", ".5"]).chars() {
                    rig.key(Key::Char(c), NONE);
                }
            }
        }
        // What the user wants done comes once each.
        let wishes = rig.panel.wishes();
        assert!(wishes.iter().enumerate().all(|(i, w)| !wishes[..i].contains(w)), "{wishes:?}");
        let (t, now) = (&rig.panel.host.tree, &rig.panel.now);
        assert_eq!(now.crop.is_some(), now.picture.is_some() && rig.panel.model.cropping);
        if let Some(b) = &now.crop {
            assert!([b.cx, b.cy, b.w, b.h, b.angle].iter().all(|v| v.is_finite()) && b.w > 0.0 && b.h > 0.0, "{b:?}");
        }
        if rig.panel.due().is_some() {
            let tip = t.hot.and_then(|id| t.node(id)).is_some_and(|n| !n.tip.is_empty());
            assert!(tip || t.part.is_some(), "a timer for nothing: {:?} {:?} {:?} {what} {at:?}", t.hot, t.active, t.list);
        }
        assert!(rig.in_panel || t.focus.is_none(), "{:?} looks as if it had the keyboard", t.focus);
        if !t.typed {
            // (By its number: what is typed can have any letters, also a "|".)
            let angle = now.crop.as_ref().map_or(rig.text(id::ANGLE).into(), |b| shown(words::degrees(b.angle), 2));
            assert_eq!(values(&rig), of_the_model(&rig.panel.model, &angle));
        }
        // Drawn again where it wanted to be, it looks as if all of it were.
        let v = rig.shown.panel;
        if step % 15 == 0 && v.w > 0 {
            for part in std::mem::take(&mut rig.stale) {
                assert!(part.x >= v.x && part.y >= v.y && part.x + part.w <= v.x + v.w && part.y + part.h <= v.y + v.h, "{part:?} of {v:?}");
                rig.panel.draw(&mut buf, part, &rig.shown);
            }
            if rig.drawn().copy_rect(v) != buf.copy_rect(v) {
                panic!("round {round}, step {step}: a part of {v:?} was not drawn again");
            }
        }
    }
}

/// The window has another size, or is on another screen.
fn place(rig: &mut Rig, buf: &mut BackBuffer, d: &mut Dice, first: bool) {
    let dpi = d.of(&[96, 96, 96, 120, 144, 192, 480]);
    let h = d.of(&[0, 1, 9, 40, 100, 300, 300, 600, 600]);
    let w = if !first && d.one(9) { d.of(&[0, 1, 30, 200]) } else { (357 * dpi / 96) as i32 };
    rig.shown = Shown { dpi, panel: Rect { x: 40, y: 30, w, h: if first { 300 } else { h } }, ..rig.shown };
    rig.does(|p, d| p.news(if d.shown.dpi == 120 { News::Dpi } else { News::Layout }, d));
    rig.stale.clear();
    if w > 0 {
        *buf = rig.drawn();
    }
}

/// In a fresh process: the first opening (with the font: made, laid out, drawn), then
/// what one change takes until what it changed is drawn, and one step of the box
/// that is dragged: `DFV_DPI=192 (the test program) panel::tests::how_long --ignored --nocapture`.
#[test]
#[ignore = "a measurement: bench it in fresh processes"]
fn how_long() {
    let dpi: u32 = std::env::var("DFV_DPI").ok().and_then(|v| v.parse().ok()).unwrap_or(96);
    let ms = |t0: Instant| t0.elapsed().as_secs_f64() * 1e3;
    // (A window of 1920 x 1080 and what stands above and below the panel in it.)
    let r = Rect { x: 0, y: 0, w: (WIDTH * dpi as f64 / 96.0) as i32, h: 1000 * dpi as i32 / 96 };
    let mut buf = BackBuffer::new(r.w, r.h).unwrap();
    let shown = Shown { panel: r, dpi, ..Shown::default() };
    let win = Win::open((1920, 1080), dpi);
    let t0 = Instant::now();
    let mut rig = Rig { panel: Panel::default(), win, shown, in_panel: true, now: t0, stale: Vec::new(), picture: None };
    rig.does(|p, d| p.news(News::Picture, d));
    rig.does(|p, d| p.news(News::Layout, d));
    rig.panel.draw(&mut buf, r, &rig.shown);
    let first = ms(t0);
    rig.open(photo());
    rig.click(id::CROP);
    rig.click(id::PRINT);
    let up = |rig: &Rig, id| {
        let r = rig.node(id).rect;
        (r.x + r.w - 4, r.y + r.h / 4)
    };
    // What is done each time, and before that once.
    type Do = fn(&mut Rig, bool);
    let (angle, quality) = (up(&rig, id::ANGLE), up(&rig, id::QUALITY));
    let press: fn(&mut Rig, (i32, i32)) = |rig, at| _ = (rig.point(Pointer::Press, at), rig.point(Pointer::Release, at));
    let steps: [(&str, Do, Do); 13] = [
        ("drag", |_, _| {}, |rig, odd| {
            let mut b = rig.panel.now.crop.clone().unwrap();
            b.place(3000.0, 2000.0, if odd { 5100.0 } else { 700.0 });
            rig.tell(|n| (n.crop, n.held) = (Some(b), true));
        }),
        ("hover", |rig, _| rig.tell(|n| n.held = false), |rig, odd| _ = rig.point(Pointer::Move, rig.at(if odd { id::LARGEST } else { id::CENTRE }))),
        ("tick", |rig, _| rig.click(id::THIRDS), |rig, _| _ = rig.key(Key::Char(' '), NONE)),
        ("mode", |rig, _| rig.click(id::PRINT), |rig, odd| _ = rig.key(if odd { Key::Left } else { Key::Right }, NONE)),
        ("letter", |rig, _| { rig.click(id::PRINT); rig.click(id::WIDTH) }, |rig, odd| _ = rig.key(if odd { Key::Backspace } else { Key::Char('8') }, NONE)),
        ("ppi", |rig, _| rig.click(id::PPI), |rig, odd| _ = rig.key(if odd { Key::Backspace } else { Key::Char('8') }, NONE)),
        ("list", |rig, _| { rig.click(id::SIZE); rig.key(Key::Enter, NONE); }, |rig, odd| _ = rig.key(if odd { Key::Down } else { Key::Up }, NONE)),
        ("format", |rig, _| { rig.click(id::FORMAT); rig.key(Key::Escape, NONE); }, |rig, odd| _ = rig.key(if odd { Key::Up } else { Key::Down }, NONE)),
        ("open_list", |_, _| {}, |rig, odd| _ = rig.key(if odd { Key::Escape } else { Key::Enter }, NONE)),
        ("angle", |_, _| {}, |_, _| {}),
        ("quality", |_, _| {}, |_, _| {}),
        ("progress", |_, _| {}, |rig, odd| rig.tell(|n| n.progress = Progress::Percent(40 + odd as u32))),
        // (Last: it leaves the largest box, and turning that changes its size too.)
        ("crop", |rig, _| rig.click(id::PRINT), |rig, _| rig.click(id::CROP)),
    ];
    print!("PANEL first {first:.3}");
    for (name, before, step) in steps {
        before(&mut rig, false);
        let mut times = Vec::new();
        for k in 0..32 {
            rig.stale.clear();
            let t0 = Instant::now();
            match name {
                "angle" => press(&mut rig, angle),
                "quality" => press(&mut rig, quality),
                _ => step(&mut rig, k % 2 == 1),
            }
            for part in std::mem::take(&mut rig.stale) {
                rig.panel.draw(&mut buf, part, &rig.shown);
            }
            times.push(ms(t0));
        }
        times.sort_by(f64::total_cmp);
        print!(" {name} {:.3}", times[times.len() / 2]);
    }
    println!();
}
