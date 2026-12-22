//! Linux's start-up and folders: item L1 fills this in.

use super::Dirs;

/// What has to be done before the window is made.
pub fn start() {}

/// The XDG folders (`XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, or theirs in the home folder).
pub fn dirs() -> Option<Dirs> {
    None
}
