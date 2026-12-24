//! The window on Linux and macOS, on winit, and what it shows: on softbuffer, or
//! on a Mac on `mac_present`'s layer. `win32.rs` and `win.rs` are the same for
//! Windows: the viewer above them doesn't know the difference.
//!
//! - `window`: what the viewer asks of its window (`Win`, `Paint`).
//! - `events`: what the window hears, and the loop.
//! - `hands`, `place`, `shown`: keys, wheel, clicks and drops; where a window
//!   goes; what is copied for the screen. These three the tests run on their own.
//! - `system`: what macOS asks beside the window: files from Finder, the menu's
//!   entries, "Quit", full screen by its own buttons.
//! - `probe`: for the tests of the real window (`ci/window.py`).
//!
//! (The tests' viewer has the null window here too.)

#[cfg(not(test))]
mod events;
#[cfg_attr(test, allow(dead_code))]
mod hands;
#[cfg_attr(test, allow(dead_code))]
mod place;
#[cfg(not(test))]
mod probe;
#[cfg(all(target_os = "macos", not(test)))]
mod probe_mac;
#[cfg_attr(test, allow(dead_code))]
#[cfg_attr(target_os = "macos", path = "winit/shown_mac.rs")]
mod shown;
#[cfg(all(target_os = "macos", not(test)))]
mod system;
#[cfg(not(test))]
mod window;

#[cfg(not(test))]
pub use events::run;
#[cfg(all(target_os = "linux", not(test)))]
pub use place::Output;
#[cfg(not(test))]
pub use probe::ask as probe;
#[cfg(not(test))]
pub use window::{come_first, loaded_modules, preload, Paint, Win};

/// The tests start no viewer of the system's.
#[cfg(test)]
pub fn run(path: Option<std::path::PathBuf>) -> i32 {
    let _ = path;
    crate::EXIT_NO_WINDOW
}
