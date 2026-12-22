//! The panel's controls for screen readers on macOS, from the same tree as on
//! Windows (`ui::access`): item R7b fills this in.

use super::Win;
use crate::viewer::ui::Tree;

/// Tell a screen reader, if one listens, what the panel shows now.
pub fn update(win: Win, tree: &Tree) {
    let _ = (win, tree);
}
