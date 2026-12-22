//! The dialogs on Linux (the desktop portal) and macOS, through rfd: item L4
//! fills this in.

use super::{Answer, Ask, Win};

/// Ask over the window `win` and wait for the answer.
pub fn ask(win: Win, question: &Ask) -> Answer {
    let _ = (win, question);
    Answer::Cancelled
}
