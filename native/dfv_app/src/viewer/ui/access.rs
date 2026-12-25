//! What a screen reader is told of a window: every control with its name, its
//! kind, its value, its state and its place (PHASE6_DESIGN 4.3, "As built with
//! P6-R7"). `Parts` is that list, the same on every system; nothing of it is made
//! before a reader has asked. `os::access_win` hands it to Windows' readers, R7b
//! does so on Linux and macOS.
//!
//! What a reader asks to be done comes back as `Asked` for a `Key`, and goes the
//! way of the mouse and the keys: a node's as `Event::Asked` through `Host::hear`,
//! a button's of the toolbar as a click on it.
//!
//! Who has a `Host` is in the list with one line, `host.parts(parts)`, in
//! `Tool::parts` or `Second::parts`, and hears with one, `Event::Asked` handed to
//! what hears its other events. A button of the toolbar, of the status bar or of
//! the full-screen bar is there when it has a tooltip (`chrome::tip_ids`).

use super::combo;
use super::host::Host;
use super::{Control, Id, Tree};
use crate::viewer::render::Rect;

/// Which part of a window: whose it is (0: the window's own; else a tool's number),
/// and which of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    pub of: u32,
    pub id: Id,
    /// Of a drop-down, an item of its open list, from 1; of a group with a tick,
    /// `FRAME` is the group and 0 the tick. Else 0.
    pub item: u16,
}

/// See `Key::item`.
pub const FRAME: u16 = u16::MAX;

/// The window's own parts that are no button.
pub const PICTURE: Key = Key { of: 0, id: 1000, item: 0 };
pub const TOOLBAR: Key = Key { of: 0, id: 1001, item: 0 };
pub const STATUS: Key = Key { of: 0, id: 1002, item: 0 };
pub const PANEL: Key = Key { of: 0, id: 1003, item: 0 };

impl Key {
    /// Never 0: that is the window.
    pub fn number(self) -> u64 {
        (self.of as u64) << 32 | (self.id as u64) << 16 | self.item as u64 | 1 << 63
    }

    pub fn of_number(n: u64) -> Option<Key> {
        (n >> 63 == 1).then_some(Key { of: (n >> 32) as u32 & 0x7FFF_FFFF, id: (n >> 16) as u16, item: n as u16 })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    // What is around others.
    Bar,
    Status,
    Panel,
    Group,
    /// Words that only stand there.
    #[default]
    Words,
    /// Words that are read out when they are others: a message, a warning.
    News,
    Picture,
    Button,
    Tick,
    Radio,
    List,
    /// A drop-down in which something else can be typed.
    TypedList,
    /// Of an open list.
    Item,
    Field,
    Number,
    Slider,
    Progress,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Part {
    pub key: Key,
    /// What it is in; None: the window.
    pub inside: Option<Key>,
    pub kind: Kind,
    pub name: String,
    /// More about it: its tip.
    pub help: String,
    /// The keys that do the same.
    pub keys: String,
    /// What stands in it, as it is shown.
    pub value: String,
    /// The same as a number: the value, the least, the most and a step.
    pub number: Option<[f64; 4]>,
    /// Ticked, held down or chosen. None: it is nothing of the kind.
    pub on: Option<bool>,
    /// Its list is open. None: it has none.
    pub open: Option<bool>,
    pub enabled: bool,
    /// It can have the keyboard.
    pub keyboard: bool,
    /// In client pixels, also when it is scrolled out of its panel.
    pub place: Rect,
}

/// A window's parts, each behind the one it is in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parts {
    pub list: Vec<Part>,
    /// Who has the keyboard; None: the window itself.
    pub focus: Option<Key>,
    /// It is a box that asks something, and is read out as one.
    pub asks: bool,
    /// Whose parts come now, and what they are in.
    pub of: u32,
    pub inside: Option<Key>,
}

impl Parts {
    /// A part of `of`'s, in `inside`. (The caller fills in the rest.)
    pub fn add(&mut self, id: Id, kind: Kind, name: &str, place: Rect) -> &mut Part {
        let key = Key { of: self.of, id, item: 0 };
        self.push(Part { key, inside: self.inside, kind, name: name.into(), enabled: true, place, ..Part::default() })
    }

    fn push(&mut self, part: Part) -> &mut Part {
        let at = self.list.len();
        self.list.push(part);
        &mut self.list[at]
    }

