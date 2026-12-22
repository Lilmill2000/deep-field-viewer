//! Linux's start-up and folders: item L1 fills this in.

use super::Dirs;

/// What has to be done before the window is made.
pub fn start() {}

/// The XDG folders (`XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, or theirs in the home folder).
pub fn dirs() -> Option<Dirs> {
    None
}

/// This thread gives way to every other from now on: Linux has a `nice` for
/// each, and the disk goes by it too. A thread it starts has it as well, and
/// can't get rid of it: so the shared pool, whose threads others work with,
/// starts all of its own before.
pub fn give_way() {
    dfv_core::api::pool_start_all();
    // SAFETY: this thread's own (0), no pointers.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}
