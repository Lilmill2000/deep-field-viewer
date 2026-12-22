//! Where the controls go: item V5 fills this in.

use super::style::Style;
use super::{Letters, Tree};
use crate::viewer::render::Rect;

/// Give every node its rectangle in a column as wide as `area`, and the tree
/// its height.
pub fn place(tree: &mut Tree, area: Rect, style: &Style, letters: &dyn Letters) {
    let _ = (tree, area, style, letters);
}
