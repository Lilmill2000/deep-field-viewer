//! What a reader is told of a tree, and what it can have done. `check` and `covers`
//! are the rules for every window's parts: the tests of the tools use them too.

use std::time::Instant;

use super::*;
use crate::viewer::os::{Event, Mods, Pointer, Win};
use crate::viewer::ui::boxfont::BoxFont;
use crate::viewer::ui::style::Style;
use crate::viewer::ui::tests::{random_text, random_tree, Dice};
use crate::viewer::ui::{Change, Node};

/// Every part has a name, and what its kind needs of a value, a state and a place.
pub fn check(parts: &Parts, what: &str) {
    let mut bad = Vec::new();
    let mut no = |p: &Part, why: &str| bad.push(format!("{why}: {p:?}"));
    for (i, p) in parts.list.iter().enumerate() {
        if p.name.trim().is_empty() || p.name.trim() != p.name || p.name.chars().any(|c| c.is_control() && c != '\n') {
            no(p, "no name");
        }
        if !p.name.chars().any(char::is_alphanumeric) {
            no(p, "a name nobody can say");
        }
        if parts.list[..i].iter().any(|o| o.key == p.key) {
            no(p, "twice");
        }
        if p.inside.is_some_and(|k| !parts.list[..i].iter().any(|o| o.key == k)) {
            no(p, "in nothing");
        }
        if (p.place.w <= 0 || p.place.h <= 0) && p.kind != Kind::Item {
            no(p, "no place");
        }
        let valued = matches!(p.kind, Kind::List | Kind::TypedList | Kind::Field | Kind::Number | Kind::Slider);
        if p.value.is_empty() && matches!(p.kind, Kind::List | Kind::Number | Kind::Slider) || !p.value.is_empty() && !valued && p.kind != Kind::Progress {
            no(p, "its value");
        }
        let counts = matches!(p.kind, Kind::Number | Kind::Slider);
        let right = |[v, least, most, step]: [f64; 4]| (least..=most).contains(&v) && step > 0.0;
        if counts && p.number.is_none() || p.number.is_some_and(|n| !right(n) || !counts && p.kind != Kind::Progress) {
            no(p, "its number");
        }
        let two = matches!(p.kind, Kind::Tick | Kind::Radio | Kind::Item);
        if two && p.on.is_none() || !two && p.on.is_some() && p.kind != Kind::Button {
            no(p, "ticked or not");
        }
        if matches!(p.kind, Kind::List | Kind::TypedList) != p.open.is_some() {
            no(p, "open or not");
        }
        if p.keyboard && !p.enabled {
            no(p, "the keyboard for what is off");
        }
    }
    if let Some(k) = parts.focus {
        match parts.list.iter().find(|p| p.key == k) {
            Some(p) if p.keyboard || p.kind == Kind::Item => {}
            p => bad.push(format!("the keyboard is with {p:?}")),
        }
    }
    assert!(bad.is_empty() && !parts.list.is_empty(), "{what}\n{}", bad.join("\n"));
}

/// Every control of `tree` that is shown is there, as what it is.
pub fn covers(parts: &Parts, of: u32, tree: &Tree, what: &str) {
    for (i, n) in tree.nodes.iter().enumerate() {
        let part = parts.list.iter().find(|p| p.key == Key { of, id: n.id, item: 0 });
        let kind = match n.control {
            _ if !tree.seen(i) => None,
            Control::Group { on: None } => None,
            Control::Label if n.words.trim().is_empty() => None,
            Control::Group { .. } | Control::Tick { .. } => Some(Kind::Tick),
            Control::Label => Some(Kind::Words),
            Control::Button => Some(Kind::Button),
            Control::Radio { .. } => Some(Kind::Radio),
            Control::Combo { typed, .. } => Some(if typed { Kind::TypedList } else { Kind::List }),
            Control::Field { .. } => Some(Kind::Field),
            Control::Number { .. } => Some(Kind::Number),
            Control::Slider { .. } => Some(Kind::Slider),
            Control::Progress { .. } => Some(Kind::Progress),
        };
        assert_eq!(part.map(|p| (p.kind, p.enabled)), kind.map(|k| (k, tree.usable(i))), "{what}: {n:?}");
    }
}

/// The parts as lines, to compare and to look at.
pub fn lines(parts: &Parts) -> Vec<String> {
    let depth = |p: &Part| std::iter::successors(p.inside, |k| parts.list.iter().find(|p| p.key == *k).and_then(|p| p.inside)).count();
    let line = |p: &Part| {
        let mut s = format!("{}{:?} {:?}", "  ".repeat(depth(p)), p.kind, p.name);
        let mut add = |what: &str, is: &dyn std::fmt::Debug| s += &format!(" {what}{is:?}");
        p.keys.chars().next().iter().for_each(|_| add("keys ", &p.keys));
        p.value.chars().next().iter().for_each(|_| add("= ", &p.value));
        p.on.iter().for_each(|on| add("on ", on));
        p.open.iter().for_each(|open| add("open ", open));
        if !p.enabled {
            s += " off";
        }
        if parts.focus == Some(p.key) {
            s += " <-";
        }
        s
    };
    parts.list.iter().map(line).collect()
}

