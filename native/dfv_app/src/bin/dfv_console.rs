//! The console helper for Windows (PHASE6_DESIGN 7.4): `dfv_console.exe`
//! beside `dfv_app.exe`, shipped as `Deep Field Viewer.com` beside `Deep Field
//! Viewer.exe`.
//!
//! The program is a window program, and cmd and PowerShell don't wait for one:
//! its text comes after the next prompt, and its exit code is lost. For this
//! small console program they do wait, and they take a `.com` before an `.exe`
//! when the name is typed without its ending. It starts the program with what
//! it was started with itself (the command line as it stands, folder,
//! environment, standard handles), waits, and ends with its exit code. Words
//! that open the viewer hold nothing up: it is started, and this ends.
//!
//! The program is on the same console: it writes there itself, and Ctrl+C
//! reaches it there. This one only outlasts it, and tells it of a Ctrl+C that
//! came before it was there. If this one is ended by force, the program
//! notices and stops (`console::follow_helper`); one that hasn't got so far
//! Windows ends with this one (a job).
//!
//! Exit code 127: the program is missing, or Windows doesn't start it.
//!
//! It is small so that it starts fast: no `fn main` (what the standard library
//! sets up before one), and hardly anything of the library. Linux and macOS
//! don't need it: a terminal there waits for any program.

#![cfg_attr(windows, no_main)]

#[cfg(windows)]
#[path = "../shared.rs"]
mod shared;

#[cfg(not(windows))]
fn main() {
    eprintln!("This helper does nothing on this system: start Deep Field Viewer itself.");
    std::process::exit(127);
}

#[cfg(windows)]
mod helper {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

    use windows::core::{s, w, BOOL, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{GetLastError, ERROR_FILE_NOT_FOUND, HANDLE, STATUS_CONTROL_C_EXIT};
    use windows::Win32::System::Console::{GetStdHandle, SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT, STD_ERROR_HANDLE};
    use windows::Win32::System::JobObjects::{
        CreateJobObjectW, JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    use windows::Win32::System::Threading::{
        CreateEventW, CreateProcessW, GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetPriorityClass, GetProcessId,
        GetStartupInfoW, InitializeProcThreadAttributeList, SetEvent, Sleep, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
        EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTUPINFOEXW,
    };

    use super::shared;

    /// What a shell answers when there is no such program.
    const NOT_STARTED: i32 = 127;

    // (Those that the `windows` crate has no list entry for in Cargo.toml, or
    // whose wrappers there bring in a part of the library.)
    extern "system" {
        fn GetCommandLineW() -> *mut u16;
        fn GetModuleFileNameW(module: *const c_void, to: *mut u16, size: u32) -> u32;
        fn WriteConsoleW(to: HANDLE, text: *const u16, len: u32, written: &mut u32, reserved: *const c_void) -> BOOL;
        fn WriteFile(to: HANDLE, bytes: *const u8, len: u32, written: &mut u32, overlapped: *const c_void) -> BOOL;
        fn GetTickCount64() -> u64;
        fn GetConsoleProcessList(ids: *mut u32, most: u32) -> u32;
        fn FormatMessageW(flags: u32, source: *const c_void, code: u32, language: u32, to: *mut u16, size: u32, names: &[*const u16; 99]) -> u32;
        fn WideCharToMultiByte(page: u32, flags: u32, text: *const u16, len: i32, to: *mut u8, size: i32, other: usize, others: usize) -> i32;
    }

    /// No path and no command line is longer (in Windows' UTF-16).
    const LONGEST: usize = 1 << 15;
    const CP_UTF8: u32 = 65001;

    #[no_mangle]
    extern "C" fn main(_count: i32, _words: *const *const u8) -> i32 {
        // SAFETY: the process's own command line, which ends in a 0 and stays.
        let line = PCWSTR(unsafe { GetCommandLineW() });
        let mut first = [0; LONGEST];
        let (words, letters) = split(unsafe { line.as_wide() }, &mut first);
        let mut program = [0; LONGEST + 12];
        let name = partner(&mut program);
        let ended = if shared::opens_viewer(words, first.get(..letters).unwrap_or_default()) {
            start(&program, None).map(to_the_front)
        } else {
            let job = job();
            // SAFETY: `on_ctrl` may be called at any time from now on, on a thread of its own.
            let _ = unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) };
            job.and_then(|job| start(&program, Some(job))).map(wait)
        };
        ended.unwrap_or_else(|| {
            // SAFETY: a plain call.
            let why = unsafe { GetLastError() };
            say(w!("Deep Field Viewer can't start: "));
            say(PCWSTR(program.as_ptr()));
            if why == ERROR_FILE_NOT_FOUND {
                say(w!(" is missing.\r\n"));
            } else {
                let mut reason = [0; 1000];
                let mut names = [std::ptr::null(); 99];
                // (`black_box` keeps this a loop, which takes 800 bytes less.)
                names.iter_mut().for_each(|to| *to = std::hint::black_box(program.get(name..).unwrap_or(&[0]).as_ptr()));
                // FORMAT_MESSAGE_FROM_SYSTEM, _ARGUMENT_ARRAY: some of Windows'
                // sentences name the program. They end with a new line.
                // SAFETY: a buffer of the size given, and as many names as one can ask for.
                unsafe { FormatMessageW(0x3000, std::ptr::null(), why.0, 0, reason.as_mut_ptr(), 1000, &names) };
                say(w!(": "));
                say(PCWSTR(reason.as_ptr()));
            }
            NOT_STARTED
        })
    }

