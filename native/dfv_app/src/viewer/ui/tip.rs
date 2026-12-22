//! The words that come up when the pointer rests on a control: item V6 fills
//! this in.

use super::style::Style;
use super::{Id, Letters, Tree};
use crate::viewer::render::{BackBuffer, Rect};

/// Draw node `id`'s tip below it, or above when there is no room in `area`.
pub fn draw(tree: &Tree, id: Id, area: Rect, style: &Style, letters: &mut dyn Letters, buf: &mut BackBuffer) {
    let _ = (tree, id, area, style, letters, buf);
}
