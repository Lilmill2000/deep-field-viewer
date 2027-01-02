//! What a screen reader finds in the viewer's window and does with it, and the strips
//! as the user has set the colours and the size of the text: on the null window. (The
//! tools' own parts: `tools::crop::reads`, `tools::dialog`, `tools::player`; the way
//! through Windows: `os::access_win`.)

use super::super::app_events::{asked, key, parts, wants};
use super::super::app_start::{pictures, Viewer};
use super::super::os::{self, Key as Press, Mods};
use super::super::render::{CANVAS, WINDOW};
use super::super::ui::access::tests::{check, lines};
use super::super::ui::style::themes::{ALL, AQUATIC, DESERT, DUSK, NIGHT};
use super::super::ui::style::{self, contrast, unreadable, Style, Table, Wants};
use super::*;

const RED: [u8; 3] = [200, 30, 40];

fn now(v: &Viewer) -> Parts {
    let _ = v;
    let p = parts().expect("no handler runs");
    check(&p, "the window");
    p
}

/// The part that is called so. (The panel has the name of its button.)
fn part(p: &Parts, name: &str) -> access::Part {
    p.list.iter().find(|x| x.name == name && x.kind != Kind::Panel).unwrap_or_else(|| panic!("no {name:?} in\n{}", lines(p).join("\n"))).clone()
}

fn press(v: &Viewer, name: &str) {
    let k = part(&now(v), name).key;
    asked(v.win, k, Asked::Press);
    quiet(v);
}

fn quiet(v: &Viewer) {
    let win = v.win;
    assert!(win.run(std::time::Duration::from_secs(20), || win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())));
}

#[test]
fn the_window_and_its_buttons() {
    let v = Viewer::open(None, (1000, 700));
    quiet(&v);
    let expected = [
        "Bar \"Toolbar\"",
        "Status \"Status\"",
    ];
    let empty = lines(&now(&v));
    assert_eq!((&empty[1][..], &empty[2][..]), (expected[0], expected[1]));
    assert_eq!(empty[0], format!("Picture {:?} <-", words::EMPTY_CANVAS));
    drop(v);

    let dir = pictures("access", &[("1.tif", 2000, 1000, RED), ("2.tif", 300, 200, RED), ("3.tif", 300, 200, RED)]);
    let v = Viewer::open(Some(dir.join("2.tif")), (1000, 700));
    v.until_shown("2.tif");
    let p = now(&v);
    println!("{}", lines(&p).join("\n"));
    let buttons: Vec<_> = p.list.iter().filter(|p| p.inside == Some(TOOLBAR)).map(|p| (&p.name[..], &p.keys[..])).collect();
    // (The key a Mac has for it, by which its screen reader names it.)
    let [open, save] = if cfg!(target_os = "macos") { ["Command+O", "Command+S"] } else { ["Ctrl+O", "Ctrl+S"] };
    let all = [
        ("Open", open),
        ("Save as", save),
        ("Previous image in the folder", "PgUp"),
        ("Next image in the folder", "PgDown"),
        ("Fit", "F, 0"),
        ("100%", "1"),
        ("Zoom out", "-"),
        ("Zoom in", "+, ="),
        ("Crop / export", "C"),
        ("Full screen", "F11"),
    ];
    assert_eq!(buttons, all);
    assert_eq!(buttons.len(), words::TOOLBAR.iter().filter(|t| t.act.is_some()).count());
    assert_eq!(part(&p, "Crop / export").on, Some(false));
    let picture = p.list.iter().find(|p| p.kind == Kind::Picture).unwrap();
    assert_eq!(picture.name, "2.tif, 300 \u{d7} 200 pixels, shown at 100%");
    assert!(picture.keyboard && p.focus == Some(PICTURE));
    assert_eq!(picture.place, v.app(|a| a.layout.canvas));

    // Pressed as the mouse does.
    press(&v, "Zoom in");
    let zoom = v.app(|a| a.view.zoom);
    assert!(zoom > 1.0 && now(&v).list.iter().any(|p| p.name.starts_with("2.tif") && !p.name.ends_with("100%")), "{zoom}");
    press(&v, "100%");
    assert_eq!(v.app(|a| a.view.zoom), 1.0);
    press(&v, "Next image in the folder");
    v.until_shown("3.tif");
    assert!(now(&v).list.iter().any(|p| p.name.starts_with("3.tif, ")));
    press(&v, "Crop / export");
    let p = now(&v);
    assert_eq!(part(&p, "Crop / export").on, Some(true));
    let panel = p.list.iter().find(|p| p.kind == Kind::Panel).unwrap();
    assert_eq!((&panel.name[..], panel.key), ("Crop / export", PANEL));

    // The bar of full screen, which has its buttons only while it is down.
    press(&v, "Full screen");
    assert!(v.app(|a| a.full));
    let p = now(&v);
    assert!(p.list.iter().all(|p| p.kind != Kind::Bar && p.kind != Kind::Status && p.name != "Open"), "{:#?}", lines(&p));
    v.app(|a| a.slide_bar(true));
    v.until("the bar", |a| a.bar.down() && !a.bar.sliding());
    quiet(&v);
    let p = now(&v);
    println!("{}", lines(&p).join("\n"));
    let bar: Vec<_> = p.list.iter().filter(|p| p.inside == Some(FULL_BAR)).map(|p| &p.name[..]).collect();
    assert!(bar.len() >= 10 && bar.contains(&"Exit full screen") && bar.contains(&"Zoom in"), "{bar:?}");
    press(&v, "Exit full screen");
    assert!(!v.app(|a| a.full));
    v.end(dir);
}

