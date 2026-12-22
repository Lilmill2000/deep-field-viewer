//! How a file is to be opened, for the kinds that leave a choice: which page
//! of several, the camera's own JPEG of a RAW, the size to draw a picture at
//! that has none of its own (`Store::open_how`).
//!
//! A planner that knows one of these choices asks `asked()` while it plans,
//! on the thread that opens. So the planners keep their one signature, and
//! those that leave no choice don't mention it.

use std::cell::Cell;

use crate::error::Error;

/// How to open a file. The default is what `Store::open` does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct How {
    /// The picture in a file that holds several (a page of a TIFF or a PDF),
    /// counted from 0. A page the file doesn't have is refused.
    pub page: u32,
    /// A camera RAW's own JPEG, not its sensor data (`--raw preview`).
    pub camera_preview: bool,
    /// The size in pixels to draw at, for a picture without pixels of its own
    /// (SVG, PDF); None: the size the file names. Any other reader ignores it.
    pub size: Option<(u32, u32)>,
    /// A picture too big for memory may be held reduced (`Store::open_held`).
    pub held: bool,
}

thread_local! {
    static ASKED: Cell<How> = const { Cell::new(How { page: 0, camera_preview: false, size: None, held: false }) };
}

/// How the file now being planned on this thread is to be opened.
pub(crate) fn asked() -> How {
    ASKED.with(|a| a.get())
}

/// Have `asked()` answer `how`: what it answered before.
#[inline(never)] // (one copy for every `planning`)
fn ask(how: How) -> How {
    ASKED.with(|a| a.replace(how))
}

/// Run `plan` with `asked()` answering `how`.
pub(crate) fn planning<T>(how: How, plan: impl FnOnce() -> T) -> T {
    let was = ask(how);
    let planned = plan();
    ask(was);
    planned
}

/// The refusal of page `page` (from 0) of a file that has `pages`.
pub(crate) fn no_such_page(page: u32, pages: u32) -> Error {
    Error::value(format!("This file has no page {}: it ends with page {pages}.", page as u64 + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asked_answers_only_while_planning() {
        let how = How { page: 2, ..How::default() };
        assert_eq!(asked(), How::default());
        let inside = planning(how, || (asked(), planning(How::default(), asked), asked()));
        assert_eq!(inside, (how, How::default(), how));
        assert_eq!(asked(), How::default());
    }

    #[test]
    fn the_refusal_counts_from_one() {
        assert_eq!(no_such_page(7, 3).reason, "This file has no page 8: it ends with page 3.");
    }
}
