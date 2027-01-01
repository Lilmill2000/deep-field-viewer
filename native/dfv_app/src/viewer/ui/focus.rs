//! Which node an event is for, and the keyboard's way through the nodes.
//!
//! `pointer`, `wheel`, `key`, `again`, `leave` and `cancel` are what a panel hands
//! its events to, with the style and the letters the tree was placed with. The
//! answer is what they changed, in order (a click can take a number typed
//! elsewhere and press something); empty: nothing, and a key is still free for
//! the viewer. `asked` is what a screen reader wants done.

use super::access::Asked;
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

/// A node that was switched off, hidden or changed while it was held or its list
/// was open lets go, and a list closes when its node no longer has the keyboard:
/// else it would be open again when the node is back.
pub(super) fn let_go_lost(tree: &mut Tree) {
    let held = tree.active.is_none_or(|id| usable(tree, id));
    if !held || tree.list.is_some() && (tree.open().is_none() || tree.focus != tree.active) {
        tree.let_go();
    }
}

/// The pointer did `what` at (x, y), wherever that is.
pub fn pointer(tree: &mut Tree, style: &Style, letters: &dyn Letters, what: Pointer, x: i32, y: i32) -> Vec<Change> {
    let under = at(tree, x, y);
    let before = std::mem::replace(&mut tree.hot, under);
    let_go_lost(tree);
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
            Some(Control::Field { .. } | Control::Number { .. }) => edit::pointer(tree, id, style, letters, what, x, y),
            Some(Control::Slider { .. }) => slider::pointer(tree, id, style, what, x),
            _ => button::pointer(tree, id, what, x, y),
        };
        out.extend(change);
        // (Also when the node is of another kind since the button went down.)
        if what == Pointer::Release && tree.active.is_some() && tree.open().is_none() {
            tree.let_go();
            out.push(Change::Look);
        }
        edit::follow(tree, style, letters);
    }
    let lights = |id: Option<Id>| id.is_some_and(|id| usable(tree, id));
    if before != under && (lights(before) || lights(under)) {
        out.push(Change::Look);
    }
    tidy(out)
}

/// The button is still held, the pointer at (x, y): a number's arrow steps on, and
/// a bar or a slider held beside its handle goes on towards the pointer. For a
/// timer while `Tree::part` is `Arrow` or `Beside`; Qt's comes after 500 ms, then
/// each 150 ms for an arrow and 50 ms for the others.
pub fn again(tree: &mut Tree, style: &Style, letters: &dyn Letters, x: i32, y: i32) -> Vec<Change> {
    let_go_lost(tree);
    let change = match tree.active {
        None => scroll::again(tree, style, y),
        Some(id) => match tree.node(id).map(|n| &n.control) {
            Some(Control::Combo { .. }) => combo::again(tree, id, style, letters, y),
            Some(Control::Number { .. }) => edit::again(tree, id, style, x, y),
            Some(Control::Slider { .. }) => slider::again(tree, id, style, x),
            _ => None,
        },
    };
    change.into_iter().collect()
}

/// The wheel turned at (x, y), `delta` 120 for a notch away from the user. Over a
/// drop-down or a number it also brings the keyboard, as in 1.1.0.
pub fn wheel(tree: &mut Tree, style: &Style, x: i32, y: i32, delta: i32) -> Vec<Change> {
    let_go_lost(tree);
    let mut out = Vec::new();
    if let Some(id) = tree.active.or(at(tree, x, y)).filter(|&id| usable(tree, id)) {
        let control = tree.node(id).map(|n| &n.control);
        if tree.focus != Some(id) && matches!(control, Some(Control::Combo { .. } | Control::Number { .. })) {
            out.extend(taken(tree));
            give(tree, Some(id), false);
            out.push(Change::Look);
        }
        let change = match tree.node(id).map(|n| &n.control) {
            Some(Control::Combo { .. }) => combo::wheel(tree, id, delta),
            Some(Control::Number { .. }) => edit::wheel(tree, id, delta),
            Some(Control::Slider { .. }) => slider::wheel(tree, id, delta),
            _ => None,
        };
        if change.is_some() {
            out.extend(change);
            return tidy(out);
        }
    }
    if !inside(tree.view, x, y) {
        return Vec::new();
    }
    // Three lines a notch.
    let pixels = (delta as i64 * style.px(60.0) as i64 / 120) as i32;
    if !tree.scroll_to(tree.scroll.saturating_sub(pixels)) {
        return Vec::new();
    }
    tree.hot = at(tree, x, y);
    vec![Change::Look]
}

/// A key came down, or with `repeat` it is still held and the system sends it
/// again. `clipboard` is asked only for a paste. (Ctrl+C and Ctrl+X are left to
/// the viewer: `edit::selected`.)
pub fn key(tree: &mut Tree, style: &Style, letters: &dyn Letters, key: Key, mods: Mods, repeat: bool, clipboard: &dyn Fn() -> Option<String>) -> Vec<Change> {
    let_go_lost(tree);
    let mut out = Vec::new();
    if key == Key::Tab && !mods.ctrl {
        out.extend(taken(tree));
        if step(tree, mods.shift) {
            out.push(Change::Look);
            edit::follow(tree, style, letters);
        }
        return tidy(out);
    }
    let Some(id) = tree.focus.filter(|&id| usable(tree, id)) else { return out };
    out.extend(match tree.node(id).map(|n| &n.control) {
        Some(Control::Combo { .. }) => combo::key(tree, id, key, mods, repeat, clipboard),
        Some(Control::Field { .. } | Control::Number { .. }) => edit::key(tree, id, key, mods, clipboard),
        Some(Control::Slider { .. }) => slider::key(tree, id, key, mods),
        _ => button::key(tree, id, key, mods, repeat),
    });
    if !out.is_empty() {
        reveal(tree);
        edit::follow(tree, style, letters);
    }
    out
}

