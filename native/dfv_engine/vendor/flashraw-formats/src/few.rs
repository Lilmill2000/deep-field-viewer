//! DFV CHANGE (new file, P6-R5z): Nikon's and Pentax' streams on two cores. Several threads can
//! only decode one by guessing where symbols begin, into a copy that is put together after that: on
//! two cores it took longer than one thread alone (24 megapixels: 69 to 75 ms, and 58).

use std::sync::atomic::{AtomicBool, Ordering};

static TWO: AtomicBool = AtomicBool::new(false);

/// Whether this PC has no more than two cores for a decode (however many threads there are).
pub fn two_cores(yes: bool) {
    TWO.store(yes, Ordering::Relaxed);
}

/// Whether to guess, where `parallel` allows it.
pub(crate) fn guess(parallel: bool) -> bool {
    parallel && !TWO.load(Ordering::Relaxed)
}
