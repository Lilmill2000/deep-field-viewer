//! A tree in a window, for whoever shows one: the panel beside the picture, a
//! dialog, the strip over a preview. It hands the window's events to the tree,
//! keeps the time for tips and for what is held down, copies and cuts, and finds
//! out what looks different, so that no more than that is drawn again.
//!
//! In this order: `place` says where it is. `hear` takes an event and answers
//! with what it changed. After that, and after nodes of `tree` were changed from
//! outside, `settle`; then `stale` are the parts to draw again (`draw`), and `due`
//! is when an `Event::Timer` is wanted. None is while nothing is held and the
//! pointer doesn't rest on something with a tip.

use std::time::{Duration, Instant};

use super::layout::{self, wrap, ARROWS, MARGIN};
use super::paint::{self, ringed, Look, SystemFont};
use super::style::{self, Style};
use super::{boxfont, combo, edit, focus, tip, Change, Control, Id, Letters, List, Node, Part, Tree};
use crate::viewer::chrome::clip;
use crate::viewer::os::{Cursor, Event, Key, Pointer, Win};
use crate::viewer::render::{BackBuffer, Rect};

/// How long the pointer rests on a control before its tip comes (Qt's time).
pub const REST: Duration = Duration::from_millis(700);
/// How long an arrow or a bar is held before it goes on by itself, and then how
/// often: a number's arrow, and all else (Qt's times).
const HOLD: Duration = Duration::from_millis(500);
const ARROW_AGAIN: Duration = Duration::from_millis(150);
const BAR_AGAIN: Duration = Duration::from_millis(50);
/// A timer may come a moment early.
const EARLY: Duration = Duration::from_millis(2);
/// More parts than these are drawn as one.
const PARTS: usize = 8;

pub struct Host {
    pub tree: Tree,
    style: Style,
    /// None until it has been placed.
    letters: Option<Box<dyn Letters>>,
    /// It looks as the user has set it (`style::wanted`), and is so since that number.
    follows: Option<u32>,
    font: fn(&Style) -> Box<dyn Letters>,
    /// The pointer, where it was last.
    at: (i32, i32),
    /// The tip that is shown, and when the next one comes.
    tip: Option<Id>,
    rest: Option<Instant>,
    /// When what is held goes on.
    again: Option<Instant>,
    /// Words or what is shown changed while a button was held: `settle` lays
    /// the tree out when it has come up.
    late: bool,
    seen: Seen,
    stale: Vec<Rect>,
}

/// What is on the screen since the last `settle`.
#[derive(Default)]
struct Seen {
    nodes: Vec<(Node, State)>,
    scroll: i32,
    height: i32,
    /// The column's bar is held.
    bar: bool,
    list: Option<(Rect, List, Option<Part>)>,
    tip: Option<(Id, Rect)>,
}

/// What a node looks like beside what it says.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct State {
    look: Look,
    /// With the keyboard: the caret, and how far the text is moved.
    caret: (usize, usize, i32),
    /// Held: what of it.
    part: Option<Part>,
}

/// The system's font; without one the letters are boxes.
fn system(style: &Style) -> Box<dyn Letters> {
    match SystemFont::new(style) {
        Some(font) => Box::new(font),
        None => Box::new(boxfont::BoxFont::new(style)),
    }
}

impl Host {
    pub fn new(tree: Tree) -> Host {
        let (times, wants) = style::wanted();
        Host { follows: Some(times), ..Host::with(tree, Style::of(96, &wants), system) }
    }

    /// The same with letters of the caller's (the tests' boxes).
    #[cfg(test)]
    pub fn new_with(tree: Tree, font: fn(&Style) -> Box<dyn Letters>) -> Host {
        Host { font, ..Host::new(tree) }
    }

