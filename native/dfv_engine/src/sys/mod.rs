//! What the engine asks of the system it runs on (PHASE6_DESIGN 3): the Unix
//! half, and what is asked for on every system under one name. Windows' own
//! calls stay in the files that need them.

pub mod alloc;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod at_end;
#[cfg(unix)]
mod counted;
pub(crate) mod kept;
pub mod spare;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
pub mod views;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use self::unix::*;
#[cfg(windows)]
pub use self::windows::*;

pub use dfv_core::no_memory;

/// Whether the program is ending and this is the last of its threads. (Elsewhere the others go
/// on until all is over.)
pub(crate) fn is_ending() -> bool {
    #[cfg(windows)]
    return windows::is_ending();
    #[cfg(unix)]
    false
}

/// What this process can still have, in bytes: memory, and under `ulimit -v`
/// addresses. None when the system doesn't say.
pub fn left() -> Option<u64> {
    #[cfg(target_os = "linux")]
    if let Some(addresses) = addresses() {
        return Some(memory().map_or(addresses, |left| left.min(addresses)));
    }
    memory()
}

/// Whether this process can have `bytes` more, as the allocator would say. (Linux and
/// macOS take a block's memory only as it is written to: what is promised already, and
/// not written to yet, isn't missing in `left`. A PDF's page of 3.6 GB was promised beside
/// another such, and ended the program: P6-L8.)
pub fn could_have(bytes: u64) -> bool {
    left().is_none_or(|left| bytes <= left && {
        #[cfg(unix)]
        let fits = counted::could_have(bytes as usize);
        #[cfg(windows)]
        let fits = true;
        fits
    })
}

/// The most that `could_have` says yes to now; None when the system doesn't say.
pub fn could_fill() -> Option<u64> {
    left().map(|left| {
        #[cfg(unix)]
        let left = left.min(counted::unpromised() as u64);
        left
    })
}
