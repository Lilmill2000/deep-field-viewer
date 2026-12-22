//! What the engine asks of the system it runs on (PHASE6_DESIGN 3). Item S2
//! fills in `unix.rs` and `alloc.rs` and moves the files that ask over to it.

#[cfg(unix)]
pub mod alloc;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use self::unix::*;
#[cfg(windows)]
pub use self::windows::*;
