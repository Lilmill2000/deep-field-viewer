//! Drawing the controls, and the system's font as `Letters`: item V5 fills
//! this in.

use super::style::Style;
use super::{Letters, Tree};
use crate::viewer::render::{BackBuffer, Rect};

/// Draw the tree where `layout::place` put it; nothing outside `area`.
pub fn draw(tree: &Tree, area: Rect, style: &Style, letters: &mut dyn Letters, buf: &mut BackBuffer) {
    let _ = (tree, area, style, letters, buf);
}
