//! macOS around the window: the menu bar, "open with" from Finder, full
//! screen, the folders. Item L3 fills this in.

use super::Dirs;

/// The menu bar, and the delegate that hears of files opened from Finder.
/// Called once, before the window is made.
pub fn start() {}

/// `~/Library/Application Support`, `~/Library/Caches` and the temp folder.
pub fn dirs() -> Option<Dirs> {
    None
}
