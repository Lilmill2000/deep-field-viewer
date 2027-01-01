//! A tree in a window that is only thought of (`os::null`; on Windows too no
//! window is made and the user's clipboard is not touched).

use std::time::{Duration, Instant};

use super::*;
use crate::viewer::arrows::inside;
use crate::viewer::os::{Mods, Pointer::*};
use crate::viewer::ui::boxfont::BoxFont;
use crate::viewer::ui::tests::{random_letter, random_text, random_tree, Dice};

const NONE: Mods = Mods { shift: false, ctrl: false };
const SHIFT: Mods = Mods { shift: true, ctrl: false };
const CTRL: Mods = Mods { shift: false, ctrl: true };

const WORDS: Id = 0;
const PRESS: Id = 1;
const NUMBER: Id = 2;
const FIELD: Id = 3;
const LIST: Id = 4;
const OFF: Id = 5;

fn boxes(style: &Style) -> Box<dyn Letters> {
    Box::new(BoxFont::new(style))
}

struct Rig {
    host: Host,
    win: Win,
    now: Instant,
}

fn number() -> Control {
    Control::Number { value: 5.0, text: "5".into(), min: 0.0, max: 100.0, step: 1.0, decimals: 0, suffix: "", wraps: false, live: false }
}

/// A line of words, and a control of some kinds below each other; the button and the
/// one that is off have a tip.
fn rig(h: i32) -> Rig {
    let list = Control::Combo { items: vec!["PNG".into(), "JPEG".into()], chosen: Some(0), text: String::new(), typed: false };
    let nodes = vec![
        Node { grow: true, ..Node::new(WORDS, Control::Label, "one line") },
        Node { tip: "It does something".into(), ..Node::new(PRESS, Control::Button, "Press") },
        Node::new(NUMBER, number(), ""),
        Node::new(FIELD, Control::Field { text: "some text".into(), digits: 12 }, ""),
        Node::new(LIST, list, ""),
        Node { enabled: false, tip: "It does nothing yet".into(), ..Node::new(OFF, Control::Button, "Off") },
    ];
    let mut host = Host::with(Tree { nodes, ..Tree::default() }, Style::dark(96), boxes);
    host.place(Rect { x: 10, y: 20, w: 200, h }, 96);
    host.stale();
    Rig { host, win: Win::open((400, 400), 96), now: Instant::now() }
}

impl Rig {
    fn hear(&mut self, event: Event) -> Option<Vec<Change>> {
        let out = self.host.hear(event, self.now, self.win);
        self.host.settle();
        out
    }

    fn point(&mut self, what: Pointer, (x, y): (i32, i32)) -> Vec<Change> {
        self.hear(Event::Pointer { what, x, y, mods: NONE }).unwrap()
    }

    fn key(&mut self, key: Key, mods: Mods) -> Option<Vec<Change>> {
        self.hear(Event::Key { key, mods, repeat: false })
    }

    /// The time goes on; the timer comes when it is due.
    fn after(&mut self, ms: u64) -> Vec<Change> {
        self.now += Duration::from_millis(ms);
        let due = self.host.due().is_some_and(|t| t <= self.now);
        if due { self.hear(Event::Tool).unwrap() } else { Vec::new() }
    }

