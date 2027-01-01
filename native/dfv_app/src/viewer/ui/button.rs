//! Buttons, tick boxes, radios and a group's tick: what is clicked and does
//! something at once.

use super::layout::{box_side, BUTTON_PAD, TICK_GAP, TITLE_PAD};
use super::paint::{ringed, Ink, Look};
use super::style::Role;
use super::{focus, Change, Control, Id, Tree};
use crate::viewer::os::{Key, Mods, Pointer};
use crate::viewer::render::Rect;
use crate::viewer::text::Align;

/// The pointer at (x, y), on node `id` or with a button held from there. None:
/// it means nothing to the node.
pub fn pointer(tree: &mut Tree, id: Id, what: Pointer, x: i32, y: i32) -> Option<Change> {
    match what {
        Pointer::Press | Pointer::DoubleClick => {
            tree.active = Some(id);
            Some(Change::Look)
        }
        // It counts when the button comes up where it went down.
        Pointer::Release if tree.active == Some(id) => {
            tree.let_go();
            if focus::at(tree, x, y) == Some(id) { act(tree, id) } else { Some(Change::Look) }
        }
        _ => None,
    }
}

/// A key while node `id` has the keyboard. None: it means nothing to the node.
/// With `repeat` it is still held: Space and Enter act once and are taken after.
pub fn key(tree: &mut Tree, id: Id, key: Key, mods: Mods, repeat: bool) -> Option<Change> {
    if mods != Mods::default() {
        return None;
    }
    match key {
        Key::Char(' ') | Key::Enter if repeat => Some(Change::Look),
        Key::Char(' ') | Key::Enter => act(tree, id),
        Key::Left | Key::Up => next_radio(tree, id, true),
        Key::Right | Key::Down => next_radio(tree, id, false),
        _ => None,
    }
}

/// It is clicked.
pub(super) fn act(tree: &mut Tree, id: Id) -> Option<Change> {
    let i = tree.index(id)?;
    match &mut tree.nodes[i].control {
        Control::Button => Some(Change::Pressed(id)),
        Control::Tick { on } | Control::Group { on: Some(on) } => {
            *on = !*on;
            Some(Change::Ticked(id, *on))
        }
        Control::Radio { on: true } => Some(Change::Look),
        Control::Radio { on: false } => {
            for k in radios(tree, i) {
                tree.nodes[k].control = Control::Radio { on: k == i };
            }
            Some(Change::Ticked(id, true))
        }
        _ => None,
    }
}

/// The radios that node `i`, a radio, is one of.
pub fn radios(tree: &Tree, i: usize) -> std::ops::Range<usize> {
    let same = |k: &usize| {
        matches!(tree.nodes[*k].control, Control::Radio { .. }) && tree.group_of(*k) == tree.group_of(i)
    };
    let before = (0..i).rev().take_while(same).count();
    let after = (i + 1..tree.nodes.len()).take_while(same).count();
    i - before..i + after + 1
}

/// The arrow keys: the radio before or after, from the last to the first too,
/// gets the keyboard and is on.
fn next_radio(tree: &mut Tree, id: Id, back: bool) -> Option<Change> {
    let i = tree.index(id)?;
    if !matches!(tree.nodes[i].control, Control::Radio { .. }) {
        return None;
    }
    let all = radios(tree, i);
    let (n, at) = (all.len(), i - all.start);
    let to = (1..n).map(|k| all.start + (at + if back { n - k } else { k }) % n).find(|&k| tree.usable(k));
    let id = tree.nodes[to.unwrap_or(i)].id;
    focus::give(tree, Some(id), false);
    act(tree, id)
}

/// Draw node `i` in `r`, where it is on the screen now; of a group, its title.
pub fn draw(tree: &Tree, i: usize, r: Rect, look: Look, ink: &mut Ink) {
    let n = &tree.nodes[i];
    match n.control {
        Control::Button => {
            let face = if look.on { look.face(ink.style, Role::Button) } else { ink.colour(Role::Window) };
            ink.fill(r, face);
            ink.edge(r, look);
            let pad = ink.px(BUTTON_PAD);
            let room = Rect { x: r.x + pad, w: r.w - 2 * pad, ..r };
            let align = if ink.letters.width(&n.words) > room.w { Align::Left } else { Align::Centre };
            ink.words(room, &n.words, look.words(n.role), align);
        }
        Control::Tick { on } | Control::Group { on: Some(on) } => ticked(r, &n.words, n.role, on, false, look, ink),
        Control::Radio { on } => ticked(r, &n.words, n.role, on, true, look, ink),
        _ => {}
    }
}

/// A box with its mark, or a `round` one with its dot, and the words behind it.
fn ticked(r: Rect, words: &str, role: Role, on: bool, round: bool, look: Look, ink: &mut Ink) {
    let side = box_side(ink.style, &*ink.letters);
    let pad = ink.px(TITLE_PAD);
    // (Beside the first line.)
    let b = Rect { x: r.x, y: r.y + (ink.letters.height() + 2 * pad - side) / 2, w: side, h: side };
    let style = ink.style;
    let fill = match (look.on, on) {
        (false, _) => style.colour(Role::Window),
        (true, true) if look.held => style.held(Role::Highlight),
        (true, true) => style.colour(Role::Highlight),
        (true, false) => look.face(style, Role::Field),
    };
    let line = match (look.on, look.hot, on) {
        (false, ..) => style.colour(Role::Frame),
        (true, true, _) => style.colour(Role::Text),
        (true, false, true) => fill,
        (true, false, false) => style.outline(),
    };
    let mark = style.colour(look.words(Role::Picked));
    let (s, thin) = (side as f64, ink.style.line() as f64);
    if round {
        ink.disc(b, s / 2.0, line);
        ink.disc(b, s / 2.0 - thin, fill);
        if on {
            ink.disc(b, s * 0.2, mark);
        }
    } else {
        ink.fill(b, line);
        let t = ink.style.line();
        ink.fill(Rect { x: b.x + t, y: b.y + t, w: b.w - 2 * t, h: b.h - 2 * t }, fill);
        if on {
            let points = [(0.24 * s, 0.52 * s), (0.43 * s, 0.71 * s), (0.77 * s, 0.31 * s)];
            ink.stroke(b, &points, s * 0.13, mark);
        }
    }
    let gap = side + ink.px(TICK_GAP);
    ink.lines(Rect { x: r.x + gap, y: r.y + pad, w: r.w - gap, ..r }, words, look.words(role));
    if look.focus {
        ink.frame(ringed(r, ink.style), ink.style.line(), ink.colour(Role::Highlight));
    }
}
