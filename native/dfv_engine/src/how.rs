//! How a file is to be opened, for the kinds that leave a choice: which page
//! of several, the camera's own JPEG of a RAW, the size to draw a picture at
//! that has none of its own (`Store::open_how`).
//!
//! A planner that knows one of these choices asks `asked()` while it plans,
//! on the thread that opens. So the planners keep their one signature, and
//! those that leave no choice don't mention it.
//!
//! Some files have to be decoded to be opened. One of many (`dfv_app convert`
//! of a folder) wants to know what that takes before it is taken: a look
//! (`Store::look`) goes as far as a reader's own check for room and ends there,
//! in `decodes`.

use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex, PoisonError};

use crate::error::Error;
use crate::fit::Want;
use crate::sizeless::Room;

/// How to open a file. The default is what `Store::open` does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct How {
    /// The picture in a file that holds several (a page of a TIFF or a PDF),
    /// counted from 0. A page the file doesn't have is refused.
    pub page: u32,
    /// Where that page lies in a TIFF, for who has looked (`export::pages::places`):
    /// in a file of a thousand each would be looked for anew. 0: not known.
    pub at: u64,
    /// A camera RAW's own JPEG, not its sensor data (`--raw preview`).
    pub camera_preview: bool,
    /// The size in pixels to draw at, for a picture without pixels of its own
    /// (SVG, PDF); None: the size the file names. Any other reader ignores it.
    pub size: Option<(u32, u32)>,
    /// The part of a drawing (SVG) that `size` is for, and all there is of it
    /// then: left, top, width and height in pixels of its own size
    /// (`sizeless::to_save`). Any other reader ignores it.
    pub part: Option<[f64; 4]>,
    /// A picture too big for memory may be held reduced (`Store::open_held`).
    pub held: bool,
    /// Only what the file says of itself is wanted, not its pixels (`Store::facts`).
    pub facts: bool,
    /// The CPUs there are for this picture while others are converted beside it,
    /// 1 or more; 0: it has them all. For a reader that has another way to read a
    /// file with few of them (JPEG XR).
    pub cpus: usize,
    /// A smaller picture will do, from which this can be made (ENGINE_DESIGN 6.2);
    /// None: all of it. Only for who then makes just that of it, as `Header::request`
    /// says: not for one that is cut out or turned by an angle afterwards.
    pub enough: Option<Want>,
}

thread_local! {
    static ASKED: Cell<How> =
        const { Cell::new(How { page: 0, at: 0, camera_preview: false, size: None, part: None, held: false, facts: false, cpus: 0, enough: None }) };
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

thread_local! {
    static ROOM: RefCell<Option<Room>> = const { RefCell::new(None) };
}

/// The room on the screen that the picture now being planned on this thread is
/// opened for (`Store::open_shown`); None: it isn't.
pub(crate) fn room() -> Option<Room> {
    ROOM.with(|r| r.borrow().clone())
}

/// Run `open` with `room()` answering `room`.
pub(crate) fn shown_in<T>(room: Room, open: impl FnOnce() -> T) -> T {
    /// (Taken back though `open` panics.)
    struct Was(Option<Room>);
    impl Drop for Was {
        fn drop(&mut self) {
            ROOM.with(|r| r.replace(self.0.take()));
        }
    }
    let _was = Was(ROOM.with(|r| r.replace(Some(room))));
    open()
}

/// What opening a file takes that has to be decoded for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Decodes {
    /// The size that it is read at.
    pub width: u32,
    pub height: u32,
    /// The upright size in the file, if that is larger (`Header::full`).
    pub full: Option<(u32, u32)>,
    /// The bytes held at the peak of the open or the load, the frame that the
    /// pixels go to counted in. Rather more than less.
    pub bytes: u64,
    /// What each task of the load takes besides (`Plan`'s `scratch`), and how
    /// many tasks there are.
    pub scratch: u64,
    pub tasks: u32,
    /// Whether that keeps several threads busy.
    pub spreads: bool,
}

/// Where a look puts down what it finds; None: this is no look.
pub(crate) type Looking = Option<Arc<Mutex<Option<Decodes>>>>;

thread_local! {
    static LOOKING: RefCell<Looking> = const { RefCell::new(None) };
}

