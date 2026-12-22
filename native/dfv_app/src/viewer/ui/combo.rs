//! Drop-down lists, with their open list: item V6 fills this in.

use super::{Change, Id, Tree};
use crate::viewer::os::{Key, Mods, Pointer};

/// The pointer at (x, y), on node `id` or with a button held from there. None:
/// it means nothing to the node.
pub fn pointer(tree: &mut Tree, id: Id, what: Pointer, x: i32, y: i32) -> Option<Change> {
    let _ = (tree, id, what, x, y);
    None
}

/// A key while node `id` has the keyboard. None: it means nothing to the node.
pub fn key(tree: &mut Tree, id: Id, key: Key, mods: Mods) -> Option<Change> {
    let _ = (tree, id, key, mods);
    None
}
