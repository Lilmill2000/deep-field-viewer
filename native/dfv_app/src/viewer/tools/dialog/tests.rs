//! The boxes as people see and work them: the options of "Save as" and the
//! question at the window's close, on the null window.
//!
//! The pictures beside this file are drawn with the kit's box letters, the same
//! on every system. After a change that is meant to be seen, `DFV_KEEP_SHOTS=1
//! cargo test tools::dialog` writes them anew; look at them before they are
//! committed. (`DFV_SHOTS` names a folder that gets them with the system's font.)

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use dfv_engine::export::formats::{save, SaveFormat, SAVE};
use dfv_engine::export::Lost;

use super::super::close::{self, choice, Choice};
use super::super::options::{self, chosen, id};
use super::super::settings;
use super::super::slot::Told;
use super::super::words;
use super::Dialog;
use crate::cmd_thumbnails::No;
use crate::viewer::os::{Cursor, Event, Key, Mods, Pointer, Win};
use crate::viewer::render::{BackBuffer, Rect};
use crate::viewer::ui::boxfont::BoxFont;
use crate::viewer::ui::host::Host;
use crate::viewer::ui::access::tests::{check, covers, lines};
use crate::viewer::ui::access::{Asked, Typed};
use crate::viewer::ui::style::{self, themes, unreadable, Style, Wants};
use crate::viewer::ui::tests::{check_places, compare_in, write_png};
use crate::viewer::ui::{Control, Id, Tree};

const NONE: Mods = Mods { shift: false, ctrl: false };
const SHIFT: Mods = Mods { shift: true, ctrl: false };

fn boxes(tree: Tree) -> Host {
    Host::with(tree, Style::dark(96), |s| Box::new(BoxFont::new(s)))
}

fn large(tree: Tree) -> Host {
    Host::with(tree, Style { text: 1.5, ..Style::dark(96) }, |s| Box::new(BoxFont::new(s)))
}

fn format(key: &str) -> &'static SaveFormat {
    save(key).unwrap()
}

/// A box that is open over a window, and a hand on both.
struct Open {
    dialog: Rc<RefCell<Dialog>>,
    over: Win,
    win: Win,
}

fn open(dialog: Dialog, dpi: u32) -> Open {
    let dialog = Rc::new(RefCell::new(dialog));
    let over = Win::open((900, 640), dpi);
    let Told::Window(win) = Dialog::open(&dialog)(over) else { panic!() };
    dialog.borrow_mut().shown(win);
    let o = Open { dialog, over, win: win.unwrap() };
    o.quiet();
    o
}

fn options_of(key: &str, offered: (u8, bool)) -> Open {
    let f = format(key);
    open(options::dialog(f, &words::options("M31.x", (12_345, 678), &[]), offered, boxes), 96)
}

impl Open {
    /// Until nothing waits: what is painted and posted is done.
    fn quiet(&self) {
        let still = |w: Win| w.seen(|s| s.closed || s.posted.is_empty() && s.invalid.is_empty());
        assert!(self.over.run(Duration::from_secs(5), || still(self.over) && still(self.win)));
    }

    fn rect(&self, id: Id) -> Rect {
        self.dialog.borrow().tree().node(id).unwrap().rect
    }

    fn point(&self, what: Pointer, x: i32, y: i32) {
        self.win.hear(Event::Pointer { what, x, y, mods: NONE });
    }

    fn click(&self, id: Id) {
        let r = self.rect(id);
        let (x, y) = (r.x + r.w.min(20) / 2, r.y + r.h / 2);
        self.point(Pointer::Move, x, y);
        self.point(Pointer::Press, x, y);
        self.point(Pointer::Release, x, y);
        self.quiet();
    }

    fn key(&self, key: Key, mods: Mods) {
        self.win.hear(Event::Key { key, mods, repeat: false });
        self.quiet();
    }

    fn typed(&self, text: &str) {
        text.chars().for_each(|c| self.key(Key::Char(c), NONE));
    }

