//! macOS around the window: the menu bar, "open with" from Finder, full
//! screen, the folders. Item L3 fills this in.

use super::Dirs;

/// The menu bar, and the delegate that hears of files opened from Finder.
/// Called once, before the window is made.
pub fn start() {}

/// `~/Library/Application Support`, `~/Library/Caches` and the temp folder.
pub fn dirs() -> Option<Dirs> {
    None
}

/// This thread gives way to every other from now on, on the disk too. (Here one
/// it starts doesn't take that over: `sys/qos.h`.)
pub fn give_way() {
    // SAFETY: this thread's own, no pointers.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}
