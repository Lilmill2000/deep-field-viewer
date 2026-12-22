//! Which node an event is for, and the keyboard's way through the nodes.
//!
//! `pointer`, `wheel`, `key`, `leave` and `cancel` are what a panel hands its
//! events to, with the style and the letters the tree was placed with. The
//! answer is what they changed, in order (a click can take a number typed
//! elsewhere and press something); empty: nothing, and a key is still free for
//! the viewer.

use super::style::Style;
use super::{button, combo, edit, scroll, slider, Change, Control, Id, Letters, Tree};
use crate::viewer::arrows::inside;
use crate::viewer::os::{Key, Mods, Pointer};

/// The node at a point of the client area, one that is off too (it has a tip).
pub fn at(tree: &Tree, x: i32, y: i32) -> Option<Id> {
    if !inside(tree.view, x, y) {
        return None;
    }
    // (The last one: what is drawn later is on top.)
    let hit = |i: &usize| inside(tree.nodes[*i].hit, x, y.saturating_add(tree.scroll)) && tree.seen(*i);
    (0..tree.nodes.len()).rev().find(hit).map(|i| tree.nodes[i].id)
}

/// Whether node `id` is there and can be used now.
fn usable(tree: &Tree, id: Id) -> bool {
    tree.index(id).is_some_and(|i| tree.nodes[i].acts() && tree.usable(i))
}

/// The pointer did `what` at (x, y), wherever that is.
pub fn pointer(tree: &mut Tree, style: &Style, letters: &dyn Letters, what: Pointer, x: i32, y: i32) -> Vec<Change> {
    let under = at(tree, x, y);
    let before = std::mem::replace(&mut tree.hot, under);
    // A node that was switched off or hidden while it was held lets go.
    tree.active = tree.active.filter(|&id| usable(tree, id));
    if tree.active.is_none() {
        if let Some(change) = scroll::pointer(tree, style, what, x, y) {
            return vec![change];
        }
    }
    let mut out = Vec::new();
    // The node that is held, or whose list is open, hears of everything.
    let to = tree.active.or(under.filter(|&id| usable(tree, id)));
    if matches!(what, Pointer::Press | Pointer::DoubleClick) && tree.focus != to {
        out.extend(taken(tree));
        give(tree, to, false);
        out.push(Change::Look);
    }
    if let Some(id) = to {
        let change = match tree.node(id).map(|n| &n.control) {
            Some(Control::Combo { .. }) => combo::pointer(tree, id, style, letters, what, x, y),
            Some(Control::Number { .. }) => edit::pointer(tree, id, style, letters, what, x, y),
            Some(Control::Slider { .. }) => slider::pointer(tree, id, style, letters, what, x, y),
            _ => button::pointer(tree, id, what, x, y),
        };
        out.extend(change);
    }
    let lights = |id: Option<Id>| id.is_some_and(|id| usable(tree, id));
    if before != under && (lights(before) || lights(under)) {
        out.push(Change::Look);
    }
    tidy(out)
}

/// The wheel turned at (x, y), `delta` 120 for a notch away from the user.
pub fn wheel(tree: &mut Tree, style: &Style, x: i32, y: i32, delta: i32) -> Vec<Change> {
    let to = tree.active.or(at(tree, x, y)).filter(|&id| usable(tree, id));
    let change = to.and_then(|id| match tree.node(id).map(|n| &n.control) {
        Some(Control::Combo { .. }) => combo::wheel(tree, id, delta),
        Some(Control::Number { .. }) => edit::wheel(tree, id, delta),
        Some(Control::Slider { .. }) => slider::wheel(tree, id, delta),
        _ => None,
    });
    if change.is_some() {
        return change.into_iter().collect();
    }
    if !inside(tree.view, x, y) {
        return Vec::new();
    }
    // Three lines a notch.
    let pixels = -(delta as i64 * style.px(60.0) as i64 / 120) as i32;
    let view = tree.view;
    if !scroll::by(tree, view, pixels) {
        return Vec::new();
    }
    tree.hot = at(tree, x, y);
    vec![Change::Look]
}

