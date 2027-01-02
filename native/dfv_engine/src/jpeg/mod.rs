//! JPEG (design §5.1): the header walk and the parallel plan
//! (`segments`), the restart-marker parallel decoder (`parallel`), the
//! whole-file reader (`whole`) and its two-stage decoder (`two_stage`).

use std::sync::atomic::{AtomicBool, Ordering};

pub mod huffman;
pub mod parallel;
pub mod progressive;
pub mod rare;
pub(crate) mod scaled;
pub mod segments;
pub(crate) mod spread;
mod tail;
pub mod turbo;
pub mod two_stage;
pub mod whole;

/// Whether loads look for damage zune-jpeg draws over without an error
/// (the Huffman check and the end-marker walk). On unless turned off.
static DAMAGE_CHECK: AtomicBool = AtomicBool::new(true);

/// Turn the JPEG damage check on or off for every load in this process.
/// Only `engine_bench --no-check` turns it off, to time the decode alone
/// (design §8): with it off a damaged JPEG gives no warning.
pub fn set_damage_check(on: bool) {
    DAMAGE_CHECK.store(on, Ordering::Relaxed);
}

/// Whether loads run the JPEG damage check (see [`set_damage_check`]).
pub fn damage_check() -> bool {
    DAMAGE_CHECK.load(Ordering::Relaxed)
}
