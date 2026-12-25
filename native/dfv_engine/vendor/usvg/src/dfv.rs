// DFV CHANGE (new file): a limit for the work of one parse, so that a small file can't keep the
// program busy for minutes or fill its memory.

use std::cell::Cell;
use std::time::Instant;

use roxmltree::Error;

/// What this thread's parse may still do, and what it has done.
#[derive(Clone, Copy)]
struct Work {
    left: u64,
    done: u64,
    /// `done` when memory was asked for the last time.
    asked: u64,
    /// Whether there are that many bytes.
    room: fn(u64) -> bool,
    /// It was ended because there aren't.
    no_room: bool,
    /// When it has to have ended, whatever it has done.
    end: Option<Instant>,
}

impl Work {
    const NONE: Work =
        Work { left: u64::MAX, done: 0, asked: 0, room: |_| true, no_room: false, end: None };
}

thread_local! {
    static WORK: Cell<Work> = const { Cell::new(Work::NONE) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// There is no memory for what a parse makes.
#[derive(Clone, Copy, Debug)]
pub struct NoRoom;

/// Runs `parse`, which may do `units` of work: about a microsecond each, and about 1 KB for an
/// element made. Beyond that it ends with `Error::NodesLimitReached`. `room` is asked now and then
/// whether there are that many bytes more: an allocation that fails would end the program. A parse
/// that isn't done at `end` ends in the same way: whatever it is that the units don't count.
pub fn limited<T>(
    units: u64,
    end: Instant,
    room: fn(u64) -> bool,
    parse: impl FnOnce() -> T,
) -> Result<T, NoRoom> {
    struct Was(Work);
    impl Drop for Was {
        fn drop(&mut self) {
            WORK.set(self.0);
        }
    }
    let _was = Was(WORK.replace(Work { left: units, room, end: Some(end), ..Work::NONE }));
    let parsed = parse();
    // (A group's boxes are made when they are first asked for, 144 bytes each; and a tree that
    // took all there was leaves nothing to draw it with.)
    let mut work = WORK.get();
    work.ask(work.done * 256 + (work.done * 64).min(32 << 20));
    if work.no_room { Err(NoRoom) } else { Ok(parsed) }
}

/// Takes `units` from what may be done. `false`: it is used up, and every caller is to do nothing
/// more.
pub fn spend(units: u64) -> bool {
    /// The work from one question for memory to the next.
    const OFTEN: u64 = 1000;
    WORK.with(|cell| {
        let mut work = cell.get();
        work.left = work.left.saturating_sub(units);
        work.done = work.done.saturating_add(units);
        if work.left != 0 && work.done - work.asked >= OFTEN {
            work.asked = work.done;
            // (For what is made until then, and for the lists of all there is to grow: 120 bytes for
            // each node, and twice as many places as there are nodes.)
            work.ask((4 << 20) + work.done * 256);
            if work.end.is_some_and(|end| Instant::now() > end) {
                work.left = 0;
            }
        }
        cell.set(work);
        work.left != 0
    })
}

/// Asks for `bytes` that a single step is about to take. `false`: they aren't there, and every
/// caller is to do nothing more.
pub fn takes(bytes: u64) -> bool {
    WORK.with(|cell| {
        let mut work = cell.get();
        work.ask(bytes);
        cell.set(work);
        work.left != 0
    })
}

impl Work {
    fn ask(&mut self, bytes: u64) {
        if self.left != 0 && !(self.room)(bytes) {
            self.left = 0;
            self.no_room = true;
        }
    }
}

/// One element inside another, inside a pattern, inside a mask ...: how deep this thread is.
pub(crate) struct Deeper(());

impl Deeper {
    /// As `spend(1)`; None also when it is deeper than any element may lie in a file.
    pub fn go() -> Option<Deeper> {
        let depth = DEPTH.get();
        if depth >= crate::DEFAULT_MAX_DEPTH {
            WORK.set(Work { left: 0, ..WORK.get() });
        }
        // (Much of what is asked about an element is asked of all around it.)
        if !spend(1 + u64::from(depth) / 32) {
            return None;
        }
        DEPTH.set(depth + 1);
        Some(Deeper(()))
    }
}

impl Drop for Deeper {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
    }
}

/// Whether all that may be done is done.
pub(crate) fn within() -> Result<(), Error> {
    if WORK.get().left == 0 {
        return Err(Error::NodesLimitReached);
    }
    Ok(())
}