    fn focus(&self) -> Option<Id> {
        self.dialog.borrow().tree().focus
    }

    fn chosen(&self) -> (u8, bool) {
        chosen(self.dialog.borrow().tree())
    }

    fn ended(&self) -> Option<Option<Id>> {
        self.dialog.borrow().ended()
    }

    /// Its slider and its number say `quality`.
    fn says(&self, quality: u8, lossless: bool) {
        assert_eq!(self.chosen(), (quality, lossless));
        let d = self.dialog.borrow();
        let is = |id: Id, what: &str| {
            let n = d.tree().node(id).unwrap();
            let said = format!("{:?}", n.control);
            assert!(said.contains(what), "{said}: {what}");
            assert_eq!(n.enabled, !lossless);
        };
        is(id::SLIDER, &format!("value: {quality},"));
        is(id::NUMBER, &format!("text: \"{quality}\""));
    }
}

/// All that is in the picture of a box: its window's pixels.
fn shot(o: &Open) -> (BackBuffer, Rect) {
    let (w, h) = o.win.client();
    let mut buf = BackBuffer::new(w, h).unwrap();
    let area = Rect { x: 0, y: 0, w, h };
    super::Second::draw(&mut *o.dialog.borrow_mut(), &mut buf, area);
    (buf, area)
}

const LONG: &str = "The Carina Nebula Complex, mosaic of 48 panels in the light of hydrogen, sulphur and oxygen, 2026 final version.jpg";

type Made = fn(fn(Tree) -> Host) -> Dialog;

/// The boxes there are, by name.
const BOXES: [(&str, Made); 9] = [
    ("jxl", |h| options::dialog(format("jxl"), &words::options("carina.jxl", (45_680, 28_406), &[Lost::Bits(16)]), (90, false), h)),
    ("jxl_lossless", |h| options::dialog(format("jxl"), &words::options("carina.jxl", (6000, 4000), &[]), (90, true), h)),
    ("jpeg", |h| options::dialog(format("jpeg"), &words::options("carina.jpg", (6000, 4000), &[]), (95, false), h)),
    ("long", |h| options::dialog(format("jpeg"), &words::options(LONG, (6000, 4000), &[]), (95, false), h)),
    ("close", |h| close::dialog("carina.jxl", &SaveFormat { can_cancel: true, ..*format("jxl") }, h)),
    ("settings", |h| settings::dialog(true, Some(&Ok("all")), h)),
    ("settings_none", |h| settings::dialog(true, Some(&Err(No::Dll)), h)),
    ("settings_gone", |h| settings::dialog(true, Some(&Err(No::Gone("all"))), h)),
    ("settings_elsewhere", |h| settings::dialog(false, None, h)),
];

#[test]
fn they_look_as_they_did() {
    for (name, make) in BOXES {
        for (dpi, text, host) in [(96, "", boxes as fn(Tree) -> Host), (192, "", boxes), (96, "_large", large)] {
            let o = open(make(host), dpi);
            let (buf, area) = shot(&o);
            // Nothing is cut off, and no bar was needed.
            let d = o.dialog.borrow();
            assert!(d.tree().height <= area.h, "{name} {dpi}");
            for n in d.tree().nodes.iter().filter(|n| n.rect.w > 0) {
                assert!(n.rect.x > 0 && n.rect.x + n.rect.w < area.w && n.rect.y + n.rect.h < area.h, "{name} {dpi}: {n:?} in {area:?}");
            }
            compare_in("tools/dialog", &buf, area, &format!("{name}_{dpi}{text}"));
        }
    }
}