    /// Put it on stderr: on a console as it is, into a file or a pipe as UTF-8,
    /// like what the program says.
    #[inline(never)]
    fn say(text: PCWSTR) {
        let mut bytes = [0; LONGEST * 3];
        let mut written = 0;
        // SAFETY: a text that ends in a 0, and a buffer of the size given.
        unsafe {
            let len = text.len();
            let Ok(to) = GetStdHandle(STD_ERROR_HANDLE) else { return };
            if !WriteConsoleW(to, text.0, len as u32, &mut written, std::ptr::null()).as_bool() {
                let n = WideCharToMultiByte(CP_UTF8, 0, text.0, len as i32, bytes.as_mut_ptr(), bytes.len() as i32, 0, 0);
                let _ = WriteFile(to, bytes.as_ptr(), n as u32, &mut written, std::ptr::null());
            }
        }
    }

    /// The program this helper is for, by the helper's own place and name:
    /// `X.exe` beside `X.com`, and `dfv_app.exe` beside `dfv_console.exe`.
    /// Its path, ending in a 0, and where its name begins there.
    fn partner(path: &mut [u16; LONGEST + 12]) -> usize {
        // SAFETY: a buffer to write to; no module named: this program's file.
        let len = unsafe { GetModuleFileNameW(std::ptr::null(), path.as_mut_ptr(), LONGEST as u32) } as usize;
        let own = path.get(..len).unwrap_or_default();
        let is_com = own.iter().rev().zip(b"moc.").all(|(&c, &l)| c | 0x20 == l as u16 | 0x20);
        let folder = own.iter().rposition(|&c| c == b'\\' as u16).map_or(0, |i| i + 1);
        let (keep, name) = if is_com { (len.saturating_sub(4), &b".exe\0"[..]) } else { (folder, &b"dfv_app.exe\0"[..]) };
        for (to, &c) in path.iter_mut().skip(keep).zip(name) {
            *to = c as u16;
        }
        folder
    }

    /// How many words a command line has after the program's name, and the
    /// first of them (what isn't ASCII as 255), split as the program's own
    /// `std::env::args_os` splits it: Microsoft's rules for C programs.
    fn split(line: &[u16], first: &mut [u8]) -> (usize, usize) {
        const SPACE: u16 = b' ' as u16;
        const TAB: u16 = b'\t' as u16;
        const QUOTE: u16 = b'"' as u16;
        const BACKSLASH: u16 = b'\\' as u16;
        let mut rest = line.iter().copied().peekable();
        // The program's name: to the first space that no quotes hold.
        let mut quoted = false;
        while let Some(c) = rest.next() {
            match c {
                QUOTE => quoted = !quoted,
                SPACE | TAB if !quoted => break,
                _ => {}
            }
        }
        let (mut words, mut letters) = (0, 0);
        loop {
            while rest.next_if(|&c| c == SPACE || c == TAB).is_some() {}
            if rest.peek().is_none() {
                return (words, letters);
            }
            words += 1;
            let mut say = |c: u16| {
                if let (1, Some(to)) = (words, first.get_mut(letters)) {
                    *to = if c < 128 { c as u8 } else { 255 };
                    letters += 1;
                }
            };
            let mut quoted = false;
            while let Some(c) = rest.next_if(|&c| quoted || (c != SPACE && c != TAB)) {
                match c {
                    BACKSLASH => {
                        let mut n = 1;
                        while rest.next_if_eq(&BACKSLASH).is_some() {
                            n += 1;
                        }
                        // Before a quote two stand for one, and one left over makes it a letter.
                        let before_quote = rest.peek() == Some(&QUOTE);
                        (0..if before_quote { n / 2 } else { n }).for_each(|_| say(BACKSLASH));
                        if before_quote && n % 2 == 1 {
                            rest.next();
                            say(QUOTE);
                        }
                    }
                    // Two quotes inside of quotes are one of the word.
                    QUOTE if quoted && rest.next_if_eq(&QUOTE).is_some() => say(QUOTE),
                    QUOTE => quoted = !quoted,
                    c => say(c),
                }
            }
        }
    }

