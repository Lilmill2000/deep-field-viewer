//! The console, and Ctrl+C (PHASE2_DESIGN §2.5).
//!
//! On Linux and macOS every program has the streams it was started with, and
//! Ctrl+C is a signal. The rest of this is about Windows.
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

use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Instant;

pub use self::sys::{attach, catch_ctrl_c, follow_helper, join};

/// The process-wide cancel flag: Ctrl+C, Ctrl+Break and closing the console
/// set it to 1. The engine's `Status` and the export check it (same type as
/// `Status::cancel_flag`).
static CANCEL: AtomicI32 = AtomicI32::new(0);

/// The cancel flag that Ctrl+C sets.
pub fn cancel_flag() -> &'static AtomicI32 {
    &CANCEL
}

/// Whether whoever has the flag `stop` asked to stop. (Not 0 and not 1: the work that
/// has this flag stops for want of memory, `dfv_engine::sys::spare`.)
pub fn asked(stop: &AtomicI32) -> bool {
    stop.load(Ordering::Acquire) == 1
}

/// When this process began to listen for Ctrl+C.
static BEGAN: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Asked to stop: set the flag. True: asked again, half a second or more after
/// the first time. What the work waits for then never comes (a pipe nobody
/// writes to), so the process is to be ended without it.
fn stop() -> bool {
    static FIRST: AtomicU64 = AtomicU64::new(0);
    CANCEL.store(1, Ordering::Release);
    // (Not the time of day: where that is set back, the second time came before
    // the first, and Ctrl+C did nothing any more. `catch_ctrl_c` has begun it: a
    // signal only reads.)
    let now = BEGAN.elapsed().as_millis() as u64 + 1;
    FIRST.compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire).is_err_and(|first| now.saturating_sub(first) >= crate::shared::AGAIN)
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle};
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use windows::core::{BOOL, PCWSTR};
    use windows::Win32::Foundation::{HANDLE, STATUS_CONTROL_C_EXIT, WAIT_TIMEOUT};
    use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_UNKNOWN};
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetConsoleCtrlHandler, SetStdHandle, ATTACH_PARENT_PROCESS, CTRL_BREAK_EVENT, CTRL_C_EVENT,
        STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    use windows::Win32::System::JobObjects::OpenJobObjectW;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenEventW, OpenProcess, SetPriorityClass, SetThreadPriority, TerminateProcess,
        WaitForMultipleObjects, HIGH_PRIORITY_CLASS, INFINITE, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
        THREAD_PRIORITY_TIME_CRITICAL,
    };

    use super::{stop, LazyLock, BEGAN, CANCEL};

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(process: HANDLE, what: i32, to: *mut c_void, size: u32, written: *mut u32) -> i32;
    }

    /// The work has this long to stop once the console helper is gone.
    const ALONE: Duration = Duration::from_millis(1200);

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
        // SAFETY: plain Win32 calls.
        let given = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|which| (which, unsafe { GetStdHandle(which) }));
        // SAFETY: a plain Win32 call. It fails when the parent has no console
        // (Explorer) or we already have one; either way nothing more is done.
        if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_err() {
            return;
        }
        // (Attaching puts the console in the place of all three when cmd has
        // started us: `info x > facts.txt` left the file empty.)
        for (which, handle) in given {
            // SAFETY: what was in this place before.
            let _ = handle.and_then(|h| unsafe { SetStdHandle(which, h) });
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

    /// Be on the parent's console even if nothing goes there. `attach` saw no
    /// need for it when the output is redirected, but Ctrl+C only reaches the
    /// programs on the console. For work that takes a while (`batch`, a large
    /// picture): the rest is over sooner than anyone presses it.
    pub fn join() {
        // SAFETY: plain Win32 calls. The standard handles are put back as they
        // were, whatever joining made of them.
        unsafe {
            let handles = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|which| (which, GetStdHandle(which)));
            if AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
                for (which, handle) in handles {
                    let _ = handle.and_then(|h| SetStdHandle(which, h));
                }
                // (Joining a console forgets who handled its Ctrl+C before.)
                catch_ctrl_c();
            }
        }
    }

    unsafe extern "system" fn on_ctrl(ctrl_type: u32) -> BOOL {
        // Ctrl+C, Ctrl+Break, closing the console, logoff, shutdown: all cancel.
        let again = stop();
        if ctrl_type != CTRL_C_EVENT && ctrl_type != CTRL_BREAK_EVENT {
            // For the others Windows ends the process when this returns, the
            // `.part` files left behind; the work ends it itself, sooner.
            std::thread::sleep(Duration::from_secs(10));
        }
        // (Not handled: Windows ends the process.)
        BOOL((!again).into())
    }

    /// Ctrl+C (and Ctrl+Break, and closing the console) set the cancel flag
    /// instead of ending the process: the work stops at its next check, removes
    /// its `.part` file, and the process exits 4. A second one ends it (`stop`).
    pub fn catch_ctrl_c() {
        LazyLock::force(&BEGAN);
        // SAFETY: `on_ctrl` is a plain function that only stores to atomics.
        let _ = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) };
    }

    /// Wait until one of them is there, or `most` milliseconds: whether one is.
    fn wait_for<const N: usize>(these: [&OwnedHandle; N], most: u32) -> bool {
        // SAFETY: open handles.
        unsafe { WaitForMultipleObjects(&these.map(|h| HANDLE(h.as_raw_handle())), false, most) != WAIT_TIMEOUT }
    }

    /// Started by the console helper (`bin/dfv_console.rs`), do as it does:
    /// - a Ctrl+C that only the helper heard, as this program wasn't on the
    ///   console (yet), cancels. It doesn't count as a first one: this program
    ///   may hear the same one a moment later;
    /// - when the helper is gone, somebody ended it by force (PowerShell does
    ///   on Ctrl+C when it takes the output). Nobody waits for the work then:
    ///   it is cancelled, and ended as by a second Ctrl+C if it doesn't stop.
    ///
    /// To be called before anything has begun: until now Windows ends this
    /// process with the helper, by the helper's job.
    pub fn follow_helper() {
        // PROCESS_BASIC_INFORMATION, whose last field is the parent's number.
        let mut about = [0usize; 6];
        // SAFETY: a live buffer of the size given; plain calls; the handles are new ones and owned here.
        let (helper, pressed, job) = unsafe {
            let size = std::mem::size_of_val(&about) as u32;
            if NtQueryInformationProcess(GetCurrentProcess(), 0, about.as_mut_ptr().cast(), size, std::ptr::null_mut()) != 0 {
                return;
            }
            let id = about[5] as u32;
            let [pressed, job] = [b'c', b'j'].map(|what| crate::shared::name(what, id));
            let own = |h: windows::core::Result<HANDLE>| h.ok().map(|h| OwnedHandle::from_raw_handle(h.0));
            // (The job last: it is there only as long as the helper is, whose
            // number then is no other process's.)
            let (Some(helper), Some(pressed), Some(job)) = (
                own(OpenProcess(PROCESS_SYNCHRONIZE, false, id)),
                own(OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(pressed.as_ptr()))),
                own(OpenJobObjectW(PROCESS_SYNCHRONIZE.0, false, PCWSTR(job.as_ptr()))),
            ) else {
                return;
            };
            (helper, pressed, job)
        };
        // Pressed before this program was there: nothing is to begin.
        if wait_for([&pressed], 0) {
            CANCEL.store(1, Ordering::Release);
        }
        // (With the job's handle held here, the job no longer ends with the
        // helper. No thread: no handle either.)
        let follow = std::thread::Builder::new().spawn(move || {
            let _job = job;
            wait_for([&helper, &pressed], INFINITE);
            CANCEL.store(1, Ordering::Release);
            wait_for([&helper], INFINITE);
            // SAFETY: plain calls for this process. (On a full PC, what little the
            // work does until it stops goes before other programs.)
            unsafe {
                let _ = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS);
                std::thread::sleep(ALONE);
                let _ = TerminateProcess(GetCurrentProcess(), STATUS_CONTROL_C_EXIT.0 as u32);
            }
        });
        if let Ok(follow) = follow {
            // SAFETY: the thread's handle. (It is to be there at once, on a full PC too.)
            let _ = unsafe { SetThreadPriority(HANDLE(follow.as_raw_handle()), THREAD_PRIORITY_TIME_CRITICAL) };
        }
    }
}

