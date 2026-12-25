//! The controls of the crop and export panel, drawn by the viewer itself
//! (PHASE6_DESIGN 4.3). A panel is one `Tree` of nodes, and everything reads
//! that: layout, drawing, clicks, the Tab key and the screen readers.
//!
//! Whoever shows a panel puts it into a `host::Host`, which takes the window's
//! events and says what to draw again. It calls `layout::place` when the column's
//! size, the style, words or what is shown have changed, `paint::draw` to draw,
//! and for events `focus::{pointer, wheel, key, again, leave, cancel}`, which hand
//! each to the file of its control and answer with the `Change`s. `tip` draws a
//! node's tip when asked. `access` says for a screen reader what there is.
#![allow(dead_code)] // (until V12)

pub mod access;
pub mod boxfont;
pub mod button;
pub mod combo;
pub mod edit;
pub mod focus;
pub mod host;
pub mod layout;
pub mod paint;
pub mod scroll;
pub mod slider;
pub mod strip;
pub mod style;
#[cfg(test)]
pub mod tests;
pub mod tip;

use std::time::Instant;

use super::render::{BackBuffer, Rect};
use super::text::Align;
use style::Role;

/// Names a node for whoever built the tree.
pub type Id = u16;

/// What a node is, with its value.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    /// A frame with its words on top, around the nodes that name it in `inside`.
    /// With `on`, a tick stands before the words, and unticked what is inside is off.
    Group { on: Option<bool> },
    /// Words; too long for a line, they wrap.
    Label,
    Button,
    Tick { on: bool },
    /// One of several, of which one is on: those that follow each other in the
    /// same group with nothing between them.
    Radio { on: bool },
    /// A list to pick from; with `typed`, something else may be typed instead:
    /// `text` is what is shown then, and `chosen` None unless an item says the same.
    Combo { items: Vec<String>, chosen: Option<usize>, text: String, typed: bool },
    /// Something typed and kept as it is, readable or not: whoever built the tree
    /// reads it. As wide as so many digits.
    Field { text: String, digits: u8 },
    /// A number typed, or stepped with the arrows and the wheel. `suffix` stands
    /// behind it (" %"); with `wraps`, a step at one end goes on at the other.
    /// `text` is `edit::shown(value, decimals)`, but for what is being typed. With
    /// `live` that counts with every letter, as far as it is a number within the
    /// limits (1.1.0's qualities do so); else at Enter, Tab or a click elsewhere.
    Number { value: f64, text: String, min: f64, max: f64, step: f64, decimals: u8, suffix: &'static str, wraps: bool, live: bool },
    Slider { value: i32, min: i32, max: i32 },
    /// How far a save is; None: under way, nobody knows how far.
    Progress { percent: Option<u8> },
}

/// One control.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: Id,
    pub control: Control,
    /// What it says. A field, a drop-down, a slider and a progress bar don't
    /// show it: there it is the name for a screen reader.
    pub words: String,
    /// Shown when the pointer rests on it.
    pub tip: String,
    /// The colour of its words.
    pub role: Role,
    pub enabled: bool,
    pub shown: bool,
    /// The place in `Tree::nodes` of the group it is in.
    pub inside: Option<usize>,
    /// On the same line as the node before it.
    pub beside: bool,
    /// Takes a share of the room left on its line. (A label without words that
    /// does pushes what follows to the right.)
    pub grow: bool,
    /// Where `layout::place` put it, in client pixels before scrolling; empty
    /// while it is not shown.
    pub rect: Rect,
    /// The part of `rect` that is clicked: a group's tick and words, of
    /// everything else all of it.
    pub hit: Rect,
}

impl Node {
    /// A control that is shown and on, on a line of its own.
    pub fn new(id: Id, control: Control, words: &str) -> Node {
        Node {
            id,
            control,
            words: words.into(),
            tip: String::new(),
            role: Role::Text,
            enabled: true,
            shown: true,
            inside: None,
            beside: false,
            grow: false,
            rect: Rect::default(),
            hit: Rect::default(),
        }
    }

    /// Whether it does something when clicked, and can have the keyboard.
    pub fn acts(&self) -> bool {
        !matches!(self.control, Control::Label | Control::Progress { .. } | Control::Group { on: None })
    }
}

/// A panel's nodes, top to bottom, which is also the order of the Tab key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    pub nodes: Vec<Node>,
    /// The node with the keyboard.
    pub focus: Option<Id>,
    /// The node under the pointer.
    pub hot: Option<Id>,
    /// The node a button is held down on, or whose list is open.
    pub active: Option<Id>,
    /// The part of `active`, or without it the column's bar, that is held.
    pub part: Option<Part>,
    /// The open list, when `active` is a drop-down.
    pub list: Option<List>,
    /// In the text of the node with the keyboard, in bytes: where the selection
    /// begins and where the caret is; the same when nothing is selected. (The
    /// panel can give that node another text: whoever reads it stays within.)
    pub caret: (usize, usize),
    /// Something was typed there that doesn't count yet, or isn't shown yet as it
    /// counts. (Give that node no new text while it is so, or it is lost.)
    pub typed: bool,
    /// The letters typed one soon after the other in a drop-down, small ones, and
    /// until when the next one belongs to them.
    pub word: (String, Option<Instant>),
    /// How far that text is moved to the left in its field, in pixels.
    pub slid: i32,
    /// The wheel: what is left of less than a notch.
    pub turned: i32,
    /// Where the column is shown: the area `layout::place` was given.
    pub view: Rect,
    /// How far the column is scrolled, and how high it is, in pixels.
    pub scroll: i32,
    pub height: i32,
}