/// Whatever there is to say of the thumbnails, the smoothing is asked about above it, and
/// all of it has its room.
#[test]
fn every_state_of_the_settings_has_the_smoothing() {
    let mut states = vec![None, Some(Ok("off")), Some(Ok("missing")), Some(Ok("all"))];
    states.extend([No::Dll, No::Gone("missing"), No::Gone("all"), No::Everybody, No::Busy].map(|no| Some(Err(no))));
    #[cfg(windows)]
    states.extend([5, 1_234_567].map(|error| Some(Err(No::Registry(error)))));
    for (now, smooth) in states.iter().flat_map(|now| [(now, true), (now, false)]) {
        for (dpi, host) in [(96, boxes as fn(Tree) -> Host), (192, boxes), (96, large), (192, large)] {
            let o = open(settings::dialog(smooth, now.as_ref(), host), dpi);
            let (_, area) = shot(&o);
            let d = o.dialog.borrow();
            let what = format!("{now:?} {smooth} {dpi}");
            assert!(d.tree().height <= area.h, "{what}");
            check_places(d.tree(), area, d.host.style(), d.host.letters().unwrap(), &what);
            let tick = d.tree().node(settings::SMOOTH).unwrap();
            assert!(tick.enabled && tick.control == Control::Tick { on: smooth } && o.focus() == Some(settings::SMOOTH), "{what}");
            let below = [settings::MISSING, settings::ALL, settings::NOTE].map(|id| d.tree().node(id));
            assert!(below.iter().all(|n| n.is_some() == now.is_some() && n.is_none_or(|n| n.rect.y >= tick.rect.y + tick.rect.h)), "{what}");
        }
    }
}

/// What a screen reader finds in each, and does.
#[test]
fn a_reader_reads_them() {
    for (name, make) in BOXES {
        let o = open(make(boxes), 96);
        let p = o.win.parts().expect("not busy");
        check(&p, name);
        covers(&p, 1, o.dialog.borrow().tree(), name);
        println!("{name}\n{}\n", lines(&p).join("\n"));
        assert!(p.asks && p.focus.is_some_and(|k| Some(k.id) == o.focus()), "{name}");
    }
    let o = options_of("jxl", (90, false));
    o.win.hear(Event::Asked { id: id::SLIDER, what: Asked::Number(35.0) });
    o.quiet();
    o.says(35, false);
    o.win.hear(Event::Asked { id: id::NUMBER, what: Asked::Text(Typed::new("72")) });
    o.quiet();
    o.says(72, false);
    o.win.hear(Event::Asked { id: id::LOSSLESS, what: Asked::Press });
    o.quiet();
    assert_eq!(o.chosen(), (72, true));
    // (Off now.)
    o.win.hear(Event::Asked { id: id::SLIDER, what: Asked::Number(5.0) });
    assert_eq!(o.chosen(), (72, true));
    o.win.hear(Event::Asked { id: id::SAVE, what: Asked::Press });
    o.quiet();
    assert_eq!(o.ended(), Some(Some(id::SAVE)));
}

/// Changed while a box is up: it is drawn as the user has it now, and still has room.
#[test]
fn the_user_sets_something_else() {
    for (name, make) in BOXES {
        for (contrast, text) in [(Some(themes::DESERT), 1.0), (Some(themes::NIGHT), 1.5), (None, 2.25)] {
            style::want(Wants { contrast, text });
            let o = open(make(|tree| Host::new_with(tree, |s| Box::new(BoxFont::new(s)))), 96);
            let (_, area) = shot(&o);
            let d = o.dialog.borrow();
            assert!(d.tree().height <= area.h, "{name} {text}");
            let host = &d.host;
            assert_eq!((host.style().text, unreadable(host.style())), (text, vec![]));
            check_places(d.tree(), area, host.style(), host.letters().unwrap(), name);
            drop(d);
            style::want(Wants::NOTHING);
            shot(&o);
            assert_eq!(o.dialog.borrow().host.style().colours, Style::dark(96).colours);
        }
        // Larger while it is up: the window stays as it is, and its button is there by
        // scrolling.
        let o = open(make(|tree| Host::new_with(tree, |s| Box::new(BoxFont::new(s)))), 96);
        style::want(Wants { contrast: None, text: 2.25 });
        let (_, area) = shot(&o);
        let usual = o.dialog.borrow().usual;
        o.win.hear(Event::Asked { id: usual, what: Asked::Show });
        let d = o.dialog.borrow();
        let r = d.tree().scrolled(o.rect(usual));
        assert!(r.y >= 0 && r.y + r.h <= area.h, "{name}: {r:?} in {area:?}");
        drop(d);
        style::want(Wants::NOTHING);
    }
}