const GROUP: Id = 1;
const PRESS: Id = 2;
const TICK: Id = 3;
const FIELD: Id = 4;
const NUMBER: Id = 5;
const SLIDER: Id = 6;
const LIST: Id = 7;
const TYPED: Id = 8;
const RADIO_A: Id = 9;
const RADIO_B: Id = 10;
const BAR: Id = 11;
const OFF: Id = 12;

fn host() -> Host {
    let list = |chosen, typed, text: &str| Control::Combo { items: ["PNG", "JPEG", "TIFF"].map(String::from).into(), chosen, text: text.into(), typed };
    let in_group = |n: Node| Node { inside: Some(0), ..n };
    let nodes = vec![
        Node::new(GROUP, Control::Group { on: Some(true) }, "Crop"),
        in_group(Node { tip: "It does something".into(), ..Node::new(PRESS, Control::Button, "Export\u{2026}") }),
        in_group(Node::new(TICK, Control::Tick { on: false }, "Lossless")),
        in_group(Node::new(FIELD, Control::Field { text: "3840".into(), digits: 8 }, "Width")),
        in_group(Node::new(NUMBER, Control::Number { value: 5.0, text: "5".into(), min: 0.0, max: 100.0, step: 2.0, decimals: 0, suffix: " %", wraps: false, live: false }, "Quality")),
        in_group(Node::new(SLIDER, Control::Slider { value: 7, min: 1, max: 50 }, "Size")),
        in_group(Node::new(LIST, list(Some(0), false, ""), "Format")),
        in_group(Node::new(TYPED, list(None, true, "XCF"), "Other format")),
        in_group(Node::new(RADIO_A, Control::Radio { on: true }, "Print")),
        in_group(Node::new(RADIO_B, Control::Radio { on: false }, "Freeform")),
        in_group(Node::new(BAR, Control::Progress { percent: Some(40) }, "Progress")),
        in_group(Node { enabled: false, tip: "Not yet".into(), ..Node::new(OFF, Control::Button, "Cancel") }),
    ];
    let mut host = Host::with(Tree { nodes, ..Tree::default() }, Style::dark(96), |s| Box::new(BoxFont::new(s)));
    host.place(Rect { x: 10, y: 20, w: 300, h: 600 }, 96);
    host
}

fn hear(host: &mut Host, event: Event) -> Vec<Change> {
    let win = Win::open((400, 700), 96);
    let mut out = host.hear(event, Instant::now(), win).unwrap_or_default();
    host.settle();
    out.retain(|c| *c != Change::Look);
    out
}

fn asked(host: &mut Host, id: Id, what: Asked) -> Vec<Change> {
    hear(host, Event::Asked { id, what })
}

fn parts(host: &Host) -> Parts {
    let mut parts = Parts { of: 7, ..Parts::default() };
    host.parts(&mut parts);
    parts
}

#[test]
fn a_key_is_a_number_and_back() {
    for key in [PICTURE, PANEL, Key { of: 3, id: 0, item: 0 }, Key { of: 0x7FFF_FFFF, id: u16::MAX, item: FRAME }] {
        assert_eq!(Key::of_number(key.number()), Some(key));
        assert_ne!(key.number(), 0);
    }
    assert_eq!(Key::of_number(0), None);
}

#[test]
fn what_it_is_called() {
    let is = |words, tip| named(words, tip);
    let same = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(is("Fit", "Show all of it"), same("Fit", "Show all of it"));
    // A sign is called by its tip, and one before the words isn't read.
    assert_eq!(is("+", "Zoom in"), same("Zoom in", ""));
    assert_eq!(is("\u{26a0} 14-bit", ""), same("14-bit", ""));
    assert_eq!(is("?", "What it does\nand more"), same("Help: What it does", "and more"));
    assert_eq!(is("\u{2014}", ""), same("\u{2014}", ""));
    assert_eq!(keys_of("Zoom in (+, =)"), ("Zoom in", "+, ="));
    assert_eq!(keys_of("Zoom in"), ("Zoom in", ""));
}