/// The keyboard is told where it is, and goes where it is wanted.
#[test]
fn who_has_the_keyboard() {
    let dir = pictures("access-focus", &[("1.tif", 400, 300, RED)]);
    let v = Viewer::open(Some(dir.join("1.tif")), (1200, 900));
    v.until_shown("1.tif");
    key(v.win, Press::Char('c'), Mods::default(), false);
    quiet(&v);
    let first = now(&v);
    assert_eq!(first.focus, Some(PICTURE));
    let field = first.list.iter().find(|p| p.key.of != 0 && p.keyboard).unwrap().key;
    asked(v.win, field, Asked::Focus);
    quiet(&v);
    assert_eq!(now(&v).focus, Some(field));
    assert!(v.app(|a| a.tools.keys.is_some()));
    key(v.win, Press::Tab, Mods::default(), false);
    quiet(&v);
    let next = now(&v).focus;
    assert!(next != Some(field) && next != Some(PICTURE), "{next:?}");
    asked(v.win, PICTURE, Asked::Focus);
    quiet(&v);
    assert_eq!(now(&v).focus, Some(PICTURE));
    assert!(v.app(|a| a.tools.keys.is_none()));
    // Nothing of these is there.
    for key in [Key::default(), Key { of: 99, id: 1, item: 0 }, Key { of: field.of, id: 999, item: 3 }, TOOLBAR, STATUS] {
        for what in [Asked::Press, Asked::Focus, Asked::Number(1.0), Asked::Show] {
            asked(v.win, key, what);
        }
    }
    quiet(&v);
    assert_eq!(now(&v).focus, Some(PICTURE));
    v.end(dir);
}

// ------------------------------------------------- the colours and the size of the text

/// What the user has set, for as long as this lives.
struct Set;

impl Set {
    fn to(v: &Viewer, contrast: Option<Table>, text: f64) -> Set {
        os::null::WANTS.set(Wants { contrast, text });
        wants(v.win);
        quiet(v);
        Set
    }
}

impl Drop for Set {
    fn drop(&mut self) {
        os::null::WANTS.set(Wants::NOTHING);
        style::want(Wants::NOTHING);
    }
}

fn pixels(v: &Viewer) -> Vec<u8> {
    v.win.seen(|s| s.shown.clone().expect("a frame"))
}