/// A screen reader wants `what` done with node `id`. It gets the keyboard, as with a
/// click, and what was typed elsewhere counts first. A node that is off does nothing.
pub fn asked(tree: &mut Tree, style: &Style, letters: &dyn Letters, id: Id, what: Asked) -> Vec<Change> {
    let_go_lost(tree);
    if what == Asked::Show {
        let (i, before) = (tree.index(id).filter(|&i| tree.seen(i)), tree.scroll);
        i.into_iter().for_each(|i| bring(tree, i));
        return if tree.scroll == before { Vec::new() } else { vec![Change::Look] };
    }
    let Some(i) = tree.index(id).filter(|_| usable(tree, id)) else { return Vec::new() };
    let mut out = Vec::new();
    if tree.focus != Some(id) {
        out.extend(taken(tree));
        give(tree, Some(id), true);
        out.push(Change::Look);
    }
    let is_open = tree.open() == Some(i);
    // (Looked at before: what was typed elsewhere can't change of what kind it is.)
    let control = tree.nodes[i].control.clone();
    match (&control, what) {
        (Control::Combo { .. }, Asked::Press | Asked::Open(_)) => {
            let to = if let Asked::Open(to) = what { to } else { !is_open };
            if to && !is_open {
                out.extend(combo::open(tree, i, None));
            } else if !to && is_open {
                tree.let_go();
                out.push(Change::Look);
            }
        }
        (Control::Combo { .. }, Asked::Choose(k)) => {
            tree.let_go();
            out.push(Change::Look);
            out.extend(combo::choose(tree, i, k));
        }
        (Control::Combo { items, typed, .. }, Asked::Text(words)) => {
            let same = |item: &String| item.trim().eq_ignore_ascii_case(words.words().trim());
            tree.let_go();
            match items.iter().position(same) {
                Some(k) => out.extend(combo::choose(tree, i, k)),
                None if *typed => out.extend(edit::set(tree, id, words.words())),
                None => {}
            }
        }
        (Control::Field { .. } | Control::Number { .. }, Asked::Text(words)) => out.extend(edit::set(tree, id, words.words())),
        (Control::Number { decimals, min, max, .. }, Asked::Number(to)) if to.is_finite() => {
            out.extend(edit::set(tree, id, &edit::shown(to.max(*min).min(*max), *decimals)));
        }
        (Control::Slider { .. }, Asked::Number(to)) if to.is_finite() => out.extend(slider::set(tree, id, to.round() as i64)),
        (Control::Slider { .. }, Asked::Text(words)) => {
            let to = words.words().trim().parse::<f64>().ok().filter(|to| to.is_finite());
            out.extend(to.and_then(|to| slider::set(tree, id, to.round() as i64)));
        }
        (Control::Button | Control::Tick { .. } | Control::Radio { .. } | Control::Group { .. }, Asked::Press) => out.extend(button::act(tree, id)),
        _ => {}
    }
    reveal(tree);
    edit::follow(tree, style, letters);
    tidy(out)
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
    let list = tree.open().is_some();
    if tree.part.is_none() && (list || tree.active.is_none()) {
        return Vec::new();
    }
    if list {
        tree.part = None;
    } else {
        tree.let_go();
        tree.hot = None;
    }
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

/// The keyboard to node `to`, or away from the panel. (`Tree::caret` and what
/// belongs to it was about the text of the node before, so it starts anew.)
pub(super) fn give(tree: &mut Tree, to: Option<Id>, by_tab: bool) {
    (tree.focus, tree.caret, tree.typed, tree.slid, tree.turned) = (to, (0, 0), false, 0, 0);
    tree.word = Default::default();
    let_go_lost(tree);
    let Some(id) = to else { return };
    match tree.node(id).map(|n| &n.control) {
        Some(Control::Field { .. } | Control::Number { .. }) => edit::enter(tree, id, by_tab),
        Some(Control::Combo { .. }) => combo::enter(tree, id, by_tab),
        _ => {}
    }
}

/// What was typed in the node with the keyboard, taken because it leaves.
fn taken(tree: &mut Tree) -> Option<Change> {
    let id = tree.focus?;
    match tree.node(id)?.control {
        Control::Field { .. } | Control::Number { .. } => edit::leave(tree, id),
        Control::Combo { .. } => combo::leave(tree, id),
        _ => None,
    }
}

/// Scroll so that the node with the keyboard is seen whole, with some room.
fn reveal(tree: &mut Tree) {
    let i = tree.focus.and_then(|id| tree.index(id)).filter(|&i| tree.seen(i));
    i.into_iter().for_each(|i| bring(tree, i));
}

fn bring(tree: &mut Tree, i: usize) {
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
