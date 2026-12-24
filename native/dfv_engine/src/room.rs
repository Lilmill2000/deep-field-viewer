//! Memory promised to work that can't be told "no" on the way (P6-F10): a
//! camera RAW is developed inside a crate whose failed allocation ends the
//! program. So the whole need is asked for before the work starts, and since
//! the work then takes it bit by bit, it stays promised until the work ends:
//! a second development, or a frame, that wouldn't fit beside it waits.

use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::budget::available_ram;
use crate::error::Error;
use crate::messages;

/// Bytes promised to the work running now.
static PROMISED: Mutex<u128> = Mutex::new(0);
/// Told when some of it ends.
static ENDED: Condvar = Condvar::new();

/// How often a waiting `Room::take` looks for a cancel.
const LOOK: Duration = Duration::from_millis(4);

fn promised() -> MutexGuard<'static, u128> {
    PROMISED.lock().unwrap_or_else(|p| p.into_inner())
}

/// Whether this process can get `bytes` more now, found by getting them.
/// (Windows counts memory as taken when it is asked for, used or not.)
fn to_be_had(bytes: u128) -> bool {
    let mut probe: Vec<u8> = Vec::new();
    usize::try_from(bytes).is_ok_and(|n| probe.try_reserve_exact(n).is_ok())
}

/// The same while other work runs. Only asked: what a try gets is missing for
/// a moment, and the work may want it in that moment.
fn said_to_be_had(bytes: u128) -> bool {
    crate::sys::memory().is_none_or(|left| bytes <= left as u128)
}

/// A task of the pool doesn't wait for other work: that may need its thread.
fn may_wait() -> bool {
    dfv_core::api::pool().current_thread_index().is_none()
}

/// Memory promised, until this is dropped. Whoever holds one takes no second
/// and no `Frame`: either may wait for the first to end.
pub(crate) struct Room(u128);

impl Room {
    /// `need` bytes: free, to be had, and not promised to others. While they
    /// are, this waits for the others to end (what they have taken by now is
    /// counted twice: seldom a longer wait, never a promise too many). A
    /// Memory error when there is no room though nothing else runs.
    pub(crate) fn take(need: u128, cancel: &AtomicI32) -> Result<Room, Error> {
        let mut held = promised();
        loop {
            let all = need + *held;
            let had = if *held == 0 { to_be_had } else { said_to_be_had };
            if all as f64 <= available_ram() as f64 * 0.95 && had(all) {
                *held = all;
                return Ok(Room(need));
            }
            if *held == 0 || !may_wait() {
                return Err(Error::memory(messages::NO_MEMORY_TO_READ));
            }
            held = ENDED.wait_timeout(held, LOOK).unwrap_or_else(|p| p.into_inner()).0;
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
        }
    }
}

impl Room {
    /// `need` bytes at once or not at all: for work whose threads hold several
    /// (they can't wait for each other), and take what they were promised
    /// while others ask. So it is only asked for.
    pub(crate) fn now(need: u64) -> Option<Room> {
        let mut held = promised();
        let all = need as u128 + *held;
        said_to_be_had(all).then(|| {
            *held = all;
            Room(need as u128)
        })
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        *promised() -= self.0;
        ENDED.notify_all();
    }
}

/// Before a frame of `len` bytes is taken: waits while there isn't room for
/// it beside what is promised. Whether there is room for the frame itself is
/// for its own allocation to find out, made while the answer is held.
pub(crate) fn beside(len: usize) -> MutexGuard<'static, u128> {
    let mut held = promised();
    while *held > 0 && !said_to_be_had(*held + len as u128) && may_wait() {
        held = ENDED.wait(held).unwrap_or_else(|p| p.into_inner());
    }
    held
}

/// Held by the tests that promise most of the memory, and by those that a
/// frame waiting for it would fail: the promises are the whole process's.
#[cfg(test)]
pub(crate) static ALONE: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn what_is_promised_is_not_promised_twice() {
        let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let go = AtomicI32::new(0);
        // Most of what there is: two of these never fit side by side.
        let most = (available_ram() as f64 * 0.6) as u128;
        let first = Room::take(most, &go).unwrap_or_else(|e| panic!("{e:?}"));
        let small = Room::take(1 << 20, &go).unwrap_or_else(|e| panic!("beside it: {e:?}"));
        drop(small);
        let e = Room::take(most, &AtomicI32::new(1)).err().expect("promised twice");
        assert_eq!(e.kind, crate::ErrorKind::Cancelled);
        // A task of the pool gets its answer at once.
        let e = dfv_core::api::pool_for(1).install(|| Room::take(most, &go).err()).expect("promised twice");
        assert_eq!(e.kind, crate::ErrorKind::Memory);
        // One that waits gets it when the first ends.
        let ended = std::thread::scope(|s| {
            let second = s.spawn(|| Room::take(most, &go).map(|_room| Instant::now()).map_err(|e| e.kind));
            std::thread::sleep(Duration::from_millis(60));
            let ends = Instant::now();
            drop(first);
            second.join().unwrap().unwrap() - ends
        });
        assert!(ended < Duration::from_secs(2), "{ended:?}");
        assert_eq!(*promised(), 0);
        // Never more than there is, whoever asks.
        assert_eq!(Room::take(1 << 60, &go).err().map(|e| e.kind), Some(crate::ErrorKind::Memory));
    }
}