/// Changed while the viewer runs, and back: it is as it was.
#[test]
fn the_user_sets_something_else() {
    let dir = pictures("access-wants", &[("1.tif", 400, 300, RED)]);
    let v = Viewer::open(Some(dir.join("1.tif")), (1200, 900));
    v.until_shown("1.tif");
    key(v.win, Press::Char('c'), Mods::default(), false);
    quiet(&v);
    let before = (pixels(&v), v.app(|a| a.layout));
    assert_eq!(v.colour_at(3, 3), WINDOW);
    assert!(!wants(v.win), "nothing new");
    for (table, text) in [(Some(DESERT), 1.0), (Some(NIGHT), 1.5), (None, 1.5), (Some(AQUATIC), 2.25), (Some(DUSK), 1.0)] {
        let set = Set::to(&v, table, text);
        let window = table.map_or(WINDOW, |t| t.window);
        let l = v.app(|a| a.layout);
        assert_eq!(l.toolbar.h, scaled_by(31, text), "{text}");
        let middle = (l.canvas.x + l.canvas.w / 2, l.canvas.y + l.canvas.h / 2);
        for (x, y, c) in [(1, 1, window), (l.panel.x + 3, l.panel.y + 3, window), (1, 898, window), (l.canvas.x + 1, l.canvas.y + 1, CANVAS), (middle.0, middle.1, RED)] {
            assert_eq!(v.colour_at(x, y), c, "({x}, {y}), {table:?}, {text}");
        }
        now(&v);
        drop(set);
        // (`Set`'s own end tells nobody.)
        style::want(Wants { contrast: Some(DUSK), text: 1.1 });
        assert!(wants(v.win));
        quiet(&v);
        assert!(pixels(&v) == before.0 && v.app(|a| a.layout) == before.1, "{table:?}, {text}");
    }
    v.end(dir);
}

/// Minimised, a window has no size: what comes then, and what the user sets then, is
/// there when it is back as if it had come before.
#[test]
fn while_it_is_minimised() {
    let dir = pictures("access-minimised", &[("1.tif", 400, 300, RED)]);
    let size = (1200, 900);
    let v = Viewer::open(Some(dir.join("1.tif")), size);
    v.until_shown("1.tif");
    key(v.win, Press::Char('c'), Mods::default(), false);
    quiet(&v);
    let nothing = Wants::NOTHING;
    let large = Wants { contrast: None, text: 1.5 };
    let themed = Wants { contrast: Some(DESERT), text: 1.0 };
    let both = Wants { contrast: Some(NIGHT), text: 2.25 };
    let set = |to: Wants| {
        os::null::WANTS.set(to);
        wants(v.win);
    };
    // What is set before, meanwhile (one after the other), and at last.
    let cases: [(Wants, &[Wants]); 7] = [
        (nothing, &[]),
        (large, &[]),
        (nothing, &[large]),
        (nothing, &[themed]),
        (large, &[both]),
        (nothing, &[both, nothing]),
        (themed, &[large, themed]),
    ];
    for (before, meanwhile) in cases {
        set(before);
        key(v.win, Press::Char('1'), Mods::default(), false);
        quiet(&v);
        v.win.seen(|s| s.client = (0, 0));
        meanwhile.iter().for_each(|w| {
            set(*w);
            key(v.win, Press::Char('+'), Mods::default(), false);
            key(v.win, Press::Char('1'), Mods::default(), false);
        });
        key(v.win, Press::Char('+'), Mods::default(), false);
        quiet(&v);
        v.win.seen(|s| s.client = size);
        super::super::app_events::sized(v.win);
        v.win.invalidate(None);
        quiet(&v);
        let back = (pixels(&v), v.app(|a| a.layout));
        // The same window with all of it drawn anew.
        let last = *meanwhile.last().unwrap_or(&before);
        for other in [Wants { contrast: Some(AQUATIC), text: 1.25 }, last] {
            set(other);
            quiet(&v);
        }
        assert_eq!(back.1, v.app(|a| a.layout), "{before:?}, {meanwhile:?}");
        let anew = pixels(&v);
        let other = back.0.chunks_exact(4).zip(anew.chunks_exact(4)).filter(|(a, b)| a != b).count();
        assert_eq!(other, 0, "{before:?}, {meanwhile:?}");
    }
    set(nothing);
    v.end(dir);
}