/// The same with the system's letters, to look at; nothing is compared.
#[test]
fn shots_to_look_at() {
    let Some(dir) = std::env::var_os("DFV_SHOTS") else { return };
    for (name, make) in BOXES {
        for dpi in [96, 144, 192] {
            let (buf, area) = shot(&open(make(Host::new), dpi));
            let rgb: Vec<u8> = buf.copy_rect(area).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            write_png(&Path::new(&dir).join(format!("{name}_{dpi}.png")), (area.w as usize, area.h as usize), &rgb);
        }
    }
}

/// What each paint draws again is all that has changed: after many events the
/// window shows what it would if it were drawn anew.
#[test]
fn the_window_shows_what_there_is() {
    let o = options_of("jxl", (90, false));
    let same = |o: &Open, what: &str| {
        let (buf, area) = shot(o);
        let (now, whole) = (o.win.seen(|s| s.shown.clone().unwrap()), buf.copy_rect(area));
        let other = now.chunks(4).zip(whole.chunks(4)).enumerate().filter(|(_, (a, b))| a != b);
        let at = other.map(|(i, _)| (i as i32 % area.w, i as i32 / area.w)).collect::<Vec<_>>();
        assert!(now.len() == whole.len() && at.is_empty(), "{what}: {} px of {area:?}, the first {:?}", at.len(), at.first());
    };
    same(&o, "at first");
    for id in [id::LOSSLESS, id::LOSSLESS, id::NUMBER, id::SLIDER] {
        o.click(id);
        same(&o, &format!("control {id}"));
    }
    for key in [Key::Tab, Key::Up, Key::Char('7'), Key::Tab, Key::Char(' '), Key::Tab, Key::Tab] {
        o.key(key, NONE);
        same(&o, &format!("{key:?}"));
    }
    o.win.hear(Event::Left);
    o.quiet();
    same(&o, "the pointer gone");
    // Another scale, with the size the system makes of it: a little too low.
    let (w, h) = o.win.client();
    o.win.say_dpi(144, Some([0, 0, w * 3 / 2, h * 3 / 2 - 2]));
    o.quiet();
    assert_eq!(o.win.dpi(), 144);
    same(&o, "at 144 dpi");
}

/// As 1.1.0's: which controls there are, what they offer, and what has the
/// keyboard first.
#[test]
fn it_has_what_the_format_has() {
    for f in SAVE.iter().filter(|f| f.quality != 0) {
        let o = open(options::dialog(f, "x", (f.quality, false), boxes), 96);
        assert_eq!(o.win.title_now(), format!("Save as {}", f.name()));
        o.says(f.quality, false);
        let shown = |id: Id| o.rect(id).w > 0;
        assert_eq!((shown(id::LOSSLESS), shown(id::NOTE)), (f.lossless, !f.note.is_empty()), "{}", f.key);
        assert!(o.dialog.borrow().tree().nodes.iter().any(|n| n.words == f.note));
        assert_eq!(o.focus(), Some(id::SLIDER));
        // Tab goes through all that is there and round again; Shift+Tab back.
        let mut way = vec![id::SLIDER, id::NUMBER];
        way.extend(f.lossless.then_some(id::LOSSLESS));
        way.extend([id::SAVE, id::CANCEL]);
        for &id in way[1..].iter().chain([&way[0]]) {
            o.key(Key::Tab, NONE);
            assert_eq!(o.focus(), Some(id));
        }
        for &id in way.iter().rev() {
            o.key(Key::Tab, SHIFT);
            assert_eq!(o.focus(), Some(id));
        }
    }
    // Lossless from the last time: the quality is off, and kept.
    let o = options_of("webp", (63, true));
    o.says(63, true);
    assert_eq!(o.focus(), Some(id::LOSSLESS));
    o.key(Key::Char(' '), NONE);
    o.says(63, false);
    // One that has none of it is not offered it, whatever was kept.
    options_of("jpeg", (63, true)).says(63, false);
}

