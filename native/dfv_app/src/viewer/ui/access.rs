//! The controls for Windows' screen readers, loaded only when one asks: item
//! R7 fills this in.

use super::Tree;
use crate::viewer::os::Win;

/// Tell a screen reader, if one listens, what the panel shows now.
pub fn update(win: Win, tree: &Tree) {
    let _ = (win, tree);
}