/// What of a control, or of the column's bar, a button is held down on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The handle of a bar or a slider, so many pixels behind its start.
    Handle(i32),
    /// A bar or a slider, beside the handle.
    Beside,
    /// The arrow of a number that goes up, or down.
    Arrow { up: bool },
}

/// An open list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct List {
    /// The row under the pointer or the arrow keys, which Esc doesn't choose.
    pub pick: Option<usize>,
    /// The first row that is shown.
    pub first: usize,
    /// Where the press was that opened it, while the pointer has not gone further
    /// from there than a hand does that only clicks.
    pub from: Option<(i32, i32)>,
}

impl Tree {
    pub fn node(&self, id: Id) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: Id) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    /// The place of node `id` in `nodes`.
    pub fn index(&self, id: Id) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    /// What stands in node `id`, where something can be typed; else nothing.
    pub fn text(&self, id: Id) -> &str {
        match self.node(id).map(|n| &n.control) {
            Some(Control::Field { text, .. } | Control::Number { text, .. } | Control::Combo { text, typed: true, .. }) => text,
            _ => "",
        }
    }

    /// The group node `i` is in. (It stands before `i`: any other `inside` is
    /// taken for none, so nothing here goes round in circles.)
    pub fn group_of(&self, i: usize) -> Option<usize> {
        self.nodes[i].inside.filter(|&g| g < i && matches!(self.nodes[g].control, Control::Group { .. }))
    }

    /// Whether node `i` is shown, with the groups around it.
    pub fn seen(&self, i: usize) -> bool {
        self.nodes[i].shown && self.group_of(i).is_none_or(|g| self.seen(g))
    }

    /// Whether node `i` is shown and on: not switched off by itself, nor by a
    /// group around it that is off or unticked.
    pub fn usable(&self, i: usize) -> bool {
        let n = &self.nodes[i];
        let inside = |g: usize| self.usable(g) && self.nodes[g].control != Control::Group { on: Some(false) };
        n.shown && n.enabled && self.group_of(i).is_none_or(inside)
    }

    /// The drop-down whose list is open, by its place in `nodes`.
    pub fn open(&self) -> Option<usize> {
        let i = self.list.and(self.active).and_then(|id| self.index(id))?;
        (matches!(self.nodes[i].control, Control::Combo { .. }) && self.usable(i)).then_some(i)
    }

    /// Nothing is held any more, and no list is open.
    pub fn let_go(&mut self) {
        (self.active, self.part, self.list) = (None, None, None);
    }

    /// The wheel turned: how many whole steps of `per` that makes with what was
    /// left before. (Some wheels tell less than a notch at a time.)
    fn turn(&mut self, delta: i32, per: i32) -> i32 {
        let all = self.turned.saturating_add(delta);
        self.turned = all % per;
        all / per
    }

    /// A rectangle of a node where it is on the screen now.
    pub fn scrolled(&self, r: Rect) -> Rect {
        Rect { y: r.y.saturating_sub(self.scroll), ..r }
    }

    /// Scroll to `to` pixels from the top, or as far as the column goes. True:
    /// something moved.
    pub fn scroll_to(&mut self, to: i32) -> bool {
        let to = to.min(self.height - self.view.h).max(0);
        std::mem::replace(&mut self.scroll, to) != to
    }
}

/// What an event did to a node, for the panel's model. The node holds the new
/// value already.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// Taken, but no value is new: only its look.
    Look,
    Pressed(Id),
    /// A tick box, a group's tick, or a `Radio` (the others are off then).
    Ticked(Id, bool),
    Chosen(Id, usize),
    /// A `Number`'s value: stepped, or typed and taken at Enter, Tab or a click
    /// elsewhere, or at once if it is `live`.
    Number(Id, f64),
    /// The text is new: of a `Field` when it is taken, of a drop-down with every
    /// letter.
    Typed(Id),
    Slid(Id, i32),
}

/// Words for `Letters::draw_all`.
pub type Line = (Rect, String, [u8; 3], Align);

/// Words measured and drawn: by the system's font (`text`), in tests by
/// `boxfont`, so that they give the same pixels on every system.
pub trait Letters {
    fn width(&self, s: &str) -> i32;
    /// The height of a line.
    fn height(&self) -> i32;
    fn draw(&mut self, buf: &mut BackBuffer, r: Rect, s: &str, colour: [u8; 3], align: Align);
    /// Many lines, each as `draw` draws it: a font that has to get ready for that
    /// does it once.
    fn draw_all(&mut self, buf: &mut BackBuffer, lines: &[Line]) {
        for (r, s, colour, align) in lines {
            self.draw(buf, *r, s, *colour, *align);
        }
    }
}