#[test]
fn it_is_told_as_it_is_shown() {
    let mut h = host();
    check(&parts(&h), "the tree");
    covers(&parts(&h), 7, &h.tree, "the tree");
    let expected = [
        "Group \"Crop\"",
        "  Tick \"Crop\" on true",
        "  Button \"Export\"",
        "  Tick \"Lossless\" on false",
        "  Field \"Width\" = \"3840\"",
        "  Number \"Quality\" = \"5 %\"",
        "  Slider \"Size\" = \"7\"",
        "  List \"Format\" = \"PNG\" open false",
        "  TypedList \"Other format\" = \"XCF\" open false",
        "  Radio \"Print\" on true",
        "  Radio \"Freeform\" on false",
        "  Progress \"Progress\" = \"40%\"",
        "  Button \"Cancel\" off",
    ];
    assert_eq!(lines(&parts(&h)), expected);
    let all = parts(&h);
    assert_eq!((&all.list[2].help[..], all.list[5].number), ("It does something", Some([5.0, 0.0, 100.0, 2.0])));

    // An open list, and what is picked in it.
    asked(&mut h, LIST, Asked::Open(true));
    hear(&mut h, Event::Key { key: crate::viewer::os::Key::Down, mods: Mods::default(), repeat: false });
    let now = lines(&parts(&h));
    check(&parts(&h), "the open list");
    assert_eq!(now[7..11], ["  List \"Format\" = \"PNG\" open true", "    Item \"PNG\" on true", "    Item \"JPEG\" on false <-", "    Item \"TIFF\" on false"]);
    assert!(parts(&h).list[8..11].iter().all(|p| p.place.w > 0), "{:?}", parts(&h));

    // Off with the tick, and gone.
    h.close_list();
    asked(&mut h, GROUP, Asked::Press);
    let off = parts(&h);
    covers(&off, 7, &h.tree, "unticked");
    assert!(off.list[2..].iter().all(|p| !p.enabled) && off.list[1].enabled && off.list[1].on == Some(false));
    h.tree.node_mut(PRESS).unwrap().shown = false;
    h.settle();
    covers(&parts(&h), 7, &h.tree, "one is gone");
}

#[test]
fn what_is_asked_is_done() {
    let mut h = host();
    let words = |s: &str| Asked::Text(Typed::new(s));
    assert_eq!(asked(&mut h, PRESS, Asked::Press), [Change::Pressed(PRESS)]);
    assert_eq!(h.tree.focus, Some(PRESS), "as with a click");
    assert_eq!(asked(&mut h, TICK, Asked::Press), [Change::Ticked(TICK, true)]);
    assert_eq!(asked(&mut h, RADIO_B, Asked::Press), [Change::Ticked(RADIO_B, true)]);
    assert_eq!(h.tree.node(RADIO_A).unwrap().control, Control::Radio { on: false });

    assert_eq!(asked(&mut h, FIELD, words("1920")), [Change::Typed(FIELD)]);
    assert_eq!(h.tree.text(FIELD), "1920");
    asked(&mut h, FIELD, words(""));
    assert_eq!(h.tree.text(FIELD), "");

    assert_eq!(asked(&mut h, NUMBER, Asked::Number(42.0)), [Change::Number(NUMBER, 42.0)]);
    assert_eq!(asked(&mut h, NUMBER, words("17")), [Change::Number(NUMBER, 17.0)]);
    assert_eq!(asked(&mut h, NUMBER, Asked::Number(1e9)), [Change::Number(NUMBER, 100.0)], "no more than there is");
    assert_eq!(asked(&mut h, NUMBER, Asked::Number(f64::NAN)), []);
    assert_eq!(h.tree.text(NUMBER), "100");

    assert_eq!(asked(&mut h, SLIDER, Asked::Number(12.4)), [Change::Slid(SLIDER, 12)]);
    for none in [Asked::Number(f64::NAN), words("nan"), words("inf")] {
        assert_eq!(asked(&mut h, SLIDER, none), [], "it stays at 12");
    }
    assert_eq!(asked(&mut h, SLIDER, words("30")), [Change::Slid(SLIDER, 30)]);
    assert_eq!(asked(&mut h, SLIDER, words("x")), []);

    assert_eq!(asked(&mut h, LIST, Asked::Choose(2)), [Change::Chosen(LIST, 2)]);
    assert_eq!(asked(&mut h, LIST, words("jpeg")), [Change::Chosen(LIST, 1)]);
    assert_eq!(asked(&mut h, LIST, words("no such")), []);
    assert_eq!(asked(&mut h, LIST, Asked::Choose(99)), []);
    assert_eq!(asked(&mut h, TYPED, words("webp")), [Change::Typed(TYPED)]);
    assert_eq!(asked(&mut h, TYPED, words("PNG")).last(), Some(&Change::Chosen(TYPED, 0)));

    asked(&mut h, LIST, Asked::Press);
    assert_eq!(h.tree.open(), h.tree.index(LIST));
    asked(&mut h, LIST, Asked::Open(false));
    assert_eq!(h.tree.open(), None);

    // What is off, or not there, does nothing and gets no keyboard.
    let before = h.tree.focus;
    for id in [OFF, 99] {
        for what in [Asked::Press, Asked::Focus, Asked::Show, Asked::Number(1.0), words("1")] {
            assert_eq!(asked(&mut h, id, what), []);
        }
    }
    assert_eq!(h.tree.focus, before);
    asked(&mut h, SLIDER, Asked::Focus);
    assert_eq!(parts(&h).focus, Some(Key { of: 7, id: SLIDER, item: 0 }));

    // Typed and not taken yet: it counts first.
    asked(&mut h, FIELD, Asked::Focus);
    for c in "12".chars() {
        hear(&mut h, Event::Key { key: crate::viewer::os::Key::Char(c), mods: Mods::default(), repeat: false });
    }
    assert_eq!(asked(&mut h, PRESS, Asked::Press), [Change::Typed(FIELD), Change::Pressed(PRESS)]);
    assert_eq!(h.tree.text(FIELD), "12");
}

