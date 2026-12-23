//! The window is closed while a file is being saved: item V9 fills this in.

use crate::viewer::os::Win;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Close when the file is saved.
    Finish,
    /// Give the save up, then close.
    Stop,
    KeepOpen,
}

/// Ask which.
pub fn ask(win: Win, name: &str) -> Choice {
    let _ = (win, name);
    Choice::KeepOpen
}
