//! The window on Linux and macOS, on winit: item L1 fills this in, with a
//! `Win` and a `Paint` of its own. Until then the null window's stand in.
//! What `win32::run` and its window procedure do with `app_start` and
//! `app_events` is done here with the same calls.

use std::path::PathBuf;

#[cfg(not(test))]
pub use super::null::{come_first, loaded_modules, preload, Paint, Win};

/// The viewer from its start to its end, with the file named if one was: the
/// exit code. (On Windows that is `win32::run`.)
pub fn run(path: Option<PathBuf>) -> i32 {
    let _ = path;
    crate::tell("The window isn't built for this system yet; the commands work (see --help).");
    crate::EXIT_NO_WINDOW
}
