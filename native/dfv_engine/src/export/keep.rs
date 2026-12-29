//! Memory that a thread keeps from one of many small pictures to the next: new memory for
//! each takes the system as long as a tenth of the work on it (P6-N3c).
//!
//! Only where there is plenty. What is kept counts for nobody, so a picture that needs a lot
//! would miss it: it is given back when little is left (`room`), when memory was refused, by
//! a picture that has no use for it, and by a thread that waits or has ended its work.

use std::cell::{Cell, RefCell};

use crate::error::Error;
use crate::sink::Frame;

/// What has to be left beside whatever is kept.
const LEFT: u64 = 256 << 20;

/// The most strips that are kept, and numbers in one.
const STRIPS: usize = 4;
const IN_A_STRIP: usize = 2 << 20;

thread_local! {
    /// The memory of the last frame of `frame`.
    static FRAME: Cell<Vec<u8>> = const { Cell::new(Vec::new()) };
    /// What the JPEG writer kept strips' symbols in.
    static SYMBOLS: RefCell<Vec<Vec<u16>>> = const { RefCell::new(Vec::new()) };
}

/// Whether there is so much memory that some may be kept.
pub(super) fn room() -> bool {
    crate::sys::could_have(LEFT)
}

/// Give back all that this thread keeps.
pub fn give_back() {
    // (Nothing is kept as the thread ends.)
    let _ = FRAME.try_with(Cell::take);
    let _ = SYMBOLS.try_with(RefCell::take);
}

/// A frame's memory, which is kept when the frame goes.
struct Kept(Vec<u8>);

impl Drop for Kept {
    fn drop(&mut self) {
        if room() {
            let _ = FRAME.try_with(|kept| kept.set(std::mem::take(&mut self.0)));
        }
    }
}

/// A black frame in the memory of this thread's last one, or in new memory.
pub(super) fn frame(w: u32, h: u32) -> Result<Frame, Error> {
    let len = w as usize * h as usize * 3;
    let mut mem = FRAME.take();
    if mem.capacity() < len {
        drop(mem);
        mem = crate::room::filled(len)?;
    } else {
        mem.clear();
        mem.resize(len, 0);
    }
    let Some(ptr) = std::ptr::NonNull::new(mem.as_mut_ptr()) else { return Frame::new(w, h) };
    // SAFETY: `len` bytes, zeroed above, which `Kept` keeps and nobody else touches.
    unsafe { Frame::over(ptr, w, h, Box::new(Kept(mem))) }
}

/// Memory for a strip's symbols, or none yet.
pub(super) fn symbols() -> Vec<u16> {
    let mut mem = SYMBOLS.with_borrow_mut(Vec::pop).unwrap_or_default();
    mem.clear();
    mem
}

/// Keep `mem` for `symbols`.
pub(super) fn keep_symbols(mem: Vec<u16>) {
    if mem.capacity() <= IN_A_STRIP {
        SYMBOLS.with_borrow_mut(|kept| (kept.len() < STRIPS).then(|| kept.push(mem)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::RowSink;

    /// Rows that a damaged picture lacks are black, not those of the picture before it.
    #[test]
    fn a_frame_in_kept_memory_is_black() {
        let first = frame(40, 30).unwrap();
        first.put(0, &[9; 40 * 30 * 3], 120).unwrap();
        let at = first.as_ptr();
        drop(first);
        let second = frame(30, 30).unwrap();
        assert_eq!(second.as_ptr(), at, "its memory wasn't kept");
        // SAFETY: nobody writes it.
        assert!(unsafe { std::slice::from_raw_parts(at, 30 * 30 * 3) }.iter().all(|&b| b == 0));
        // While that one lives there is none to give.
        assert_ne!(frame(30, 30).unwrap().as_ptr(), at);
    }

    #[test]
    fn nothing_is_kept_once_it_is_given_back() {
        drop(frame(40, 30).unwrap());
        keep_symbols(Vec::with_capacity(8));
        keep_symbols(Vec::with_capacity(IN_A_STRIP + 1));
        assert_eq!(symbols().capacity(), 8);
        keep_symbols(Vec::with_capacity(8));
        give_back();
        assert_eq!((FRAME.take().capacity(), symbols().capacity()), (0, 0));
    }
}
