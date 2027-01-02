//! Work that can be given up, by a flag that whoever wants it has.

use std::sync::atomic::{AtomicI32, Ordering};

/// Whether whoever has the flag `stop` asked to stop. (Not 0 and not 1: the work that
/// has this flag stops for want of memory, `dfv_engine::sys::spare`.)
pub fn asked(stop: &AtomicI32) -> bool {
    stop.load(Ordering::Acquire) == 1
}