/// Told while a handler has the viewer: it is as the user wants it with the next paint.
#[test]
fn while_the_viewer_is_busy() {
    let dir = pictures("access-busy", &[("1.tif", 400, 300, RED)]);
    let v = Viewer::open(Some(dir.join("1.tif")), (1200, 900));
    v.until_shown("1.tif");
    quiet(&v);
    for (contrast, text) in [(Some(DESERT), 1.5), (None, 1.0)] {
        os::null::WANTS.set(Wants { contrast, text });
        assert!(v.app(|_| wants(v.win)), "it is new");
        quiet(&v);
        assert_eq!(v.app(|a| a.layout.toolbar.h), scaled_by(31, text));
        assert_eq!(v.colour_at(1, 1), contrast.map_or(WINDOW, |t| t.window));
        assert!(!wants(v.win));
    }
    v.end(dir);
}

fn scaled_by(h: i32, text: f64) -> i32 {
    (h as f64 * text).round() as i32
}

/// The words of the strips can be read on what is behind them, in every theme.
#[test]
fn the_strips_can_be_read() {
    let v = Viewer::open(None, (1000, 700));
    for table in [None, Some(DESERT), Some(AQUATIC), Some(DUSK), Some(NIGHT)] {
        let _set = Set::to(&v, table, 1.0);
        assert_eq!(unreadable(&Style::of(96, &style::wanted().1)), [""; 0]);
        let c = style::strips;
        let pairs = [(chrome::TEXT, WINDOW), (chrome::TEXT, chrome::BUTTON), (chrome::TEXT, chrome::pressed()), (chrome::AMBER, WINDOW), (chrome::AMBER, chrome::BASE)];
        for (words, behind) in pairs {
            assert!(contrast(c(words), c(behind)) >= 4.5, "{words:?} on {behind:?} with {table:?}: {:.2}", contrast(c(words), c(behind)));
        }
        assert!(table.is_none() || contrast(style::on_canvas(chrome::EMPTY_TEXT), CANVAS) >= 4.5);
    }
}

/// A theme the user made, in which something can't be read: that is put right, and
/// what can be read stays the user's.
#[test]
fn a_theme_nobody_can_read() {
    let of = |t: Table| Style::of(96, &Wants { contrast: Some(t), text: 1.0 });
    let odd = [
        Table { dim: [250, 245, 235], ..DESERT },
        Table { button: [70; 3], ..DESERT },
        Table { highlight: DESERT.window, picked: DESERT.window, ..DESERT },
        Table { text: DUSK.window, ..DUSK },
        Table { window: [128; 3], text: [120; 3], button: [130; 3], dim: [125; 3], highlight: [127; 3], picked: [128; 3] },
    ];
    for t in odd {
        assert_eq!(unreadable(&of(t)), [""; 0], "{t:?}");
    }
    assert_eq!(of(odd[0]).colour(style::Role::Text), DESERT.text);
    assert_eq!(of(odd[2]).colour(style::Role::Window), DESERT.window);
    for t in ALL {
        let s = of(t);
        assert_eq!((s.colour(style::Role::Dim), s.colour(style::Role::Highlight)), (t.dim, t.highlight), "{t:?}");
    }
    let mut d = super::super::ui::tests::Dice(0x5EED_0011);
    for _ in 0..2000 {
        let mut c = || std::array::from_fn(|_| d.below(256) as u8);
        let t = Table { window: c(), text: c(), button: c(), dim: c(), highlight: c(), picked: c() };
        assert_eq!(unreadable(&of(t)), [""; 0], "{t:?}");
    }
}