#[test]
fn the_slider_and_the_number_go_together() {
    let o = options_of("jxl", (90, false));
    // With the pointer: ten towards where it was clicked, and with the handle.
    let r = o.rect(id::SLIDER);
    let y = r.y + r.h / 2;
    o.point(Pointer::Press, r.x + r.w / 2, y);
    o.point(Pointer::Release, r.x + r.w / 2, y);
    o.says(80, false);
    o.point(Pointer::Press, r.x + 8 + (r.w - 16) * 79 / 99, y);
    o.point(Pointer::Move, r.x + r.w / 2, y);
    let (half, _) = o.chosen();
    assert!((48..=53).contains(&half), "{half}");
    o.says(half, false);
    o.point(Pointer::Move, r.x + r.w + 300, y + 200);
    o.says(100, false);
    o.point(Pointer::Move, -50, y);
    o.says(1, false);
    o.point(Pointer::Release, -50, y);
    o.point(Pointer::Move, r.x + r.w / 2, y);
    o.says(1, false);
    // Keys on the slider.
    for (key, want) in [(Key::Right, 2), (Key::PageUp, 12), (Key::End, 100), (Key::Left, 99), (Key::PageDown, 89), (Key::Home, 1)] {
        o.key(key, NONE);
        o.says(want, false);
    }
    // The number: typed (each digit counts at once), its arrows, its keys.
    o.key(Key::Tab, NONE);
    o.typed("7");
    o.says(7, false);
    o.typed("5");
    o.says(75, false);
    o.key(Key::Up, NONE);
    o.says(76, false);
    let n = o.rect(id::NUMBER);
    let (x, up, down) = (n.x + n.w - 5, n.y + n.h / 4, n.y + n.h * 3 / 4);
    for (y, want) in [(up, 77), (down, 76)] {
        o.point(Pointer::Press, x, y);
        o.point(Pointer::Release, x, y);
        o.says(want, false);
    }
    // An arrow that is held goes on by itself, by the window's timer.
    o.point(Pointer::Press, x, down);
    assert!(o.over.run(Duration::from_secs(5), || o.chosen().0 <= 72));
    o.point(Pointer::Release, x, down);
    let (now, _) = o.chosen();
    assert!(!o.over.run(Duration::from_millis(400), || o.chosen().0 != now));
    assert!(o.win.seen(|s| s.timers.is_empty()));
    // The wheel over the slider.
    o.win.hear(Event::Wheel { x: r.x + 9, y, delta: 120, mods: NONE });
    let (more, _) = o.chosen();
    assert!(more > now);
    o.says(more, false);
    // Too much and nothing at all.
    for (text, want) in [("400", 40), ("100", 100), ("0", more), ("", more)] {
        let o = options_of("jxl", (more, false));
        o.key(Key::Tab, NONE);
        o.key(Key::Backspace, NONE);
        o.typed(text);
        o.key(Key::Enter, NONE);
        assert_eq!((o.ended(), o.chosen().0), (Some(Some(id::SAVE)), want), "{text}");
    }
    // Text can be marked there.
    o.point(Pointer::Move, n.x + 8, n.y + n.h / 2);
    assert_eq!(super::Second::cursor(&*o.dialog.borrow()), Cursor::Text);
    o.point(Pointer::Move, 2, 2);
    assert_eq!(super::Second::cursor(&*o.dialog.borrow()), Cursor::Arrow);
}