/// The look on this thread, for a thread that goes on with it.
pub(crate) fn looking() -> Looking {
    LOOKING.with(|l| l.borrow().clone())
}

/// Run `work` as part of the look `looking`.
pub(crate) fn go_on<T>(looking: Looking, work: impl FnOnce() -> T) -> T {
    /// (Put back though `work` panics.)
    struct Was(Looking);
    impl Drop for Was {
        fn drop(&mut self) {
            LOOKING.with(|l| l.replace(self.0.take()));
        }
    }
    let _was = Was(LOOKING.with(|l| l.replace(looking)));
    work()
}

/// Run `open`; also what it found out, if it had to decode the file and so
/// was stopped before that (its own answer means nothing then).
pub(crate) fn look<T>(open: impl FnOnce() -> T) -> (T, Option<Decodes>) {
    let found = Arc::new(Mutex::new(None));
    let opened = go_on(Some(found.clone()), open);
    let found = *found.lock().unwrap_or_else(PoisonError::into_inner);
    (opened, found)
}

/// To be called by a reader before it takes the memory to decode a file that
/// is only being opened. A look ends here.
pub(crate) fn decodes(width: usize, height: usize, bytes: u128, scratch: u128, spreads: bool) -> Result<(), Error> {
    let side = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    // (At least the pixels as read, 3 bytes each, and the frame.)
    let bytes = long(bytes.max(width as u128 * height as u128 * 6));
    let (width, height) = (side(width), side(height));
    takes(Decodes { width, height, full: None, bytes, scratch: long(scratch), tasks: height.div_ceil(crate::BAND), spreads })
}

/// `decodes` by a reader that goes through some of the pixels to open a file,
/// and reads the picture at the load.
pub(crate) fn takes(d: Decodes) -> Result<(), Error> {
    let Some(found) = looking() else {
        // (It goes through the file now.)
        crate::mapped::Reading::take_in(&std::sync::atomic::AtomicI32::new(0));
        return Ok(());
    };
    let mut found = found.lock().unwrap_or_else(PoisonError::into_inner);
    // (Another reader's turn, when the first one's refusal wasn't the last word.)
    if found.is_none_or(|was: Decodes| was.bytes < d.bytes) {
        *found = Some(d);
    }
    Err(Error::cancelled().final_())
}

/// `n` bytes, as `Decodes` tells them.
pub(crate) fn long(n: u128) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// How many pages a file has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Count {
    pub pages: u32,
    /// The count ended before the file did: there may be more.
    pub more: bool,
}

impl std::fmt::Display for Count {
    /// "12", or "12 or more".
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}", self.pages, if self.more { " or more" } else { "" })
    }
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
    fn a_look_ends_where_a_reader_would_decode() {
        assert!(decodes(10, 10, 5, 0, false).is_ok(), "no look: it goes on");
        let (answer, found) = look(|| {
            let first = decodes(10, 20, 5, 1, true);
            // A reader that works on a thread of its own.
            let with = looking();
            let second = std::thread::scope(|s| s.spawn(|| go_on(with, || decodes(100, 20, 1 << 80, 0, false))).join().unwrap());
            (first, second)
        });
        assert_eq!((answer.0.unwrap_err().final_, answer.1.is_err()), (true, true));
        assert_eq!(found, Some(Decodes { width: 100, height: 20, full: None, bytes: u64::MAX, scratch: 0, tasks: 1, spreads: false }));
        let d = Decodes { width: 10, height: 129, full: None, bytes: 7740, scratch: 1, tasks: 2, spreads: true };
        assert_eq!(look(|| decodes(10, 129, 5, 1, true)).1, Some(d));
        assert_eq!(look(|| takes(Decodes { bytes: 5, ..d })).1, Some(Decodes { bytes: 5, ..d }));
        assert_eq!(look(|| 7), (7, None));
        let _ = std::panic::catch_unwind(|| look(|| panic!("a reader")));
        assert!(decodes(10, 10, 5, 0, false).is_ok());
    }

    #[test]
    fn the_refusal_counts_from_one() {
        assert_eq!(no_such_page(7, 3).reason, "This file has no page 8: it ends with page 3.");
    }
}
