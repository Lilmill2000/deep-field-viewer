//! The questions the viewer asks in a dialog of the system. They are asked
//! outside any handler, with nothing of the viewer borrowed, as a dialog runs
//! the window's messages itself. Item V2 fills in Windows' `ask` (from
//! `input.rs` and the message boxes of today); L4 has the others in `dialogs`.

use std::path::PathBuf;

/// One line of a file dialog's list of types: its words and its patterns ("*.png").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    pub label: String,
    pub patterns: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Buttons {
    Ok,
    YesNo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Which file to open, starting in `folder`.
    Open { title: String, folder: PathBuf, filters: Vec<Filter> },
    /// Where to save: `start` is the folder and the name offered, `chosen` the
    /// filter picked at first. It asks by itself before a file is replaced.
    Save { title: String, start: PathBuf, filters: Vec<Filter>, chosen: usize },
    /// A message box; `error`: with the sign of an error.
    Message { title: String, text: String, buttons: Buttons, error: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The file, and for `Save` the filter picked in the end.
    File { path: PathBuf, filter: usize },
    Yes,
    No,
    /// Closed without an answer, or the dialog couldn't be shown. ("OK" too:
    /// there is nothing to decide.)
    Cancelled,
}

/// Ask over the window `win` and wait for the answer.
#[cfg(windows)]
pub fn ask(win: super::Win, question: &Ask) -> Answer {
    let _ = (win, question);
    Answer::Cancelled
}
