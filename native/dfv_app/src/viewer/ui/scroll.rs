//! The scrolling column and its bar: item V6 fills this in.

use super::paint::Ink;
use super::style::Style;
use super::{Change, Tree};
use crate::viewer::os::Pointer;
use crate::viewer::render::Rect;

/// Scroll by `pixels` within `area`. True: something moved.
pub fn by(tree: &mut Tree, area: Rect, pixels: i32) -> bool {
    let _ = (tree, area, pixels);
    false
}

/// The pointer at (x, y) while no node is held. None: it isn't on the bar and
/// doesn't hold its handle (`Tree::handle`).
pub fn pointer(tree: &mut Tree, style: &Style, what: Pointer, x: i32, y: i32) -> Option<Change> {
    let _ = (tree, style, what, x, y);
    None
}

/// Draw the bar, in the column's right margin.
pub fn draw(tree: &Tree, ink: &mut Ink) {
    let _ = (tree, ink);
}