    fn at(&self, id: Id) -> (i32, i32) {
        let r = self.host.tree.scrolled(self.host.tree.node(id).unwrap().rect);
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    /// A number's upper arrow.
    fn up(&self) -> (i32, i32) {
        let r = self.host.tree.node(NUMBER).unwrap().rect;
        (r.x + r.w - 4, r.y + r.h / 4)
    }

    fn drawn(&mut self) -> BackBuffer {
        let mut buf = BackBuffer::new(400, 400).unwrap();
        self.host.draw(&mut buf, self.host.tree.view);
        buf
    }
}

#[test]
fn a_tip_comes_after_a_rest() {
    let mut r = rig(300);
    assert_eq!(r.host.due(), None);
    let at = r.at(PRESS);
    r.point(Move, at);
    assert_eq!(r.host.due(), Some(r.now + REST));
    // Each move begins it anew.
    r.after(600);
    r.point(Move, (at.0 + 1, at.1));
    // (The system says that a pointer moved also when it didn't.)
    r.after(600);
    r.point(Move, (at.0 + 1, at.1));
    assert_eq!(r.host.tip, None);
    r.host.stale();
    r.after(100);
    assert_eq!((r.host.tip, r.host.due()), (Some(PRESS), None));
    assert_eq!(r.host.stale().len(), 1);
    // It stays while the pointer is on the control, and goes with it.
    r.point(Move, at);
    assert_eq!((r.host.tip, r.host.stale().len(), r.host.due()), (Some(PRESS), 0, None));
    r.point(Move, r.at(WORDS));
    assert_eq!((r.host.tip, r.host.due()), (None, None));
    assert!(!r.host.stale().is_empty());

    // One that is off says why; one that is pressed, one with the keyboard in use or
    // when the pointer has left, nothing.
    r.point(Move, r.at(OFF));
    r.after(700);
    assert_eq!(r.host.tip, Some(OFF));
    r.point(Move, r.at(PRESS));
    r.point(Press, at);
    assert_eq!((r.host.tip, r.host.due()), (None, None));
    r.point(Move, (at.0 + 1, at.1));
    assert_eq!(r.host.due(), None);
    r.point(Release, at);
    assert_eq!(r.host.due(), None);
    r.point(Move, (at.0 + 2, at.1));
    r.key(Key::Tab, NONE);
    assert_eq!(r.host.due(), None);
    r.point(Move, (at.0 + 3, at.1));
    r.hear(Event::Left);
    assert_eq!((r.host.due(), r.host.tree.hot), (None, None));

    // At once when it is asked for, until the next key.
    r.host.stale();
    r.host.show_tip(OFF);
    r.host.settle();
    assert_eq!(r.host.stale().len(), 1);
    r.key(Key::Tab, NONE);
    assert_eq!(r.host.tip, None);
    // Or the keyboard goes elsewhere, or the column does.
    r.host.show_tip(OFF);
    r.host.leave();
    assert_eq!(r.host.tip, None);
    r.host.show_tip(OFF);
    r.host.place(Rect { x: 10, y: 20, w: 220, h: 300 }, 96);
    assert_eq!(r.host.tip, None);
}

#[test]
fn what_is_held_goes_on() {
    let mut r = rig(300);
    let up = r.up();
    assert_eq!(r.point(Press, up), [Change::Number(NUMBER, 6.0)]);
    assert_eq!(r.after(499), []);
    assert_eq!(r.after(1), [Change::Number(NUMBER, 7.0)]);
    assert_eq!(r.after(149), []);
    assert_eq!(r.after(1), [Change::Number(NUMBER, 8.0)]);
    r.point(Release, up);
    assert_eq!(r.host.due(), None);

    // The column's bar, held below its handle: a page, then again and again.
    let mut r = rig(60);
    let view = r.host.tree.view;
    let below = (view.x + view.w - 4, view.y + view.h - 2);
    r.point(Press, below);
    let first = r.host.tree.scroll;
    assert!(first > 0 && r.host.due() == Some(r.now + HOLD), "{first}");
    r.after(500);
    assert!(r.host.tree.scroll > first && r.host.due() == Some(r.now + BAR_AGAIN));
    // Taken away with the button down.
    r.hear(Event::Left);
    assert_eq!(r.host.due(), None);

    // Switched off with the button down.
    let mut r = rig(300);
    r.point(Press, up);
    r.host.tree.node_mut(NUMBER).unwrap().enabled = false;
    r.host.settle();
    assert_eq!(r.host.due(), None);
}

#[test]
fn it_copies_cuts_and_pastes() {
    let mut r = rig(300);
    r.win.set_clipboard("the user's own");
    let own = Some("the user's own".to_string());
    // Not in a text: the key is somebody else's.
    assert_eq!(r.key(Key::Char('c'), CTRL), None);
    r.point(Press, r.at(PRESS));
    r.point(Release, r.at(PRESS));
    assert_eq!((r.key(Key::Char('c'), CTRL), r.key(Key::Char('x'), CTRL)), (None, None));
    // In one with nothing selected: nothing happens.
    let field = r.at(FIELD);
    r.point(Press, field);
    r.point(Release, field);
    assert_eq!((r.key(Key::Char('c'), CTRL), r.key(Key::Char('x'), CTRL)), (Some(vec![Change::Look]), Some(vec![Change::Look])));
    assert_eq!((r.win.clipboard(), r.host.tree.text(FIELD)), (own.clone(), "some text"));

    r.key(Key::Home, NONE);
    (0..4).for_each(|_| assert!(r.key(Key::Right, SHIFT).is_some()));
    // (The key is still held from what it did elsewhere.)
    r.hear(Event::Key { key: Key::Char('c'), mods: CTRL, repeat: true });
    assert_eq!(r.win.clipboard(), own);
    r.key(Key::Char('c'), CTRL);
    assert_eq!((r.win.clipboard().as_deref(), r.host.tree.text(FIELD)), (Some("some"), "some text"));
    r.key(Key::Char('x'), CTRL);
    assert_eq!((r.win.clipboard().as_deref(), r.host.tree.text(FIELD), r.host.tree.typed), (Some("some"), " text", true));
    r.key(Key::End, NONE);
    r.key(Key::Char('v'), CTRL);
    assert_eq!(r.host.tree.text(FIELD), " textsome");
    // A number's too, as far as it can be one.
    r.key(Key::Tab, SHIFT);
    r.key(Key::Char('a'), CTRL);
    r.key(Key::Char('x'), CTRL);
    assert_eq!((r.win.clipboard().as_deref(), r.host.tree.text(NUMBER)), (Some("5"), ""));
}

/// A line that gets longer waits while a button is held, or it would come up
/// beside what it went down on.
#[test]
fn nothing_moves_under_a_held_button() {
    let mut r = rig(300);
    let at = r.at(PRESS);
    r.point(Move, at);
    r.point(Press, at);
    r.host.say(WORDS, "many\nlines\nnow", false);
    r.host.settle();
    assert_eq!(r.at(PRESS), at);
    assert_eq!(r.point(Release, at), [Change::Pressed(PRESS)]);
    assert!(r.at(PRESS).1 > at.1);

    // Nor does a longer title go over what is below it meanwhile.
    let nodes = vec![Node::new(WORDS, Control::Group { on: None }, "Title"), Node { inside: Some(0), ..Node::new(NUMBER, number(), "") }];
    r.host = Host::with(Tree { nodes, ..Tree::default() }, Style::dark(96), boxes);
    r.host.place(Rect { x: 10, y: 20, w: 200, h: 300 }, 96);
    let at = r.at(NUMBER);
    r.point(Press, at);
    let title = r.host.tree.nodes[0].hit;
    let below = Rect { y: title.y + title.h, h: 300 - title.h, ..r.host.tree.view };
    let before = r.drawn().copy_rect(below);
    r.host.tree.nodes[0].words = "Title\nand\nmore".into();
    r.host.settle();
    assert!(r.drawn().copy_rect(below) == before);
    r.point(Release, at);
    assert!(r.host.tree.nodes[0].hit.h > title.h);
}

#[test]
fn words_come_and_go() {
    let mut r = rig(300);
    let at = r.at(PRESS).1;
    // Room for the lines there were.
    r.host.say(WORDS, "1\n2\n3", false);
    r.host.settle();
    let below = r.at(PRESS).1;
    assert!(below > at);
    r.host.stale();
    r.host.say(WORDS, "1", true);
    r.host.settle();
    assert_eq!(r.at(PRESS).1, below);
    // Only that line is drawn again.
    assert_eq!(r.host.stale().len(), 1);
    r.host.say(WORDS, "", true);
    r.host.settle();
    assert_eq!(r.at(PRESS).1, below);
    r.host.say(WORDS, "1", false);
    r.host.settle();
    assert_eq!(r.at(PRESS).1, at);
    r.host.say(WORDS, "", false);
    r.host.settle();
    assert!(r.at(PRESS).1 < at && !r.host.tree.node(WORDS).unwrap().shown);
}

#[test]
fn no_more_is_drawn_than_changed() {
    let mut r = rig(300);
    r.host.settle();
    assert_eq!(r.host.stale(), []);
    r.point(Move, r.at(PRESS));
    let stale = r.host.stale();
    let button = r.host.tree.node(PRESS).unwrap().rect;
    assert!(stale.len() == 1 && stale[0].w <= button.w + 8 && stale[0].h <= button.h + 8, "{stale:?}");
    r.host.place(r.host.tree.view, 96);
    assert_eq!(r.host.stale(), []);

    let r2 = |x, w| Rect { x, y: 0, w, h: 5 };
    assert_eq!(fewest(vec![r2(3, 2), r2(0, 9), r2(4, 0), r2(20, 1), r2(1, 1)]), [r2(0, 9), r2(20, 1)]);
    assert_eq!(fewest((0..9).map(|k| r2(k * 10, 5)).collect()), [r2(0, 85)]);
}

/// A column with no width at all still has the keyboard's frame, which stands out.
#[test]
fn a_frame_goes_where_its_control_goes() {
    let nodes = vec![Node { grow: true, ..Node::new(WORDS, Control::Label, "1\n2\n3") }, Node::new(PRESS, Control::Group { on: Some(true) }, "")];
    let mut r = Rig { host: Host::with(Tree { nodes, ..Tree::default() }, Style::dark(96), boxes), ..rig(300) };
    let view = Rect { x: 10, y: 20, w: 2 * r.host.style.px(layout::MARGIN), h: 300 };
    r.host.place(view, 96);
    r.key(Key::Tab, NONE);
    r.host.stale();
    let (mut buf, at) = (r.drawn(), r.at(PRESS));
    r.host.say(WORDS, "1", false);
    r.host.settle();
    assert!(r.at(PRESS).1 < at.1);
    for part in r.host.stale() {
        r.host.draw(&mut buf, part);
    }
    assert!(buf.copy_rect(view) == r.drawn().copy_rect(view));
}

/// What is said in an open list can change under it.
#[test]
fn an_open_list_shows_what_is_chosen() {
    let mut r = rig(300);
    r.point(Press, r.at(LIST));
    r.point(Release, r.at(LIST));
    let all = combo::place(&r.host.tree, None, &r.host.style, &BoxFont::new(&r.host.style)).unwrap();
    r.host.stale();
    if let Control::Combo { chosen, .. } = &mut r.host.tree.node_mut(LIST).unwrap().control {
        *chosen = Some(1);
    }
    r.host.settle();
    assert!(r.host.stale().contains(&all));
}

#[test]
fn the_keyboard_comes_and_goes() {
    let mut r = rig(300);
    assert!(!r.host.at_end(false) && !r.host.at_end(true));
    r.host.enter(false);
    assert_eq!(r.host.tree.focus, Some(PRESS));
    assert!(r.host.at_end(true) && !r.host.at_end(false));
    r.host.enter(true);
    assert_eq!(r.host.tree.focus, Some(LIST));
    assert!(r.host.at_end(false) && !r.host.at_end(true));
    r.key(Key::Tab, SHIFT);
    r.key(Key::Char('7'), NONE);
    // It counts, and the keyboard and the caret stay: the typing goes on.
    assert_eq!(r.host.take(), [Change::Typed(FIELD)]);
    assert_eq!((r.host.take(), r.host.tree.focus), (vec![], Some(FIELD)));
    r.key(Key::Char('8'), NONE);
    assert_eq!(r.host.tree.text(FIELD), "78");
    assert_eq!(r.host.leave(), [Change::Typed(FIELD)]);
    assert_eq!((r.host.leave(), r.host.tree.focus), (vec![], None));
}

/// Off the screen nothing goes on, and what was typed has counted.
#[test]
fn nothing_goes_on_after_it_was_closed() {
    let quiet = |r: &Rig| {
        let t = &r.host.tree;
        (t.focus, t.active, t.hot, t.part, t.list, t.typed, r.host.tip, r.host.due()) == (None, None, None, None, None, false, None, None)
    };
    let mut r = rig(300);
    r.point(Press, r.at(FIELD));
    r.point(Release, r.at(FIELD));
    r.key(Key::Char('7'), NONE);
    assert_eq!(r.host.closed(), [Change::Typed(FIELD)]);
    assert!(quiet(&r) && r.host.closed().is_empty());
    // A list that is open, an arrow that is held, a button, a tip that is shown or waits.
    let list = r.at(LIST);
    let begin: [fn(&mut Rig); 5] = [
        |r| _ = (r.point(Press, r.at(LIST)), r.point(Release, r.at(LIST)), r.key(Key::Down, NONE)),
        |r| _ = r.point(Press, r.up()),
        |r| _ = r.point(Press, r.at(PRESS)),
        |r| _ = (r.point(Move, r.at(PRESS)), r.after(700)),
        |r| _ = r.point(Move, r.at(PRESS)),
    ];
    for (k, begin) in begin.into_iter().enumerate() {
        r.host.settle();
        r.host.stale();
        let before = r.drawn();
        begin(&mut r);
        assert!(!quiet(&r), "{k}");
        r.host.closed();
        assert!(quiet(&r), "{k}");
        // It lies there as it did (but for the number, which has gone a step).
        r.host.settle();
        assert!(k == 1 || r.drawn().copy_rect(r.host.tree.view) == before.copy_rect(r.host.tree.view), "{k}");
        // (The button comes up: over something new, that is all.)
        assert!(r.point(Release, list).iter().all(|c| *c == Change::Look), "{k}");
        r.hear(Event::Left);
    }

    // A list alone: nothing in it is chosen, and the keyboard stays.
    r.point(Press, list);
    r.point(Release, list);
    r.key(Key::Down, NONE);
    r.host.close_list();
    assert_eq!((r.host.tree.list, r.host.tree.active, r.host.tree.focus), (None, None, Some(LIST)));
    assert_eq!(r.host.tree.node(LIST).map(|n| &n.control), rig(300).host.tree.node(LIST).map(|n| &n.control));
    // (What is held without a list isn't its business.)
    r.point(Press, r.at(PRESS));
    r.host.close_list();
    assert_eq!(r.host.tree.active, Some(PRESS));
}

#[test]
fn the_pointer_shows_where_text_is() {
    let mut r = rig(300);
    let over = |r: &Rig, (x, y)| r.host.cursor(x, y);
    assert_eq!([PRESS, NUMBER, FIELD, LIST].map(|id| over(&r, r.at(id))), [None, Some(Cursor::Text), Some(Cursor::Text), None]);
    assert_eq!(over(&r, r.up()), None);
    // Text that is being selected, wherever the pointer goes.
    let field = r.at(FIELD);
    r.point(Press, field);
    assert_eq!(over(&r, r.at(PRESS)), Some(Cursor::Text));
    r.point(Release, field);
    let number = r.at(NUMBER);
    r.point(Press, number);
    assert_eq!(over(&r, r.up()), Some(Cursor::Text));
    r.point(Release, number);
    // Not over text while something else is held or a list lies there.
    r.point(Press, r.up());
    assert_eq!(over(&r, number), None);
    r.point(Release, r.up());
    r.point(Press, r.at(LIST));
    r.point(Release, r.at(LIST));
    assert_eq!((r.host.tree.list.is_some(), over(&r, field)), (true, None));
    r.key(Key::Escape, NONE);
    r.host.tree.node_mut(FIELD).unwrap().enabled = false;
    assert_eq!(over(&r, field), None);
}

/// Before it has its place there is nothing, and nothing goes wrong.
#[test]
fn it_waits_for_its_place() {
    let mut host = Host::with(random_tree(&mut Dice(7)), Style::dark(96), boxes);
    let mut buf = BackBuffer::new(9, 9).unwrap();
    host.settle();
    host.say(0, "words", true);
    host.draw(&mut buf, Rect { x: 0, y: 0, w: 9, h: 9 });
    assert_eq!(host.hear(Event::Key { key: Key::Tab, mods: NONE, repeat: false }, Instant::now(), Win::default()), None);
    assert!(host.stale().is_empty() && host.due().is_none());
}

/// The control says something else, as when the program says so.
fn another_value(control: &mut Control, d: &mut Dice) {
    match control {
        Control::Tick { on } | Control::Radio { on } | Control::Group { on: Some(on) } => *on ^= true,
        Control::Number { text, .. } | Control::Field { text, .. } => *text = random_text(d),
        Control::Combo { items, chosen, text, .. } => {
            *chosen = Some(d.below(5)).filter(|&k| k < items.len());
            *text = random_text(d);
        }
        Control::Progress { percent } => *percent = d.of(&[None, Some(0), Some(50), Some(100)]),
        Control::Slider { value, .. } => *value = d.below(120) as i32,
        Control::Label | Control::Button | Control::Group { on: None } => {}
    }
}

/// Whatever happens, the parts that are said to be stale are all that looks
/// another way than before. (Others with `DFV_SEED=` any number. The small ones here
/// are of columns too narrow for their controls, and a title with more lines all at once.)
#[test]
fn all_that_changed_is_drawn_again() {
    match std::env::var("DFV_SEED").ok().and_then(|s| s.parse().ok()) {
        Some(seed) => any_changes(Dice(seed)),
        None => [0x51_7cc1_b727_220a, 23, 25, 78].into_iter().for_each(|seed| any_changes(Dice(seed))),
    }
}

fn any_changes(mut d: Dice) {
    let (mut parts, mut all, mut steps) = (0, 0, 0);
    for _ in 0..250 {
        let mut r = Rig { host: Host::with(random_tree(&mut d), Style::dark(96), boxes), ..rig(300) };
        let mut view = Rect { x: 5, y: 9, w: 60 + d.below(300) as i32, h: 30 + d.below(340) as i32 };
        r.host.place(view, 96);
        let mut buf = BackBuffer::new(400, 400).unwrap();
        for step in 0..30 {
            steps += 1;
            let n = r.host.tree.nodes.len();
            let any = if n > 0 { r.host.tree.nodes[d.below(n)].id } else { 0 };
            let at = if d.one(2) && r.host.tree.index(any).is_some() { r.at(any) } else { (d.below(380) as i32, d.below(400) as i32) };
            let what = d.below(14);
            let old = r.host.tree.clone();
            match what {
                0..=4 => {
                    let what = d.of(&[Move, Move, Press, Release, DoubleClick]);
                    r.point(what, at);
                }
                5..=8 => {
                    let some = [Key::Tab, Key::Tab, Key::Char(' '), Key::Enter, Key::Left, Key::Up, Key::Down, Key::PageDown, Key::End, Key::Backspace, Key::Escape];
                    let key = if d.one(3) { Key::Char(random_letter(&mut d)) } else { d.of(&some) };
                    let mods = Mods { shift: d.one(3), ctrl: d.one(6) };
                    r.key(key, mods);
                }
                9 => {
                    let delta = d.of(&[120, -120, -600]);
                    r.hear(Event::Wheel { x: at.0, y: at.1, delta, mods: NONE });
                }
                10 => _ = r.after(700),
                11 => {
                    let words = d.of(&["", "a", "a few\nwords", "more words than have room in a line of it, surely", "\n\n"]);
                    r.host.say(any, words, d.one(2));
                }
                12 if n > 0 => {
                    let n = &mut r.host.tree.nodes[d.below(n)];
                    match d.below(4) {
                        0 => n.enabled ^= true,
                        1 => n.shown ^= true,
                        2 => another_value(&mut n.control, &mut d),
                        _ => _ = r.hear(Event::Left),
                    }
                }
                _ if d.one(4) => {
                    view.h = 30 + d.below(340) as i32;
                    r.host.place(view, d.of(&[96, 96, 144]));
                }
                _ => r.host.show_tip(any),
            }
            r.host.settle();
            let stale = r.host.stale();
            assert!(stale.len() <= PARTS, "{stale:?}");
            for part in stale {
                let part = clip(part, view);
                assert!(part.w > 0 && part.h > 0, "{part:?} of {view:?}");
                r.host.draw(&mut buf, part);
                parts += (part.w * part.h) as u64;
            }
            all += (view.w * view.h) as u64;
            let whole = r.drawn();
            let (a, b) = (buf.copy_rect(view), whole.copy_rect(view));
            if let Some(i) = (0..a.len()).find(|&i| a[i] != b[i]) {
                let (x, y) = (i as i32 / 4 % view.w, i as i32 / 4 / view.w);
                let t = &r.host.tree;
                let near = |t: &Tree| t.nodes.iter().filter(|n| inside(t.scrolled(n.rect), view.x + x, view.y + y)).map(|n| format!("{n:?}")).collect::<Vec<_>>().join("\n");
                panic!("step {step} ({what}): ({}, {}) in {view:?} was not drawn again\n{}\n->\n{}\n{:?} {:?} {:?} {:?} {:?} {:?}\n{:?} {:?} {:?} {:?} {:?} {:?}", view.x + x, view.y + y, near(&old), near(t), old.focus, old.hot, old.active, old.part, old.list, old.scroll, t.focus, t.hot, t.active, t.part, t.list, t.scroll);
            }
        }
    }
    println!("{steps} steps, {} % of the pixels drawn", 100 * parts / all);
    assert!(parts < all / 2);
}
