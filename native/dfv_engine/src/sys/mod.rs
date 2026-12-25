//! What the engine asks of the system it runs on (PHASE6_DESIGN 3): the Unix
//! half, and what is asked for on every system under one name. Windows' own
//! calls stay in the files that need them.

pub mod alloc;
#[cfg(unix)]
mod counted;
pub mod spare;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use self::unix::*;
#[cfg(windows)]
pub use self::windows::*;

/// What this process can still have, in bytes: memory, and under `ulimit -v`
/// addresses. None when the system doesn't say.
pub fn left() -> Option<u64> {
    #[cfg(target_os = "linux")]
    if let Some(addresses) = addresses() {
        return Some(memory().map_or(addresses, |left| left.min(addresses)));
    }
    memory()
}