/// A key came down, or with `repeat` it is still held and the system sends it
/// again. `clipboard` is asked only for a paste.
pub fn key(tree: &mut Tree, key: Key, mods: Mods, repeat: bool, clipboard: &dyn Fn() -> Option<String>) -> Vec<Change> {
    let mut out = Vec::new();
    if key == Key::Tab && !mods.ctrl {
        out.extend(taken(tree));
        if step(tree, mods.shift) {
            out.push(Change::Look);
        }
        return tidy(out);
    }
    let Some(id) = tree.focus.filter(|&id| usable(tree, id)) else { return out };
    out.extend(match tree.node(id).map(|n| &n.control) {
        Some(Control::Combo { .. }) => combo::key(tree, id, key, mods, repeat, clipboard),
        Some(Control::Number { .. }) => edit::key(tree, id, key, mods, clipboard),
        Some(Control::Slider { .. }) => slider::key(tree, id, key, mods),
        _ => button::key(tree, id, key, mods, repeat),
    });
    if !out.is_empty() {
        reveal(tree);
    }
    out
}

/// The keyboard goes elsewhere (a click on the picture): what was typed is taken.
pub fn leave(tree: &mut Tree) -> Vec<Change> {
    let mut out: Vec<Change> = taken(tree).into_iter().collect();
    if tree.focus.is_some() {
        give(tree, None, false);
        out.push(Change::Look);
    }
    tidy(out)
}

/// The mouse was let go or taken away. If a button was still held on a node, it
/// does nothing when it comes up. (An open list stays: its node is the active
/// one with no button held.)
pub fn cancel(tree: &mut Tree) -> Vec<Change> {
    let list = matches!(tree.active.and_then(|id| tree.node(id)).map(|n| &n.control), Some(Control::Combo { .. }));
    if tree.handle.is_none() && (list || tree.active.is_none()) {
        return Vec::new();
    }
    (tree.active, tree.handle, tree.hot) = (None, None, None);
    vec![Change::Look]
}

/// The keyboard to the next node that can take it, or with `back` to the one
/// before, scrolled into view; from the last on to the first. Of radios only
/// the one that is on is a stop, as in Windows' own dialogs: the arrow keys go
/// through them. False: there is no such node.
pub fn step(tree: &mut Tree, back: bool) -> bool {
    let n = tree.nodes.len();
    let from = tree.focus.and_then(|id| tree.index(id)).unwrap_or(if back { 0 } else { n.saturating_sub(1) });
    let to = (1..=n).map(|k| (from + if back { n - k } else { k }) % n).find(|&i| stop(tree, i));
    give(tree, to.map(|i| tree.nodes[i].id), true);
    reveal(tree);
    to.is_some()
}

/// Whether the Tab key stops at node `i`.
fn stop(tree: &Tree, i: usize) -> bool {
    if !tree.nodes[i].acts() || !tree.usable(i) {
        return false;
    }
    if !matches!(tree.nodes[i].control, Control::Radio { .. }) {
        return true;
    }
    let on = |k: &usize| tree.nodes[*k].control == Control::Radio { on: true };
    let mut radios = button::radios(tree, i).filter(|&k| tree.usable(k));
    radios.clone().find(on).or(radios.next()) == Some(i)
}

/// The keyboard to node `to`, or away from the panel. (`Tree::caret` was in the
/// text of the node before, so it starts anew.)
pub(super) fn give(tree: &mut Tree, to: Option<Id>, by_tab: bool) {
    (tree.focus, tree.caret) = (to, (0, 0));
    let Some(id) = to else { return };
    match tree.node(id).map(|n| &n.control) {
        Some(Control::Number { .. }) => edit::enter(tree, id, by_tab),
        Some(Control::Combo { .. }) => combo::enter(tree, id, by_tab),
        _ => {}
    }
}

/// What was typed in the node with the keyboard, taken because it leaves.
fn taken(tree: &mut Tree) -> Option<Change> {
    let id = tree.focus?;
    match tree.node(id)?.control {
        Control::Number { .. } => edit::leave(tree, id),
        Control::Combo { .. } => combo::leave(tree, id),
        _ => None,
    }
}

/// Scroll so that the node with the keyboard is seen whole, with some room.
fn reveal(tree: &mut Tree) {
    let Some(i) = tree.focus.and_then(|id| tree.index(id)).filter(|&i| tree.seen(i)) else { return };
    let (r, view) = (tree.nodes[i].hit, tree.view);
    let room = (r.h / 2).min((view.h - r.h) / 2).max(0);
    let (top, end) = (r.y - room - view.y, r.y + r.h + room - view.y);
    // (Its top, when it doesn't fit.)
    let to = tree.scroll.max(end - view.h).min(top);
    if tree.scroll_to(to) {
        // (Another node is under the pointer now: its next move says which.)
        tree.hot = None;
    }
}

/// Without the `Look`s that another change says too.
fn tidy(mut out: Vec<Change>) -> Vec<Change> {
    if out.iter().any(|c| *c != Change::Look) {
        out.retain(|c| *c != Change::Look);
    } else {
        out.truncate(1);
    }
    out
}
