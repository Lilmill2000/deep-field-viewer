//! Sliders: item V6 fills this in.

use super::paint::{Ink, Look};
use super::style::Style;
use super::{Change, Id, Letters, Tree};
use crate::viewer::os::{Key, Mods, Pointer};
use crate::viewer::render::Rect;

/// The pointer at (x, y), on node `id` or with a button held from there. None:
/// it means nothing to the node.
pub fn pointer(tree: &mut Tree, id: Id, style: &Style, letters: &dyn Letters, what: Pointer, x: i32, y: i32) -> Option<Change> {
    let _ = (tree, id, style, letters, what, x, y);
    None
}

/// A key while node `id` has the keyboard. None: it means nothing to the node.
pub fn key(tree: &mut Tree, id: Id, key: Key, mods: Mods) -> Option<Change> {
    let _ = (tree, id, key, mods);
    None
}

/// The wheel turned over node `id`, or anywhere while it is the active one:
/// 120 for a notch, away from the user. None: the column scrolls instead.
pub fn wheel(tree: &mut Tree, id: Id, delta: i32) -> Option<Change> {
    let _ = (tree, id, delta);
    None
}

/// Draw node `i` in `r`, where it is on the screen now.
pub fn draw(tree: &Tree, i: usize, r: Rect, look: Look, ink: &mut Ink) {
    let _ = (tree, i, r, look, ink);
}
