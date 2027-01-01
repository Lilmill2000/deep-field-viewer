//! A promise of memory that is kept (P6-H2, PHASE6_DESIGN 3).
//!
//! A camera RAW is developed by crates that ask for buffers of up to a hundred
//! megabytes as if none could be refused; a refusal ends the program. `room::Room`
//! looks whether there is all they need before they start. But what was there then may
//! be gone when they ask for it: other programs take memory too, and a job's limit can
//! fall. So on Windows, where a promise is real only once it is committed, what such
//! work was promised is committed for it from its start on, in `blocks` that nobody
//! writes to (they take no memory, only the promise). As the program takes buffers the
//! blocks go back to the system, and come again as the buffers go: what is taken and
//! what is held for it stay together what was promised. And a request that the
//! system refuses all the same gets the blocks' memory (`instead`).
//!
//! Whose buffers they are isn't known: another thread's large ones count too. Then less is
//! held than could be, and it is as it was without this.
//!
//! Linux and macOS promise more than they have, and never refuse by themselves: there is
//! nothing to hold there.

/// Requests from this size on are counted. (All the smaller ones of a RAW together
/// take some 2 MB.)
#[cfg(windows)]
pub const FROM: usize = 64 << 10;

#[cfg(windows)]
pub use held::*;

/// A promise that is kept until this is dropped.
#[cfg(unix)]
pub struct Kept(());

/// Always: see above.
#[cfg(unix)]
pub fn keep(_need: usize) -> Option<Kept> {
    Some(Kept(()))
}

#[cfg(windows)]
mod held {
    use std::ptr::null_mut;
    use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
    use std::sync::atomic::{AtomicIsize, AtomicUsize};

    use super::super::spare::Spin;
    use super::super::windows::{give_back, promise};

    /// The size of a block, unless there would be too many of them.
    const BLOCK: usize = 8 << 20;
    /// The most blocks there are.
    const MOST: usize = 256;

    /// The blocks (place and size), the last ones the first to go.
    struct Blocks {
        all: [(usize, usize); MOST],
        n: usize,
    }

    static BLOCKS: Spin<Blocks> = Spin::new(Blocks { all: [(0, 0); MOST], n: 0 });
    /// The bytes in them.
    static HELD: AtomicUsize = AtomicUsize::new(0);
    /// What was promised in all, 0: nothing is, and nothing is counted.
    static NEED: AtomicUsize = AtomicUsize::new(0);
    /// What the program took since, less what it gave back.
    static TAKEN: AtomicIsize = AtomicIsize::new(0);
    /// How often the system refused what was made good here, or a block.
    static REFUSED: AtomicUsize = AtomicUsize::new(0);

    /// The refusals that nobody else hears of: for `spare::times`, as a library may have been
    /// refused in the same moment.
    pub fn refused() -> usize {
        REFUSED.load(Acquire)
    }

    /// What of the promises isn't taken yet.
    fn open() -> usize {
        NEED.load(Acquire).saturating_sub(TAKEN.load(Acquire).max(0) as usize)
    }

    impl Blocks {
        /// Blocks for what is `open`, but for less than one. False when the system refused one.
        fn more(&mut self) -> bool {
            loop {
                let lacks = open().saturating_sub(HELD.load(Relaxed));
                let Some(place) = self.all.get_mut(self.n).filter(|_| lacks >= BLOCK) else { return true };
                // (So large that half of the places that are left would do: others may ask too.)
                let size = (lacks / ((MOST - self.n) / 2).max(1)).next_multiple_of(BLOCK).min(lacks & !0xFFFF);
                let at = promise(size);
                if at.is_null() {
                    REFUSED.fetch_add(1, AcqRel);
                    return false;
                }
                *place = (at as usize, size);
                self.n += 1;
                HELD.fetch_add(size, AcqRel);
            }
        }

        fn last(&self) -> Option<(usize, usize)> {
            self.all.get(self.n.wrapping_sub(1)).copied()
        }

        fn drop_last(&mut self) -> bool {
            let Some((at, size)) = self.last() else { return false };
            self.n -= 1;
            HELD.fetch_sub(size, AcqRel);
            // SAFETY: `promise`'s, and nobody's: it is on the list no more.
            unsafe { give_back(at as *mut u8) };
            true
        }

        /// Without those that are too many.
        fn fewer(&mut self) -> bool {
            while self.last().is_some_and(|(_, size)| HELD.load(Relaxed) >= open().saturating_add(size)) {
                self.drop_last();
            }
            true
        }
    }

    /// `f` with the list; false when it says so.
    fn blocks(f: impl FnOnce(&mut Blocks) -> bool) -> bool {
        BLOCKS.with(usize::MAX, f).unwrap_or(false)
    }

    /// Whether anything is promised now.
    #[inline(always)]
    pub fn any() -> bool {
        NEED.load(Relaxed) != 0
    }

    // (Nothing here can unwind, and `extern "C"` tells the compiler so: else each place in the
    // program that gives memory back has to be ready for it, 30 KB of tables.)

    /// The program is about to take `size` bytes.
    pub extern "C" fn taken(size: usize) {
        TAKEN.fetch_add(size as isize, AcqRel);
        if HELD.load(Acquire) >= open() + BLOCK {
            blocks(Blocks::fewer);
        }
    }

    /// It gave them back, or didn't get them.
    pub extern "C" fn given(size: usize) {
        TAKEN.fetch_sub(size as isize, AcqRel);
        if open() >= HELD.load(Acquire) + BLOCK {
            blocks(Blocks::more);
        }
    }

