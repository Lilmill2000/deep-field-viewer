//! A window that isn't there: it writes down what it is asked, and the tests post
//! events to the viewer and look at its back buffer. Item V1b fills this in.
//! Linux and macOS compile with it until L1.

use std::path::Path;

use super::{Answer, Ask, Cursor, Dirs, Msg};
use crate::viewer::render::Rect;

/// The viewer's window: a number that any thread may keep and post to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win(pub isize);

impl Win {
    /// Have `msg` handled on the window's thread, after what is waiting there.
    pub fn post(self, msg: Msg) {
        let _ = msg;
    }

    /// Draw this part of the client area again; None: all of it.
    pub fn invalidate(self, part: Option<Rect>) {
        let _ = part;
    }

    /// The client area's width and height in pixels.
    pub fn client(self) -> (i32, i32) {
        (0, 0)
    }

    /// 96 for a screen at 100%.
    pub fn dpi(self) -> u32 {
        96
    }

    /// Have the viewer's `on_timer(id)` called every `ms` milliseconds.
    pub fn timer(self, id: usize, ms: u32) {
        let _ = (id, ms);
    }

    pub fn stop_timer(self, id: usize) {
        let _ = id;
    }

    pub fn cursor(self, shape: Cursor) {
        let _ = shape;
    }

    /// Hear of the pointer outside the window too, while a button is held.
    pub fn capture(self, on: bool) {
        let _ = on;
    }

    /// The text in the clipboard.
    pub fn clipboard(self) -> Option<String> {
        None
    }

    pub fn title(self, text: &str) {
        let _ = text;
    }

    /// To the front, with the keyboard.
    pub fn front(self) {}

    pub fn full_screen(self, on: bool) {
        let _ = on;
    }

    /// As the window's own close button.
    pub fn close(self) {}
}

/// A folder of the test's own.
pub fn dirs() -> Option<Dirs> {
    None
}

/// The answer the test has put ready for this question.
pub fn ask(win: Win, question: &Ask) -> Answer {
    let _ = (win, question);
    Answer::Cancelled
}

pub fn reveal(path: &Path) -> bool {
    let _ = path;
    false
}

pub fn open_with_default(path: &Path) -> bool {
    let _ = path;
    false
}
