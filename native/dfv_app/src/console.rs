//! The console of a Windows-subsystem program (PHASE2_DESIGN §2.5).
//!
//! `dfv_app.exe` is built for the GUI subsystem, so that the viewer of Phase 3
//! opens without a console window. Such a program gets no console of its own:
//! - standard handles the caller redirected (a pipe from Python's
//!   `subprocess`, a file) are kept as they are;
//! - otherwise the program attaches to its parent's console (cmd, PowerShell)
//!   and points the missing handles at it;
//! - with no parent console (started from Explorer) nothing is printed, and
//!   the exit code is the only answer.
//!
//! Rust's `std::io::stdout()` and `stderr()` look the handle up on every
//! write, and write to a console through `WriteConsoleW`, so `·` and `×` show.

use std::os::windows::io::IntoRawHandle;
use std::sync::atomic::{AtomicI32, Ordering};

use windows::core::BOOL;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, SetConsoleCtrlHandler, SetStdHandle, ATTACH_PARENT_PROCESS,
    STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE,
};

/// The process-wide cancel flag: Ctrl+C, Ctrl+Break and closing the console
/// set it to 1. The engine's `Status` and the export check it (same type as
/// `Status::cancel_flag`).
static CANCEL: AtomicI32 = AtomicI32::new(0);

/// The cancel flag that Ctrl+C sets.
#[allow(dead_code)] // read by the commands from P2-2 on
pub fn cancel_flag() -> &'static AtomicI32 {
    &CANCEL
}

/// Whether a standard handle was given to us (redirected, or a console the
/// process already has): valid and of a known file type.
fn usable(which: STD_HANDLE) -> bool {
    // SAFETY: plain Win32 calls on a handle value; nothing is dereferenced.
    unsafe {
        match GetStdHandle(which) {
            Ok(h) if !h.is_invalid() && !h.0.is_null() => GetFileType(h) != FILE_TYPE_UNKNOWN,
            _ => false,
        }
    }
}

/// Keep redirected standard handles; point the missing ones at the parent's
/// console, when there is one. Call before anything is printed.
pub fn attach() {
    let missing: Vec<STD_HANDLE> = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
        .into_iter()
        .filter(|&which| !usable(which))
        .collect();
    if missing.is_empty() {
        return;
    }
    // SAFETY: a plain Win32 call. It fails when the parent has no console
    // (Explorer) or we already have one; either way nothing more is done.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
        return;
    }
    // CONOUT$ is the attached console's screen buffer. std opens it with
    // CreateFileW (read and write, shared read/write/delete, OPEN_EXISTING),
    // which is what the design asks for; the `windows` crate's CreateFileW is
    // compiled only with its Win32_Security feature, not on dfv_app's list.
    let Ok(conout) = std::fs::OpenOptions::new().read(true).write(true).open("CONOUT$") else {
        return;
    };
    // The handle stays open for the life of the process.
    let raw = HANDLE(conout.into_raw_handle());
    for which in missing {
        // SAFETY: `raw` is an open console handle that is never closed.
        let _ = unsafe { SetStdHandle(which, raw) };
    }
}

unsafe extern "system" fn on_ctrl(_ctrl_type: u32) -> BOOL {
    // Ctrl+C, Ctrl+Break, closing the console, logoff, shutdown: all cancel.
    CANCEL.store(1, Ordering::Release);
    BOOL(1)
}

/// Ctrl+C (and Ctrl+Break, and closing the console) set the cancel flag
/// instead of ending the process: the work stops at its next check, removes
/// its `.part` file, and the process exits 4.
pub fn catch_ctrl_c() {
    // SAFETY: `on_ctrl` is a plain function that only stores to an atomic.
    let _ = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) };
}