/// The strips' buttons and words have their places in windows of any width, however
/// large the text is: none over another, none cut off that wasn't.
#[test]
fn the_strips_have_room() {
    let dir = pictures("access-room", &[("1.tif", 400, 300, RED), ("2.tif", 400, 300, RED)]);
    for dpi in [96, 192] {
        let v = Viewer::open_at(Some(dir.join("1.tif")), (1000, 700), dpi);
        v.until_shown("1.tif");
        for w in [450, 520, 640, 800, 1000, 1600].map(|w| w * dpi as i32 / 96) {
            for full in [false, true] {
                v.win.seen(|s| (s.client, s.screen) = ((w, 700), (w, 700)));
                super::super::app_events::sized(v.win);
                quiet(&v);
                let ends = |v: &Viewer| {
                    let p = now(v);
                    let bar = if full { FULL_BAR } else { TOOLBAR };
                    let r: Vec<Rect> = p.list.iter().filter(|p| p.inside == Some(bar)).map(|p| p.place).collect();
                    assert!(r.len() == 10, "{:?}", lines(&p));
                    assert!(r.windows(2).all(|r| r[0].x + r[0].w <= r[1].x), "{r:?}");
                    // (The one that leaves full screen keeps to the other end.)
                    let r = r[r.len() - 1 - full as usize];
                    r.x + r.w
                };
                if full {
                    key(v.win, Press::F11, Mods::default(), false);
                    quiet(&v);
                    v.app(|a| a.slide_bar(true));
                    v.until("the bar", |a| a.bar.down() && !a.bar.sliding());
                }
                let usual = ends(&v);
                for text in [1.5, 2.25] {
                    let _set = Set::to(&v, None, text);
                    let end = ends(&v);
                    assert!(end >= usual && end <= w.max(usual), "{w} px at {dpi} dpi, {text}, full {full}: {usual}, {end}");
                    if w >= 1600 * dpi as i32 / 96 {
                        assert!(end as f64 > usual as f64 * text * 0.9, "{usual}, {end}");
                    }
                }
                wants(v.win);
                if full {
                    key(v.win, Press::F11, Mods::default(), false);
                    quiet(&v);
                }
            }
        }
        drop(v);
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The switch for smoothing: there while the picture is enlarged, in both bars, with its
/// state and key; pressed like the others. Large text leaves every button its place.
#[test]
fn the_switch_for_smoothing() {
    let dir = pictures("access-smooth", &[("1.tif", 400, 300, RED), ("2.tif", 400, 300, RED)]);
    let v = Viewer::open(Some(dir.join("1.tif")), (1600, 700));
    v.until_shown("1.tif");
    let there = |v: &Viewer| now(v).list.iter().filter(|p| p.name == "Smoothing").count();
    assert_eq!(there(&v), 0);
    press(&v, "Zoom in");
    for full in [false, true] {
        if full {
            key(v.win, Press::F11, Mods::default(), false);
            quiet(&v);
            v.app(|a| a.slide_bar(true));
            v.until("the bar", |a| a.bar.down() && !a.bar.sliding());
        }
        let p = now(&v);
        let all: Vec<_> = p.list.iter().filter(|p| p.inside == Some(if full { FULL_BAR } else { TOOLBAR })).collect();
        assert_eq!(all.len(), 11, "{:?}", lines(&p));
        let at = part(&p, "Smoothing");
        assert_eq!((&at.keys[..], at.on, at.kind == part(&p, "Crop / export").kind), ("S", Some(true), true));
        let on = |v: &Viewer| part(&now(v), "Smoothing").on;
        press(&v, "Smoothing");
        assert_eq!((on(&v), v.app(|a| a.smoothing())), (Some(false), false));
        for text in [1.5, 2.25] {
            let _set = Set::to(&v, None, text);
            assert_eq!(now(&v).list.iter().filter(|p| p.inside == at.inside && p.place.w > 0).count(), 11, "{text}, full {full}");
        }
        press(&v, "Smoothing");
        assert_eq!(on(&v), Some(true));
    }
    press(&v, "100%");
    assert_eq!(there(&v), 0);
    v.end(dir);
}

/// The window in a contrast theme with large text, as PNG files to look at:
/// `DFV_LOOK=folder`.
#[test]
#[ignore = "writes pictures"]
fn to_look_at() {
    let Some(to) = std::env::var_os("DFV_LOOK").map(std::path::PathBuf::from) else { return };
    let dir = pictures("access-look", &[("1.tif", 400, 300, RED)]);
    for dpi in [96, 192] {
        let v = Viewer::open_at(Some(dir.join("1.tif")), (1000 * dpi as i32 / 96, 860 * dpi as i32 / 96), dpi);
        v.until_shown("1.tif");
        key(v.win, Press::Char('c'), Mods::default(), false);
        for (name, table, text) in [("dark", None, 1.0), ("desert", Some(DESERT), 1.0), ("night_large", Some(NIGHT), 1.5), ("large", None, 2.25)] {
            let _set = Set::to(&v, table, text);
            let (w, h) = v.win.client();
            let rgb: Vec<u8> = pixels(&v).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
            super::super::ui::tests::write_png(&to.join(format!("window_{name}_{dpi}.png")), (w as usize, h as usize), &rgb);
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}
