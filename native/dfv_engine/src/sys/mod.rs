//! What the engine asks of the system it runs on (PHASE6_DESIGN 3): the Unix
//! half, and what is asked for on every system under one name. Windows' own
//! calls stay in the files that need them.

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