    /// What the program looks for by this one's process number (`shared::name`):
    /// the event `PRESSED`, and the job to start it in. The job's processes end
    /// when its last handle is closed: with this one, whatever ends it, until
    /// the program has a handle of its own and stops by itself. The job has the
    /// limits on memory of the one this process is in, as the program asks its
    /// own job for them.
    fn job() -> Option<HANDLE> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        // SAFETY: a live struct of the size given. No job named: this process's
        // own; without one the call fails and leaves no limits.
        unsafe {
            let _ = QueryInformationJobObject(None, JobObjectExtendedLimitInformation, (&raw mut limits).cast(), size, None);
            let flags = &mut limits.BasicLimitInformation.LimitFlags;
            *flags = (*flags & (JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_JOB_MEMORY)) | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let [pressed, job] = [b'c', b'j'].map(|what| shared::name(what, GetCurrentProcessId()));
            PRESSED.store(CreateEventW(None, true, false, PCWSTR(pressed.as_ptr())).ok()?.0, Ordering::Release);
            let job = CreateJobObjectW(None, PCWSTR(job.as_ptr())).ok()?;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size).ok()?;
            Some(job)
        }
    }

    /// Start `program` as this one was started: the same command line (its
    /// first word, the program's name, is what was typed), folder, environment,
    /// window state and standard handles. In `job` from its first moment.
    fn start(program: &[u16], job: Option<HANDLE>) -> Option<PROCESS_INFORMATION> {
        let mut info = STARTUPINFOEXW::default();
        let mut made = PROCESS_INFORMATION::default();
        // (One attribute takes 48 bytes.)
        let mut attributes = [0usize; 16];
        // SAFETY: live structs and buffers of the sizes given, all of which last
        // until the process is made. The command line is the process's own
        // copy, which CreateProcessW may write to.
        unsafe {
            GetStartupInfoW(&mut info.StartupInfo);
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            if let Some(job) = &job {
                info.lpAttributeList = LPPROC_THREAD_ATTRIBUTE_LIST(attributes.as_mut_ptr().cast());
                InitializeProcThreadAttributeList(Some(info.lpAttributeList), 1, None, &mut size_of_val(&attributes)).ok()?;
                let list = Some((job as *const HANDLE).cast::<c_void>());
                UpdateProcThreadAttribute(info.lpAttributeList, 0, PROC_THREAD_ATTRIBUTE_JOB_LIST as usize, list, size_of::<HANDLE>(), None, None).ok()?;
            }
            // (A priority above the normal one is not inherited by itself.)
            let flags = EXTENDED_STARTUPINFO_PRESENT | PROCESS_CREATION_FLAGS(GetPriorityClass(GetCurrentProcess()));
            CreateProcessW(PCWSTR(program.as_ptr()), Some(PWSTR(GetCommandLineW())), None, None, true, flags, None, None, &info.StartupInfo, &mut made).ok()?;
        }
        Some(made)
    }

    /// The running program, for `on_ctrl`, and the event that it sets.
    static PROGRAM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static PRESSED: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

    /// Its exit code, once it has ended.
    fn wait(program: PROCESS_INFORMATION) -> i32 {
        PROGRAM.store(program.hProcess.0, Ordering::Release);
        let mut code = 0;
        // SAFETY: the process's handle, which stays open.
        unsafe {
            WaitForSingleObject(program.hProcess, INFINITE);
            let _ = GetExitCodeProcess(program.hProcess, &mut code);
        }
        code as i32
    }

    /// Ctrl+C stops the program, and not this one. The program hears it itself
    /// when it is on the console, and by the event when it isn't (yet: small
    /// work with its output elsewhere never is). There the second one ends it.
    unsafe extern "system" fn on_ctrl(event: u32) -> BOOL {
        static FIRST: AtomicU64 = AtomicU64::new(0);
        // SAFETY: the event's handle, which stays open.
        let _ = unsafe { SetEvent(HANDLE(PRESSED.load(Ordering::Acquire))) };
        if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
            // The console is closed. Windows ends this one when this returns
            // (or doesn't for some seconds), and the program is to end first.
            // SAFETY: a plain call.
            unsafe { Sleep(INFINITE) };
        }
        // SAFETY: plain calls; the program's handle stays open, and the buffer has the size given.
        unsafe {
            let program = HANDLE(PROGRAM.load(Ordering::Acquire));
            let mut there = [0; 1000];
            GetConsoleProcessList(there.as_mut_ptr(), there.len() as u32);
            let now = GetTickCount64();
            let first = FIRST.compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire);
            if first.is_err_and(|first| now - first >= shared::AGAIN) && !there.contains(&GetProcessId(program)) {
                let _ = TerminateProcess(program, STATUS_CONTROL_C_EXIT.0 as u32);
            }
        }
        BOOL(1)
    }

    /// The viewer may come to the front, as it may when the prompt starts it:
    /// this one, which it could have that right from, is gone before it has a
    /// window. user32 is loaded for this alone.
    fn to_the_front(viewer: PROCESS_INFORMATION) -> i32 {
        // SAFETY: a system DLL and its documented function.
        unsafe {
            let user32 = LoadLibraryExW(w!("user32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32);
            if let Some(allow) = user32.ok().and_then(|m| GetProcAddress(m, s!("AllowSetForegroundWindow"))) {
                let allow: unsafe extern "system" fn(u32) -> BOOL = std::mem::transmute(allow);
                let _ = allow(viewer.dwProcessId);
            }
        }
        0
    }
}