    /// What the system refused, asked for `again` as one block after the other goes back
    /// to it; null when it refuses that too, or nothing is held.
    pub fn instead(again: &dyn Fn() -> *mut u8) -> *mut u8 {
        while HELD.load(Acquire) > 0 && blocks(Blocks::drop_last) {
            REFUSED.fetch_add(1, AcqRel);
            let ptr = again();
            if !ptr.is_null() {
                return ptr;
            }
        }
        null_mut()
    }

    /// A promise that is kept until this is dropped.
    pub struct Kept(usize);

    /// Holds `need` bytes for the work that begins; None when they aren't to be had.
    #[inline(never)]
    pub fn keep(need: usize) -> Option<Kept> {
        blocks(|b| {
            if NEED.load(Relaxed) == 0 {
                TAKEN.store(0, Release);
            }
            NEED.fetch_add(need, AcqRel);
            let had = b.more();
            if !had {
                NEED.fetch_sub(need, AcqRel);
                b.fewer();
            }
            had
        })
        .then(|| Kept(need))
    }

    impl Drop for Kept {
        #[inline(never)]
        fn drop(&mut self) {
            blocks(|b| {
                NEED.fetch_sub(self.0, AcqRel);
                b.fewer()
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use std::alloc::{GlobalAlloc, Layout};

        use super::*;
        use crate::sys::alloc::Alloc;

        #[path = "../../../../../tests/common/job.rs"]
        mod job;

        const MB: usize = 1 << 20;

        #[test]
        fn what_is_held_and_what_is_taken_are_what_was_promised() {
            crate::room::by_itself("sys::kept::held::tests::held");
        }

        #[test]
        #[ignore = "counts for the whole process: what_is_held_and_what_is_taken_are_what_was_promised runs it"]
        fn held() {
            // (Less than a block may be missing, or too much.)
            let holds = |mb: usize| {
                let now = HELD.load(Acquire);
                assert!(now + BLOCK > mb * MB && now < mb * MB + BLOCK, "{} MB held for {mb}", now / MB);
            };
            let first = keep(100 * MB).unwrap();
            holds(100);
            taken(70 * MB);
            holds(30);
            given(50 * MB);
            holds(80);
            let second = keep(3000 * MB).unwrap();
            holds(3080);
            // More than there can be: nothing of it stays.
            assert!(keep(1 << 50).is_none());
            holds(3080);
            drop(second);
            holds(80);
            // More than was promised, then a refusal, for which all of it goes, one by one.
            taken(200 * MB);
            assert_eq!(HELD.load(Acquire), 0);
            given(200 * MB);
            holds(80);
            let asked = std::cell::Cell::new(0);
            assert!(!instead(&|| {
                asked.set(asked.get() + 1);
                if asked.get() == 2 { std::ptr::dangling_mut() } else { null_mut() }
            })
            .is_null());
            holds(64);
            assert!(instead(&null_mut).is_null() && HELD.load(Acquire) == 0);
            given(20 * MB);
            holds(100);
            drop(first);
            assert!(HELD.load(Acquire) == 0 && !any());
        }

        /// photo.CR2 ended the program so: its codec's copy of the stream (20 MB) and its 128
        /// lists (330 KB each, which grow) are asked for in a way that nobody can refuse.
        #[test]
        fn what_was_promised_is_had_though_nothing_is_left() {
            crate::room::by_itself("sys::kept::held::tests::nothing_left");
        }

        #[test]
        #[ignore = "limits the whole process: what_was_promised_is_had_though_nothing_is_left runs it"]
        fn nothing_left() {
            let job = job::Job::of_this_process();
            // (4 MB for the test itself, which cannot be refused any either.)
            let room = crate::room::Room::take(300 * MB as u128, &Default::default()).unwrap();
            job.set(Some(job::committed() + (4 * MB) as u64));
            let (before, flag) = (crate::sys::spare::times(), std::sync::atomic::AtomicI32::new(0));
            let work = crate::sys::spare::Work::on(&flag);
            // (Asked of `Alloc` itself: these tests run with Windows' own allocator.)
            let of = |size| Layout::from_size_align(size, 2).unwrap();
            // SAFETY: blocks of these layouts, each given back with the one it has.
            unsafe {
                let stream = Alloc.alloc(of(20_034_413));
                assert!(!stream.is_null());
                let lists: Vec<_> = (0..128).map(|_| Alloc.alloc(of(330_412))).collect();
                let zeros = Alloc.alloc_zeroed(of(74_317_824));
                assert!(!zeros.is_null() && *zeros.add(74_317_823) == 0);
                for list in lists {
                    assert!(!list.is_null());
                    list.add(330_411).write(7);
                    let longer = Alloc.realloc(list, of(330_412), 660_824);
                    assert!(!longer.is_null() && *longer.add(330_411) == 7);
                    Alloc.dealloc(longer, of(660_824));
                }
                // (No work was stopped. That memory was short is told: a library may have felt it.)
                assert!(!work.starved() && crate::sys::spare::times() != before);
                Alloc.dealloc(zeros, of(74_317_824));
                Alloc.dealloc(stream, of(20_034_413));
            }
            drop(room);
            assert!(HELD.load(Acquire) == 0 && !any());
            // SAFETY: of a size. Without a promise it is refused.
            job.set(Some(job::committed() + (4 * MB) as u64));
            assert!(unsafe { Alloc.alloc(of(20_034_413)) }.is_null());
        }
    }
}
