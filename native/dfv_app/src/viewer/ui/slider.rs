//! Sliders. As Qt's: beside the handle a click goes ten steps towards it, a
//! notch of the wheel is three.

use super::paint::{ringed, Ink, Look};
use super::style::{Role, Style};
use super::{Change, Control, Id, Part, Tree};
use crate::viewer::os::{Key, Mods, Pointer};
use crate::viewer::render::Rect;

/// The handle's width, and the height of the line it goes along.
const HANDLE: f64 = 16.0;
const LINE: f64 = 4.0;
const PAGE: i64 = 10;
const NOTCH: i32 = 3;

/// Node `id`'s value and its limits, if it is a slider.
fn value(tree: &Tree, id: Id) -> Option<(i64, i64, i64)> {
    match tree.node(id)?.control {
        Control::Slider { value, min, max } => Some((value as i64, min as i64, max as i64)),
        _ => None,
    }
}

/// `to`, or the limit before it.
pub(super) fn set(tree: &mut Tree, id: Id, to: i64) -> Option<Change> {
    let Control::Slider { value, min, max } = &mut tree.node_mut(id)?.control else { return None };
    let to = to.min(*max as i64).max(*min as i64) as i32;
    Some(if std::mem::replace(value, to) == to { Change::Look } else { Change::Slid(id, to) })
}

/// Where the handle of a slider at `r` is.
fn handle(r: Rect, (value, min, max): (i64, i64, i64), style: &Style) -> Rect {
    let w = style.px(HANDLE).min(r.w).max(0);
    let (way, all) = ((r.w - w) as i64, (max - min).max(1));
    Rect { x: r.x + ((way * (value - min).clamp(0, all) + all / 2) / all) as i32, w, ..r }
}

/// The pointer at (x, y), on node `id` or with a button held from there. None:
/// it means nothing to the node.
pub fn pointer(tree: &mut Tree, id: Id, style: &Style, what: Pointer, x: i32) -> Option<Change> {
    let r = tree.scrolled(tree.node(id)?.rect);
    let now = value(tree, id)?;
    let h = handle(r, now, style);
    match what {
        Pointer::Press | Pointer::DoubleClick => {
            let on = x >= h.x && x < h.x + h.w;
            (tree.active, tree.part) = (Some(id), Some(if on { Part::Handle(x - h.x) } else { Part::Beside }));
            again(tree, id, style, x).or(Some(Change::Look))
        }
        Pointer::Move if tree.active == Some(id) => {
            let Some(Part::Handle(behind)) = tree.part else { return None };
            let (way, all) = ((r.w - h.w).max(1) as i64, (now.2 - now.1).max(0));
            let to = (x as i64 - behind as i64 - r.x as i64).clamp(0, way);
            set(tree, id, now.1 + (to * all + way / 2) / way)
        }
        Pointer::Release if tree.active == Some(id) => {
            tree.let_go();
            Some(Change::Look)
        }
        _ => None,
    }
}

/// It is still held beside its handle: a page on towards x. None: it is there.
pub fn again(tree: &mut Tree, id: Id, style: &Style, x: i32) -> Option<Change> {
    let now = value(tree, id).filter(|_| tree.part == Some(Part::Beside))?;
    let h = handle(tree.scrolled(tree.node(id)?.rect), now, style);
    match (x < h.x, x >= h.x + h.w) {
        (true, _) => set(tree, id, now.0 - PAGE),
        (_, true) => set(tree, id, now.0 + PAGE),
        _ => None,
    }
}

/// A key while node `id` has the keyboard. None: it means nothing to the node.
pub fn key(tree: &mut Tree, id: Id, key: Key, mods: Mods) -> Option<Change> {
    let (now, min, max) = value(tree, id).filter(|_| !mods.ctrl)?;
    let to = match key {
        Key::Left | Key::Down => now - 1,
        Key::Right | Key::Up => now + 1,
        Key::PageDown => now - PAGE,
        Key::PageUp => now + PAGE,
        Key::Home => min,
        Key::End => max,
        _ => return None,
    };
    set(tree, id, to)
}

/// The wheel turned over node `id`, or anywhere while it is the active one:
/// 120 for a notch, away from the user. None: the column scrolls instead.
pub fn wheel(tree: &mut Tree, id: Id, delta: i32) -> Option<Change> {
    let steps = tree.turn(delta, 120 / NOTCH);
    set(tree, id, value(tree, id)?.0 + steps as i64)
}

/// Draw node `i` in `r`, where it is on the screen now.
pub fn draw(tree: &Tree, i: usize, r: Rect, look: Look, ink: &mut Ink) {
    let Control::Slider { value, min, max } = tree.nodes[i].control else { return };
    let h = handle(r, (value as i64, min as i64, max as i64), ink.style);
    let high = ink.px(LINE).max(1);
    let line = Rect { y: r.y + (r.h - high) / 2, h: high, ..r };
    let mid = h.x + h.w / 2 - r.x;
    let (window, frame) = (ink.colour(Role::Window), ink.colour(Role::Frame));
    ink.fill(line, frame);
    if look.on {
        ink.fill(Rect { w: mid, ..line }, ink.colour(Role::Highlight));
    }
    let held = look.held && tree.part != Some(Part::Beside);
    let face = if look.on { Look { held, ..look }.face(ink.style, Role::Button) } else { window };
    let edge = if !look.on { frame } else if look.hot { ink.colour(Role::Text) } else { ink.style.outline() };
    let radius = h.w.min(h.h) as f64 / 2.0;
    ink.disc(h, radius, edge);
    ink.disc(h, radius - ink.style.line() as f64, face);
    if look.focus {
        ink.frame(ringed(r, ink.style), ink.style.line(), ink.colour(Role::Highlight));
    }
}