/// A press is a click: the same changes, and the same tree after it.
#[test]
fn a_press_is_a_click() {
    for id in [GROUP, PRESS, TICK, RADIO_A, RADIO_B, LIST] {
        let (mut a, mut b) = (host(), host());
        let one = asked(&mut a, id, Asked::Press);
        let r = b.tree.scrolled(b.tree.node(id).unwrap().hit);
        let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
        let mut two = Vec::new();
        for what in [Pointer::Press, Pointer::Release] {
            two.extend(hear(&mut b, Event::Pointer { what, x, y, mods: Mods::default() }));
        }
        assert_eq!(one, two, "{id}");
        assert_eq!((&a.tree.nodes, a.tree.focus, a.tree.open()), (&b.tree.nodes, b.tree.focus, b.tree.open()), "{id}");
    }
}

/// In a column that is higher than its place.
#[test]
fn it_is_scrolled_to() {
    let mut h = host();
    h.place(Rect { x: 0, y: 0, w: 300, h: 80 }, 96);
    let place = |h: &Host| parts(h).list.iter().find(|p| p.key.id == RADIO_B).unwrap().place;
    assert!(place(&h).y > 80);
    asked(&mut h, RADIO_B, Asked::Show);
    assert!(place(&h).y > 0 && place(&h).y + place(&h).h <= 80, "{:?}", place(&h));
    assert_eq!(h.tree.focus, None);
    asked(&mut h, PRESS, Asked::Focus);
    let at = parts(&h).list[2].place;
    assert!(at.y >= 0 && at.y + at.h <= 80, "{at:?}");
}

/// Any tree is told in whole, and nothing asked of it stops it.
#[test]
fn any_tree_any_wish() {
    let mut d = Dice(0x5EED_0007);
    let mut done = 0;
    for _ in 0..300 {
        let mut h = Host::with(random_tree(&mut d), Style::dark(96), |s| Box::new(BoxFont::new(s)));
        let (wide, high) = (d.below(400) as i32, d.below(400) as i32);
        h.place(Rect { x: 5, y: 5, w: wide, h: high }, 96);
        for _ in 0..20 {
            let id = d.below(h.tree.nodes.len() + 2) as Id;
            let what = match d.below(8) {
                0 => Asked::Focus,
                1 | 2 => Asked::Press,
                3 => Asked::Open(d.one(2)),
                4 => Asked::Choose(d.below(5)),
                5 => Asked::Number(d.of(&[0.0, 7.5, -1e300, f64::INFINITY, f64::NAN, 1e12])),
                6 => Asked::Text(Typed::new(&random_text(&mut d))),
                _ => Asked::Show,
            };
            done += asked(&mut h, id, what).len();
            let all = parts(&h);
            let keys: std::collections::BTreeSet<Key> = all.list.iter().map(|p| p.key).collect();
            // (A random tree may have two nodes of one number.)
            let ids: std::collections::BTreeSet<Id> = h.tree.nodes.iter().map(|n| n.id).collect();
            if ids.len() == h.tree.nodes.len() {
                assert_eq!(keys.len(), all.list.len());
                covers(&all, 7, &h.tree, "any tree");
            }
            assert!(all.focus.is_none_or(|k| keys.contains(&k)));
        }
    }
    assert!(done > 300, "{done}");
}

#[test]
fn what_is_typed_at_once_is_cut_where_a_letter_ends() {
    assert_eq!(Typed::new("abc").words(), "abc");
    let long = format!("{}\u{e4}", "x".repeat(99));
    assert_eq!(Typed::new(&long).words(), "x".repeat(99));
    assert_eq!(format!("{:?}", Typed::new("a\"b")), "\"a\\\"b\"");
}