    /// In another style, with letters of its own (the tests' boxes).
    pub fn with(tree: Tree, style: Style, font: fn(&Style) -> Box<dyn Letters>) -> Host {
        Host {
            tree,
            style,
            letters: None,
            follows: None,
            font,
            at: (0, 0),
            tip: None,
            rest: None,
            again: None,
            late: false,
            seen: Seen::default(),
            stale: Vec::new(),
        }
    }

    pub fn style(&self) -> &Style {
        &self.style
    }

    /// None until it has been placed.
    pub fn letters(&self) -> Option<&dyn Letters> {
        self.letters.as_deref()
    }

    // ------------------------------------------------------------ where it is

    /// The column is `area` of the window now, at `dpi`. (Nothing is done when it
    /// was already, and the user has set nothing else since.)
    pub fn place(&mut self, area: Rect, dpi: u32) {
        let area = Rect { w: area.w.max(0), h: area.h.max(0), ..area };
        let (times, wants) = style::wanted();
        let same = self.style.dpi == dpi && self.follows.is_none_or(|t| t == times);
        if same && self.letters.is_some() && self.tree.view == area {
            return;
        }
        if !same || self.letters.is_none() {
            self.style.dpi = dpi;
            if let Some(since) = &mut self.follows {
                (*since, self.style) = (times, Style::of(dpi, &wants));
            }
            self.letters = Some((self.font)(&self.style));
        }
        self.stale = vec![self.tree.view, area];
        self.tip = None;
        self.lay_out(area);
        self.settle();
    }

    fn lay_out(&mut self, area: Rect) {
        if let Some(letters) = &self.letters {
            layout::place(&mut self.tree, area, &self.style, &**letters);
            self.late = false;
        }
    }

    /// The nodes may say something else, or an event was heard: lay them out if
    /// they need it, and find what is to be drawn again.
    ///
    /// Nothing moves while a button is held down on a control, or a click on
    /// "Export" would miss it because the number typed before had just made a
    /// line above longer.
    pub fn settle(&mut self) {
        focus::let_go_lost(&mut self.tree);
        // (What was held or pointed at can be off or gone now: no timer for that.)
        self.rest = self.rest.filter(|_| self.tree.hot.is_some());
        self.again = self.again.filter(|_| goes_on(&self.tree));
        let held = self.tree.active.is_some() && self.tree.list.is_none();
        let (old, new) = (&self.seen.nodes, &self.tree.nodes);
        self.late |= old.len() != new.len() || old.iter().zip(new).any(|(old, new)| moves(&old.0, new));
        if self.late && !held {
            self.lay_out(self.tree.view);
        } else if let Some(letters) = &self.letters {
            edit::follow(&mut self.tree, &self.style, &**letters);
        }
        self.compare();
    }

