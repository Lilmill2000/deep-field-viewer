//! The scrolling column and its bar: item V6 fills this in.

use super::Tree;
use crate::viewer::render::Rect;

/// Scroll by `pixels` within `area`. True: something moved.
pub fn by(tree: &mut Tree, area: Rect, pixels: i32) -> bool {
    let _ = (tree, area, pixels);
    false
}
