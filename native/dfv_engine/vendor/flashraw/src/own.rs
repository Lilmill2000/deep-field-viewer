//! DFV CHANGE (new file, P6-R5z): what dfv_engine asks of a develop beside its options: the
//! caller's own rows for the finished picture, and how wide the CPU's vectors are taken to be.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// A caller's rows for an upright 8-bit picture: red, green and blue of each pixel, packed. A
/// develop that can write the finished pixels straight to it does, and its frame then has no
/// samples of its own; one that goes another way (float passes) leaves it alone, and its frame
/// has the pixels as ever.
#[derive(Debug)]
pub struct OwnRows {
    at: *mut u8,
    len: usize,
    taken: AtomicBool,
}

// SAFETY: `at` is only handed out once, by `take`.
unsafe impl Send for OwnRows {}
unsafe impl Sync for OwnRows {}

impl OwnRows {
    /// # Safety
    /// `out` stays borrowed until the decode that this is given to has ended.
    pub unsafe fn new(out: &mut [u8]) -> OwnRows {
        OwnRows { at: out.as_mut_ptr(), len: out.len(), taken: AtomicBool::new(false) }
    }

    /// The rows, once, if that is how many samples they have.
    pub(crate) fn take(&self, samples: usize) -> Option<&mut [u8]> {
        if samples != self.len || self.taken.swap(true, Ordering::AcqRel) {
            return None;
        }
        // SAFETY: the caller's own memory (`new`), given to one.
        Some(unsafe { std::slice::from_raw_parts_mut(self.at, self.len) })
    }
}

/// 0: not asked yet, 1: no, 2: yes.
static WIDE: AtomicU8 = AtomicU8::new(0);

/// Whether the loops compiled for AVX2 are used: where the CPU has it, unless `without_avx2`.
#[inline]
pub(crate) fn wide() -> bool {
    match WIDE.load(Ordering::Relaxed) {
        0 => {
            #[cfg(target_arch = "x86_64")]
            let has = std::arch::is_x86_feature_detected!("avx2");
            #[cfg(not(target_arch = "x86_64"))]
            let has = false;
            WIDE.store(1 + has as u8, Ordering::Relaxed);
            has
        }
        w => w == 2,
    }
}

/// From now on this crate works as on a CPU without AVX2 (the same pixels), for measuring what
/// such a PC does. The decoders of flashraw-codecs, of which few know of AVX2, look themselves.
pub fn without_avx2() {
    WIDE.store(1, Ordering::Relaxed);
}
