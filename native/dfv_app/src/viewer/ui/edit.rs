//! Fields to type a number in: item V6 fills this in.

use super::{Change, Id, Tree};
use crate::viewer::os::{Key, Mods, Pointer};

/// The pointer at (x, y), on node `id` or with a button held from there. None:
/// it means nothing to the node.
pub fn pointer(tree: &mut Tree, id: Id, what: Pointer, x: i32, y: i32) -> Option<Change> {
    let _ = (tree, id, what, x, y);
    None
}

/// A key while node `id` has the keyboard. None: it means nothing to the node.
/// `clipboard` is asked only for a paste (`Win::clipboard`).
pub fn key(tree: &mut Tree, id: Id, key: Key, mods: Mods, clipboard: &dyn Fn() -> Option<String>) -> Option<Change> {
    let _ = (tree, id, key, mods, clipboard);
    None
}
