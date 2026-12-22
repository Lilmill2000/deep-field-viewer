//! Fields to type a number in: item V6 fills this in.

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
/// `clipboard` is asked only for a paste (`Win::clipboard`).
pub fn key(tree: &mut Tree, id: Id, key: Key, mods: Mods, clipboard: &dyn Fn() -> Option<String>) -> Option<Change> {
    let _ = (tree, id, key, mods, clipboard);
    None
}

/// The wheel turned over node `id`, or anywhere while it is the active one:
/// 120 for a notch, away from the user. None: the column scrolls instead.
pub fn wheel(tree: &mut Tree, id: Id, delta: i32) -> Option<Change> {
    let _ = (tree, id, delta);
    None
}

/// Node `id` got the keyboard, with `by_tab` from the Tab key (1.1.0's fields
/// select all of their number then) and not from a press, which `pointer` hears
/// of next. The caret is at 0, nothing selected.
pub fn enter(tree: &mut Tree, id: Id, by_tab: bool) {
    let _ = (tree, id, by_tab);
}

/// The keyboard leaves node `id`: what was typed there is taken now.
pub fn leave(tree: &mut Tree, id: Id) -> Option<Change> {
    let _ = (tree, id);
    None
}

/// Draw node `i` in `r`, where it is on the screen now.
pub fn draw(tree: &Tree, i: usize, r: Rect, look: Look, ink: &mut Ink) {
    let _ = (tree, i, r, look, ink);
}
