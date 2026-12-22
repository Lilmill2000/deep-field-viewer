//! Which node an event is for: item V5 fills this in.

use super::{Id, Tree};

/// The node at a point of the client area.
pub fn at(tree: &Tree, x: i32, y: i32) -> Option<Id> {
    let _ = (tree, x, y);
    None
}

/// The keyboard to the next node that can take it, or with `back` to the one
/// before, scrolled into view.
pub fn step(tree: &mut Tree, back: bool) {
    let _ = (tree, back);
}