#[cfg(unix)]
mod sys {
    use std::ffi::c_int;

    use super::{stop, LazyLock, BEGAN};

    /// The closed window of a terminal, Ctrl+C, and `kill` (the same numbers
    /// on every system).
    const STOPS: [c_int; 3] = [1, 2, 15];
    /// `SIG_DFL` and `SIG_IGN`.
    const DEFAULT: usize = 0;
    const IGNORED: usize = 1;

    extern "C" {
        fn signal(which: c_int, what: usize) -> usize;
        fn raise(which: c_int) -> c_int;
    }

    extern "C" fn on_signal(which: c_int) {
        if stop() {
            // SAFETY: the C library's own calls, which a signal may make. The
            // signal ends the process once this has returned.
            unsafe {
                signal(which, DEFAULT);
                raise(which);
            }
        }
    }

    /// Nothing to do: the streams are there, and the terminal.
    pub fn attach() {}
    pub fn join() {}
    pub fn follow_helper() {}

    /// Ctrl+C sets the cancel flag instead of ending the process: the work
    /// stops at its next check, removes its `.part` file, and the process
    /// exits 4. A second one ends it (`stop`). A signal that whoever started us
    /// has us ignore (`nohup`) stays ignored.
    pub fn catch_ctrl_c() {
        LazyLock::force(&BEGAN);
        for which in STOPS {
            // SAFETY: the C library's own call; `on_signal` does only what a
            // signal may do at any time.
            unsafe {
                if signal(which, on_signal as extern "C" fn(c_int) as usize) == IGNORED {
                    signal(which, IGNORED);
                }
            }
        }
    }
}
