//! The controls of the crop and export panel, drawn by the viewer itself
//! (PHASE6_DESIGN 4.3). A panel is one `Tree` of nodes, and everything reads
//! that: layout, drawing, clicks, the Tab key and the screen readers. Items V5
//! and V6 fill the files in, R7 `access`.
#![allow(dead_code)] // (until V12)

pub mod access;
pub mod boxfont;
pub mod button;
pub mod combo;
pub mod edit;
pub mod focus;
pub mod layout;
pub mod paint;
pub mod scroll;
pub mod slider;
pub mod style;
pub mod tip;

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
    /// One of several beside each other, of which one is on.
    Radio { on: bool },
    /// A list to pick from; with `typed`, a number may be typed instead, and
    /// `chosen` is None then.
    Combo { items: Vec<String>, chosen: Option<usize>, text: String, typed: bool },
    /// A number typed, or stepped with the arrows and the wheel. `suffix` stands
    /// behind it (" %"); with `wraps`, a step past one end goes on at the other.
    Number { value: f64, text: String, min: f64, max: f64, step: f64, decimals: u8, suffix: &'static str, wraps: bool },
    Slider { value: i32, min: i32, max: i32 },
    /// How far a save is; None: under way, nobody knows how far.
    Progress { percent: Option<u8> },
}

/// One control.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: Id,
    pub control: Control,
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
    /// Where `layout::place` put it, in client pixels before scrolling.
    pub rect: Rect,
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
    /// In the text of the node with the keyboard, in bytes: where the selection
    /// begins and where the caret is; the same when nothing is selected.
    pub caret: (usize, usize),
    /// The row under the pointer or the arrow keys in the open list, which Esc
    /// closes without choosing it.
    pub pick: Option<usize>,
    /// How far the column is scrolled, and how high it is, in pixels.
    pub scroll: i32,
    pub height: i32,
}

impl Tree {
    pub fn node(&self, id: Id) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: Id) -> Option<&mut Node> {
        self.nodes.iter_mut().find(|n| n.id == id)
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
    /// Typed or stepped, and taken: Enter, Tab or a click elsewhere.
    Number(Id, f64),
    Slid(Id, i32),
}

/// Words measured and drawn: by the system's font (`text`), in tests by
/// `boxfont`, so that they give the same pixels on every system.
pub trait Letters {
    fn width(&self, s: &str) -> i32;
    /// The height of a line.
    fn height(&self) -> i32;
    fn draw(&mut self, buf: &mut BackBuffer, r: Rect, s: &str, colour: [u8; 3], align: Align);
}
