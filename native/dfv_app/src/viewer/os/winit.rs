//! The window on Linux and macOS, on winit: item L1 fills this in, with a
//! `Win` of its own. Until then the null window's stands in.

use std::path::PathBuf;

#[cfg(not(test))]
pub use super::null::Win;

/// The viewer from its start to its end, with the file named if one was: the
/// exit code. (On Windows that is `win32::run`.)
pub fn run(path: Option<PathBuf>) -> i32 {
    let _ = path;
    crate::EXIT_NOT_YET
}
