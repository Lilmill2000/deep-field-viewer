//! DFV CHANGE (new file): what the work on one page is held to. The crates have no way to
//! be stopped and ask for memory without asking whether there is any: a file of a
//! few KB can want gigabytes or years. So their loops call `check`, and what asks
//! for much memory calls `room` or `keep` before it does; when the work is to end,
//! both leave it by unwinding to `limited`. (No panic: the panic hook isn't called.)

use std::any::Any;
use std::boxed::Box;
use std::vec::Vec;
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

/// What work is held to.
pub struct Limits {
    /// Whether to stop; asked often.
    pub stop: Box<dyn Fn() -> bool>,
    /// Whether so many bytes more are to be had now.
    pub room: fn(u64) -> bool,
    /// Told true before a list asks for memory in a way that can be refused, and false after it.
    pub asks: fn(bool),
    /// The most bytes that may be kept until the work ends (`keep`).
    pub kept: u64,
}

/// Why the work ended early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It was stopped.
    Stopped,
    /// There isn't the memory for it.
    NoRoom,
    /// It keeps more than it may (`Limits::kept`).
    Full,
    /// One thing in it asks for more than any may, however much memory there is (`too_much`).
    TooMuch,
}

/// What `resume_unwind` carries.
struct End(Ended);

struct Held {
    limits: Limits,
    left: Cell<u64>,
}

thread_local! {
    static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

/// `ask`, with what this thread's work is held to; `None` if to nothing.
fn held<T>(ask: impl FnOnce(&Held) -> T) -> Option<T> {
    HELD.with(|h| h.borrow().as_ref().map(ask))
}

fn end(why: Ended) -> ! {
    resume_unwind(Box::new(End(why)))
}

/// Run `work` on this thread, held to `limits`. Its own panics go on.
pub fn limited<T>(limits: Limits, work: impl FnOnce() -> T) -> Result<T, Ended> {
    struct Was(Option<Held>);
    impl Drop for Was {
        fn drop(&mut self) {
            HELD.with(|h| h.replace(self.0.take()));
        }
    }
    let left = Cell::new(limits.kept);
    let _was = Was(HELD.with(|h| h.replace(Some(Held { limits, left }))));
    catch_unwind(AssertUnwindSafe(work)).map_err(|panic: Box<dyn Any + Send>| match panic.downcast::<End>() {
        Ok(end) => end.0,
        Err(panic) => resume_unwind(panic),
    })
}

/// Whether the work is to stop.
pub fn stopping() -> bool {
    held(|h| (h.limits.stop)()) == Some(true)
}

/// Ends the work if it is to stop.
#[inline]
pub fn check() {
    if stopping() {
        end(Ended::Stopped);
    }
}

/// (Asking whether there is so little costs more than it is worth.)
const SMALL: u64 = 1 << 20;

/// Before `bytes` are asked for that are given back soon.
pub fn room(bytes: u64) {
    check();
    if bytes > SMALL && held(|h| (h.limits.room)(bytes)) == Some(false) {
        end(Ended::NoRoom);
    }
}

/// Whether there is room for so many now, for whoever can do with less.
pub fn has_room(bytes: u64) -> bool {
    held(|h| (h.limits.room)(bytes)) != Some(false)
}

/// Before `bytes` are asked for that are kept until the page is drawn.
pub fn keep(bytes: u64) {
    /// (Many small ones are a large one: the memory is asked for ahead of them, and for
    /// as much again as there is, which a list takes when it grows.)
    const STEP: u64 = 16 << 20;
    let left = held(|h| {
        let had = h.left.get();
        h.left.set(had.saturating_sub(bytes));
        (had < bytes, had, h.left.get(), h.limits.kept)
    });
    match left {
        None => {}
        Some((true, ..)) => end(Ended::Full),
        Some((_, had, left, all)) if had / STEP != left / STEP => room(bytes.max(all - left)),
        Some(_) => {}
    }
}

/// Before `n` more are put into `list`: room for them, for twice as many as there are if that
/// is to be had, else for an eighth more; or the end of the work, which gives back all it holds.
/// (A list that asks for itself ends the program when it is refused.)
#[inline]
pub fn more<T>(list: &mut Vec<T>, n: usize) {
    if list.capacity() - list.len() < n {
        grown(list, n, false);
    }
}

/// `value` put into `list`, with `more` before it. (One look at its length: for lists into
/// which millions go.)
#[inline]
pub fn put<T>(list: &mut Vec<T>, value: T) {
    if list.len() == list.capacity() {
        grown(list, 1, false);
        list.push(value);
    } else {
        list.push(value);
    }
}

/// The same for all that will ever be put into it.
#[inline]
pub fn all<T>(list: &mut Vec<T>, n: usize) {
    if list.capacity() - list.len() < n {
        grown(list, n, true);
    }
}

#[cold]
#[inline(never)]
fn grown<T>(list: &mut Vec<T>, n: usize, exact: bool) {
    check();
    let asks = held(|h| h.limits.asks).unwrap_or(|_| {});
    asks(true);
    let had = exact.then(|| list.try_reserve_exact(n)).unwrap_or_else(|| {
        list.try_reserve(n).or_else(|_| list.try_reserve_exact(n.max(list.len() / 8)))
    });
    asks(false);
    if had.is_err() {
        end(Ended::NoRoom);
    }
}

/// Something the page needs could not be had for want of memory: ends the work, if this thread's
/// is held to anything. (What was found missing would be remembered as missing.)
pub fn refused() {
    if held(|_| ()).is_some() {
        end(Ended::NoRoom);
    }
}

/// Ends the work as when it keeps more than it may.
pub fn full() -> ! {
    end(Ended::Full)
}

/// Ends the work: this is more than one thing on a page may ask for.
pub fn too_much() -> ! {
    end(Ended::TooMuch)
}

/// The bytes of `n` pixels or samples of `each` bytes, however many.
pub fn bytes(width: u32, height: u32, each: u64) -> u64 {
    (u64::from(width) * u64::from(height)).saturating_mul(each)
}