/// Every way out of it, by its button; the window under it hears nothing until
/// then, and is in front after.
#[test]
fn every_way_out() {
    type Way = fn(&Open);
    let ways: [(&str, Way, Id); 11] = [
        ("Save clicked", |o| o.click(id::SAVE), id::SAVE),
        ("Cancel clicked", |o| o.click(id::CANCEL), id::CANCEL),
        ("Enter on the slider", |o| o.key(Key::Enter, NONE), id::SAVE),
        ("Esc", |o| o.key(Key::Escape, NONE), id::CANCEL),
        ("its close button", |o| { o.win.close(); o.quiet() }, id::CANCEL),
        ("Enter on the tick", |o| { o.click(id::LOSSLESS); o.key(Key::Enter, NONE) }, id::SAVE),
        ("Enter on Cancel", |o| { o.key(Key::Tab, SHIFT); o.key(Key::Enter, NONE) }, id::CANCEL),
        ("Space on Cancel", |o| { o.key(Key::Tab, SHIFT); o.key(Key::Char(' '), NONE) }, id::CANCEL),
        ("Enter after typing", |o| { o.key(Key::Tab, NONE); o.typed("42"); o.key(Key::Enter, NONE) }, id::SAVE),
        ("Esc after typing", |o| { o.key(Key::Tab, NONE); o.typed("42"); o.key(Key::Escape, NONE) }, id::CANCEL),
        ("Save clicked twice", |o| {
            let r = o.rect(id::SAVE);
            for what in [Pointer::Press, Pointer::Release, Pointer::DoubleClick, Pointer::Release] {
                o.point(what, r.x + 5, r.y + 5);
            }
            o.quiet();
        }, id::SAVE),
    ];
    for (what, way, want) in ways {
        let o = options_of("jxl", (90, false));
        assert!(o.over.seen(|s| s.disabled && !s.in_front) && o.win.seen(|s| s.in_front));
        assert_eq!(o.ended(), None);
        way(&o);
        assert_eq!(o.ended(), Some(Some(want)), "{what}");
        assert!(o.win.seen(|s| s.closed) && o.over.seen(|s| !s.disabled && s.in_front), "{what}");
        if what.contains("typing") {
            assert_eq!(o.chosen().0, 42);
        }
    }
    // A press that is let go elsewhere is none; keys still held from before count
    // for nothing.
    let o = options_of("jxl", (90, false));
    let r = o.rect(id::SAVE);
    o.point(Pointer::Press, r.x + 5, r.y + 5);
    o.point(Pointer::Release, 1, 1);
    for key in [Key::Enter, Key::Escape] {
        o.win.hear(Event::Key { key, mods: NONE, repeat: true });
    }
    o.quiet();
    assert_eq!(o.ended(), None);
}

/// Without a window for it nothing is kept waiting.
#[test]
fn no_window_for_it() {
    let mut d = options::dialog(format("jpeg"), "x", (95, false), boxes);
    d.shown(None);
    assert_eq!(d.ended(), Some(None));
    assert_eq!(choice(None), Choice::KeepOpen);
}

#[test]
fn the_question_at_the_close() {
    let ask = || open(close::dialog("a.png", format("png"), boxes), 96);
    let answer = |o: &Open| choice(o.ended().unwrap());
    let o = ask();
    assert_eq!((o.win.title_now().as_str(), o.focus()), ("Deep Field Viewer", Some(close::KEEP)));
    for (id, want) in [(close::FINISH, Choice::Finish), (close::STOP, Choice::Stop), (close::KEEP, Choice::KeepOpen)] {
        let o = ask();
        o.click(id);
        assert_eq!(answer(&o), want);
    }
    for (keys, want) in [
        (&[Key::Enter][..], Choice::KeepOpen),
        (&[Key::Escape], Choice::KeepOpen),
        (&[Key::Tab, Key::Escape], Choice::KeepOpen),
        (&[Key::Tab, Key::Enter], Choice::Finish),
        (&[Key::Tab, Key::Tab, Key::Char(' ')], Choice::Stop),
    ] {
        let o = ask();
        keys.iter().for_each(|k| o.key(*k, NONE));
        assert_eq!(answer(&o), want, "{keys:?}");
    }
}