    /// The controls of `tree` that are shown. `row` says where a row of its open list is.
    pub fn tree(&mut self, tree: &Tree, row: impl Fn(usize) -> Option<Rect>) {
        let (of, around) = (self.of, self.inside);
        let key = |i: usize, item| Key { of, id: tree.nodes[i].id, item };
        for (i, n) in tree.nodes.iter().enumerate().filter(|(i, _)| tree.seen(*i)) {
            // (A label that only pushes others away.)
            if n.control == Control::Label && n.words.trim().is_empty() {
                continue;
            }
            let inside = tree.group_of(i).map_or(around, |g| Some(key(g, FRAME)));
            let (name, help) = named(&n.words, &n.tip);
            let enabled = tree.usable(i);
            let mut part = Part { key: key(i, 0), inside, name, help, enabled, keyboard: enabled && n.acts(), place: tree.scrolled(n.hit), ..Part::default() };
            match &n.control {
                Control::Group { on } => {
                    let frame = Part { key: key(i, FRAME), kind: Kind::Group, place: tree.scrolled(n.rect), keyboard: false, ..part.clone() };
                    let inside = Some(self.push(frame).key);
                    if on.is_none() {
                        continue;
                    }
                    (part.inside, part.kind, part.on) = (inside, Kind::Tick, *on);
                }
                Control::Label => part.kind = Kind::Words,
                Control::Button => part.kind = Kind::Button,
                Control::Tick { on } => (part.kind, part.on) = (Kind::Tick, Some(*on)),
                Control::Radio { on } => (part.kind, part.on) = (Kind::Radio, Some(*on)),
                Control::Combo { items, chosen, text, typed } => {
                    part.kind = if *typed { Kind::TypedList } else { Kind::List };
                    part.value = if *typed { text.clone() } else { chosen.and_then(|k| items.get(k)).cloned().unwrap_or_default() };
                    part.open = Some(tree.open() == Some(i));
                }
                Control::Field { text, .. } => (part.kind, part.value) = (Kind::Field, text.clone()),
                Control::Number { value, text, min, max, step, suffix, .. } => {
                    (part.kind, part.value) = (Kind::Number, format!("{text}{suffix}"));
                    part.number = Some([*value, *min, *max, *step]);
                }
                Control::Slider { value, min, max } => {
                    (part.kind, part.value) = (Kind::Slider, value.to_string());
                    part.number = Some([*value, *min, *max, 1].map(f64::from));
                }
                Control::Progress { percent } => progress(&mut part, percent.map(u32::from)),
            }
            let part = self.push(part).key;
            if tree.focus == Some(n.id) {
                self.focus = Some(part);
            }
            if let (Control::Combo { items, chosen, .. }, true) = (&n.control, tree.open() == Some(i)) {
                for (k, item) in items.iter().enumerate().take(FRAME as usize - 1) {
                    let place = row(k).unwrap_or_default();
                    let on = Some(Some(k) == *chosen);
                    self.push(Part { key: key(i, k as u16 + 1), inside: Some(part), kind: Kind::Item, name: item.clone(), on, enabled: true, place, ..Part::default() });
                }
                if let Some(pick) = tree.list.and_then(|l| l.pick).filter(|&k| k < items.len()) {
                    self.focus = Some(key(i, pick as u16 + 1));
                }
            }
        }
    }
}

/// A bar that says how far something is; None: nobody knows.
pub fn progress(part: &mut Part, percent: Option<u32>) {
    part.kind = Kind::Progress;
    if let Some(p) = percent {
        (part.value, part.number) = (format!("{p}%"), Some([p as f64, 0.0, 100.0, 1.0]));
    }
}

/// What a control is called that shows `words`, and what else is to be said of it.
/// (One that shows a sign is called by what its tip says.)
pub fn named(words: &str, tip: &str) -> (String, String) {
    let shown = crate::viewer::words::shown(words.trim());
    if shown.chars().any(char::is_alphanumeric) || tip.is_empty() {
        // (Without the sign before or behind the words.)
        let name = shown.trim_matches(|c: char| !c.is_alphanumeric() && !c.is_ascii()).trim();
        return (if name.is_empty() { shown } else { name }.into(), tip.into());
    }
    let (first, more) = tip.split_once('\n').unwrap_or((tip, ""));
    (if shown == "?" { format!("Help: {first}") } else { first.into() }, more.trim().into())
}

/// "Zoom in (+, =)": what it says, and the keys.
pub fn keys_of(tip: &str) -> (&str, &str) {
    let cut = tip.strip_suffix(')').and_then(|t| t.rsplit_once(" ("));
    cut.unwrap_or((tip, ""))
}

impl Host {
    /// Its controls, for a reader.
    pub fn parts(&self, parts: &mut Parts) {
        let row = |k| combo::place(&self.tree, Some(k), self.style(), self.letters()?);
        parts.tree(&self.tree, row);
    }
}

// ------------------------------------------------------------------ what is asked

/// What a reader wants done with a control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Asked {
    /// The keyboard is to be here.
    Focus,
    /// A click on it.
    Press,
    /// Its list is to be open, or closed.
    Open(bool),
    /// This item of its list, from 0.
    Choose(usize),
    Number(f64),
    Text(Typed),
    /// It is to be seen: scrolled to.
    Show,
}

/// The node that `key` belongs to, and what is asked of it; None: nothing can be. (The
/// items of a list are its own, and a group with a tick is told as two parts.)
pub fn of_node(key: Key, what: Asked) -> Option<(Id, Asked)> {
    match (key.item, what) {
        (0, _) | (FRAME, Asked::Show) => Some((key.id, what)),
        (FRAME, _) => None,
        (k, Asked::Press | Asked::Focus) => Some((key.id, Asked::Choose(k as usize - 1))),
        _ => None,
    }
}

/// What a reader types into a field at once, as long as anybody could
/// (`edit::LONGEST`): an `Event` is copied.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Typed {
    long: u8,
    text: [u8; 100],
}

impl Typed {
    pub fn new(words: &str) -> Typed {
        let end = (0..=words.len().min(100)).rev().find(|&at| words.is_char_boundary(at)).unwrap_or(0);
        let mut text = [0; 100];
        text[..end].copy_from_slice(&words.as_bytes()[..end]);
        Typed { long: end as u8, text }
    }

    pub fn words(&self) -> &str {
        std::str::from_utf8(&self.text[..self.long as usize]).unwrap_or("")
    }
}

impl std::fmt::Debug for Typed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.words().fmt(f)
    }
}

#[cfg(test)]
pub mod tests;