    /// What `settle` found since this was asked last.
    pub fn stale(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.stale)
    }

    /// Node `id`, a label with a line for itself (`grow`), says `words`; nothing:
    /// it isn't shown. With `room` it keeps as many lines as it had, so that what
    /// is below stays where it is.
    pub fn say(&mut self, id: Id, words: &str, room: bool) {
        let Some(n) = self.tree.node_mut(id) else { return };
        let mut more = 0;
        if let Some(letters) = self.letters.as_deref().filter(|_| room && n.rect.h > 0) {
            more = n.rect.h / letters.height().max(1) - wrap(letters, words, n.rect.w).len() as i32;
        }
        n.words.clear();
        n.words.push_str(words);
        n.words.extend((0..more).map(|_| '\n'));
        n.shown = !n.words.is_empty();
    }

    // ------------------------------------------------------------ what happens

    /// An event of the window. None: it is nothing to the tree, a key is still
    /// free. `win` is for the clipboard. (`settle` comes next, always.)
    pub fn hear(&mut self, event: Event, now: Instant, win: Win) -> Option<Vec<Change>> {
        let letters = &**self.letters.as_ref()?;
        let (tree, style) = (&mut self.tree, &self.style);
        let mut out = Vec::new();
        match event {
            Event::Pointer { what, x, y, .. } => {
                let (was, before) = (std::mem::replace(&mut self.at, (x, y)), tree.hot);
                out = focus::pointer(tree, style, letters, what, x, y);
                if what != Pointer::Move {
                    (self.tip, self.rest) = (None, None);
                } else if was != (x, y) || before != tree.hot {
                    // (It stays while the pointer moves on the same control.)
                    self.tip = self.tip.filter(|_| before == tree.hot);
                    let rests = self.tip.is_none() && tree.active.is_none() && tree.part.is_none();
                    let on = tree.hot.and_then(|id| tree.node(id));
                    self.rest = on.filter(|n| rests && !n.tip.is_empty()).map(|_| now + REST);
                }
            }
            Event::Left => {
                out = focus::cancel(tree);
                (tree.hot, self.tip, self.rest) = (None, None, None);
            }
            Event::Wheel { x, y, delta, .. } => {
                (self.tip, self.rest) = (None, None);
                out = focus::wheel(tree, style, x, y, delta);
            }
            Event::Key { key, mods, repeat } => {
                (self.tip, self.rest) = (None, None);
                match key {
                    Key::Char(c @ ('c' | 'x')) if mods.ctrl && edit::has_text(tree) => {
                        // (Nothing selected: the clipboard keeps what it has.)
                        let copied = !repeat && !edit::selected(tree).is_empty() && win.set_clipboard(edit::selected(tree));
                        out.push(Change::Look);
                        if copied && c == 'x' {
                            out = focus::key(tree, style, letters, Key::Delete, Default::default(), false, &|| None);
                        }
                    }
                    _ => out = focus::key(tree, style, letters, key, mods, repeat, &|| win.clipboard()),
                }
                if out.is_empty() {
                    return None;
                }
            }
            Event::Asked { id, what } => {
                (self.tip, self.rest) = (None, None);
                out = focus::asked(tree, style, letters, id, what);
            }
            Event::Timer(_) | Event::Tool => {
                let come = |t: Option<Instant>| t.is_some_and(|t| t <= now + EARLY);
                if come(self.again) {
                    out = focus::again(tree, style, letters, self.at.0, self.at.1);
                    self.again = Some(now + if matches!(tree.part, Some(Part::Arrow { .. })) { ARROW_AGAIN } else { BAR_AGAIN });
                }
                if come(self.rest) {
                    (self.tip, self.rest) = (tree.hot, None);
                }
            }
            Event::Closed => {}
        }
        // Held: the first time after a while, then again and again.
        let goes_on = goes_on(&self.tree);
        self.again = self.again.filter(|_| goes_on).or_else(|| goes_on.then(|| now + HOLD));
        Some(out)
    }

    /// When the next `Event::Timer` is wanted; None: not at all.
    pub fn due(&self) -> Option<Instant> {
        self.again.into_iter().chain(self.rest).min()
    }

    /// The keyboard comes to the first control, or with `back` to the last.
    pub fn enter(&mut self, back: bool) {
        self.tree.focus = None;
        focus::step(&mut self.tree, back);
    }

    /// The keyboard goes elsewhere: what was typed is taken.
    pub fn leave(&mut self) -> Vec<Change> {
        (self.tip, self.rest) = (None, None);
        focus::leave(&mut self.tree)
    }

    /// What was typed counts now, and the keyboard and the caret stay where they are:
    /// before a shortcut that uses the values.
    pub fn take(&mut self) -> Vec<Change> {
        let (focus, caret) = (self.tree.focus, self.tree.caret);
        let out = if self.tree.typed { focus::leave(&mut self.tree) } else { Vec::new() };
        if focus != self.tree.focus {
            focus::give(&mut self.tree, focus, true);
            self.tree.caret = caret;
        }
        out
    }

    /// An open list closes, and nothing in it is chosen.
    pub fn close_list(&mut self) {
        if self.tree.list.is_some() {
            self.tree.let_go();
        }
    }

    /// It goes off the screen, and may come back as it is: what was typed is taken,
    /// then nothing has the keyboard, is held, open or under the pointer.
    pub fn closed(&mut self) -> Vec<Change> {
        let out = self.leave();
        self.tree.let_go();
        (self.tree.hot, self.again) = (None, None);
        out
    }

    /// The Tab key would come round to the other end now: whoever has something
    /// beside the tree lets it go there instead.
    pub fn at_end(&self, back: bool) -> bool {
        let Some(from) = self.tree.focus.and_then(|id| self.tree.index(id)) else { return false };
        let mut tree = self.tree.clone();
        focus::step(&mut tree, back);
        tree.focus.and_then(|id| tree.index(id)).is_none_or(|to| if back { to >= from } else { to <= from })
    }

    /// Show node `id`'s tip now, until a key, a click, or the pointer goes to
    /// another control.
    pub fn show_tip(&mut self, id: Id) {
        (self.tip, self.rest) = (Some(id), None);
    }

    /// The pointer's shape at (x, y); None: the usual one.
    pub fn cursor(&self, x: i32, y: i32) -> Option<Cursor> {
        let tree = &self.tree;
        let id = if tree.list.is_some() || tree.part.is_some() { None } else { tree.active.or(focus::at(tree, x, y)) }?;
        let i = tree.index(id).filter(|&i| tree.usable(i))?;
        let behind = match tree.nodes[i].control {
            Control::Field { .. } => 0,
            Control::Number { .. } | Control::Combo { typed: true, .. } => self.style.px(ARROWS),
            _ => return None,
        };
        let r = tree.nodes[i].rect;
        (tree.active == Some(id) || x < r.x + r.w - behind).then_some(Cursor::Text)
    }

    // ------------------------------------------------------------ how it looks

    /// Draw `part` of the window, as far as it is the column's.
    pub fn draw(&mut self, buf: &mut BackBuffer, part: Rect) {
        let (tree, style) = (&self.tree, &self.style);
        let part = clip(part, tree.view);
        let Some(letters) = self.letters.as_deref_mut().filter(|_| part.w > 0 && part.h > 0) else { return };
        paint::draw(tree, part, style, letters, buf);
        // (All of it: what is outside `part` has been drawn the same before.)
        let near = |r: Rect| clip(r, part).w > 0 && clip(r, part).h > 0;
        if let Some(id) = self.tip.filter(|&id| tip::place(tree, id, tree.view, style, letters).is_some_and(near)) {
            tip::draw(tree, id, tree.view, style, letters, buf);
        }
    }

    /// What lies over all else now, for whoever draws in the column too: an open
    /// list, a tip.
    pub fn over(&self) -> Vec<Rect> {
        let (list, tip) = (self.seen.list.iter().map(|l| l.0), self.seen.tip.iter().map(|t| t.1));
        list.chain(tip).collect()
    }

    /// What is another than it was goes to `stale`, and is what is seen now.
    fn compare(&mut self) {
        let Some(letters) = self.letters.as_deref() else { return };
        let (tree, style, seen, stale) = (&self.tree, &self.style, &mut self.seen, &mut self.stale);
        let view = tree.view;
        let moved = seen.scroll != tree.scroll;
        // (In the column, as `rect` is.)
        let mut from = i32::MAX;
        let mut in_list = false;
        for (i, n) in tree.nodes.iter().enumerate() {
            let own = Some(n.id);
            let state = State {
                look: Look::of(tree, i),
                caret: if tree.focus == own { (tree.caret.0, tree.caret.1, tree.slid) } else { (0, 0, 0) },
                part: tree.part.filter(|_| tree.active == own),
            };
            let Some(old) = seen.nodes.get_mut(i) else {
                from = i32::MIN;
                seen.nodes.push((n.clone(), state));
                continue;
            };
            if old.1 == state && old.0 == *n {
                continue;
            }
            in_list |= tree.open() == Some(i);
            let (was, is) = (old.0.rect, n.rect);
            let is_group = matches!(n.control, Control::Group { .. });
            if (was, old.0.hit) != (is, n.hit) {
                // Of a group that has only become higher, all from its lower edge on.
                let taller = is_group && was.h > 0 && old.0.hit == n.hit && Rect { h: is.h, ..was } == is;
                let tops = if taller { [was.y + was.h.min(is.h) - style.line(); 2] } else { [was, is].map(|r| if r.h > 0 { r.y } else { i32::MAX }) };
                from = from.min(tops[0]).min(tops[1]);
            }
            // (Its title; all that is in it when that is another, or it comes or goes.)
            let own = if is_group && (old.0.shown, &old.0.words) == (n.shown, &n.words) { n.hit } else { is };
            stale.push(clip(ringed(tree.scrolled(own), style), view));
            *old = (n.clone(), state);
        }
        seen.nodes.truncate(tree.nodes.len());
        if from < i32::MAX {
            let y = from.saturating_sub(tree.scroll).max(view.y);
            stale.push(Rect { y, h: view.y + view.h - y, ..view });
        }

        let bar = tree.active.is_none() && tree.part.is_some();
        if (seen.height, seen.bar) != (tree.height, bar) {
            let w = style.px(MARGIN);
            stale.push(clip(Rect { x: view.x + view.w - w, w, ..view }, view));
        }
        let list = tree.list.zip(combo::place(tree, None, style, letters)).map(|(l, r)| (r, l, tree.part));
        if list != seen.list || in_list {
            match (seen.list, list) {
                (Some((r, was, part)), Some((r2, is, part2))) if !in_list && (r, was.first, part) == (r2, is.first, part2) => {
                    let row = |k| combo::place(tree, k, style, letters).filter(|_| k.is_some());
                    stale.extend(row(was.pick).into_iter().chain(row(is.pick)));
                }
                _ => stale.extend(seen.list.iter().chain(&list).map(|l| l.0)),
            }
        }
        let tip = self.tip.and_then(|id| Some((id, tip::place(tree, id, view, style, letters)?)));
        if tip != seen.tip {
            stale.extend(seen.tip.iter().chain(&tip).map(|t| t.1));
        }
        if tip.is_none() {
            self.tip = None;
        }
        (seen.scroll, seen.height, seen.bar, seen.list, seen.tip) = (tree.scroll, tree.height, bar, list, tip);
        if moved {
            stale.push(view);
        }
        *stale = fewest(std::mem::take(stale));
    }
}

/// Whether what is held does the same again and again until it is let go.
fn goes_on(tree: &Tree) -> bool {
    matches!(tree.part, Some(Part::Arrow { .. } | Part::Beside))
}

/// Whether another place may be wanted for node `new`, which was `old`. (It is still
/// of that kind.)
fn moves(old: &Node, new: &Node) -> bool {
    let items = |n: &Node| match &n.control {
        Control::Combo { items, .. } => items.len(),
        _ => 0,
    };
    (old.shown, items(old)) != (new.shown, items(new)) || old.words != new.words
}

/// The same parts without those that are inside another; all as one when they
/// are many.
fn fewest(parts: Vec<Rect>) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for r in parts.into_iter().filter(|r| r.w > 0 && r.h > 0) {
        if !out.iter().any(|o| clip(r, *o) == r) {
            out.retain(|o| clip(*o, r) != *o);
            out.push(r);
        }
    }
    if out.len() > PARTS {
        let all = out.iter().copied().reduce(|a, b| {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Rect { x, y, w: (a.x + a.w).max(b.x + b.w) - x, h: (a.y + a.h).max(b.y + b.h) - y }
        });
        out = all.into_iter().collect();
    }
    out
}

#[cfg(test)]
mod tests;
