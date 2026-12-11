//! Which instruction sets the hand-vectorised loops may use. Looked up when
//! the code runs, never assumed at build time, so one DLL suits every x64 PC.

use std::sync::atomic::{AtomicI32, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(i32)]
pub enum Level {
    /// What every x86-64 CPU has (and the portable code on other machines).
    Sse2 = 1,
    /// SSE4.1 and SSSE3.
    Sse41 = 2,
    Avx2 = 3,
}

impl Level {
    pub fn from_i32(v: i32) -> Option<Level> {
        match v {
            1 => Some(Level::Sse2),
            2 => Some(Level::Sse41),
            3 => Some(Level::Avx2),
            _ => None,
        }
    }
}

/// Upper bound set through dfv_set_cpu_limit (for tests and for ruling the
/// fast paths out when chasing a bug).
static LIMIT: AtomicI32 = AtomicI32::new(Level::Avx2 as i32);

/// The best level this CPU supports.
pub fn detected() -> Level {
    #[cfg(target_arch = "x86_64")]
    {
        if is_x86_feature_detected!("sse4.1") && is_x86_feature_detected!("ssse3") {
            if is_x86_feature_detected!("avx2") {
                return Level::Avx2;
            }
            return Level::Sse41;
        }
    }
    Level::Sse2
}

/// The level to use now: what the CPU has, capped by the limit.
pub fn level() -> Level {
    let limit = Level::from_i32(LIMIT.load(Ordering::Relaxed)).unwrap_or(Level::Avx2);
    detected().min(limit)
}

/// Every level this CPU can run, slowest first (tests run each of them).
#[cfg(test)]
pub fn available() -> Vec<Level> {
    [Level::Sse2, Level::Sse41, Level::Avx2].into_iter().filter(|l| *l <= detected()).collect()
}

/// Tests that compare results across calls hold this for reading; the one
/// test that moves the limit holds it for writing.
#[cfg(test)]
pub static LIMIT_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

pub fn set_limit(limit: Level) {
    LIMIT.store(limit as i32, Ordering::Relaxed);
}
