//! The console helper (`src/bin/dfv_console.rs`, PHASE6_DESIGN 7.4), as cmd and
//! PowerShell use it: they wait, read its exit code, and have the text before
//! their next line.
//!
//! Nothing here comes on the screen. Every console is a pseudo-console of the
//! test's own, or has no window (CREATE_NO_WINDOW), and what is pressed there
//! reaches nobody else. Words that would open the viewer never meet the real
//! program: beside the helper there is then this test program's own file, which
//! tells how it was started, and ends (`stand_in`).
#![cfg(windows)]

#[path = "../../dfv_engine/tests/common/tries.rs"]
mod tries;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{FILETIME, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{GetFileType, PIPE_ACCESS_OUTBOUND};
use windows::Win32::System::Console::{
    AttachConsole, ClosePseudoConsole, CreatePseudoConsole, GetStdHandle, SetConsoleCtrlHandler, ATTACH_PARENT_PROCESS, COORD, HPCON,
    STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_TYPE_BYTE};
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentProcess, GetExitCodeProcess, GetPriorityClass, GetProcessTimes, GetStartupInfoW,
    InitializeProcThreadAttributeList, OpenEventW, OpenProcess, ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, HIGH_PRIORITY_CLASS, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW, SYNCHRONIZATION_SYNCHRONIZE,
};

#[path = "../src/shared.rs"]
mod shared;

const HELPER: &str = env!("CARGO_BIN_EXE_dfv_console");
const APP: &str = env!("CARGO_BIN_EXE_dfv_app");
const CTRL_C: &str = "\u{3}";

// --- The stand-in for the program -------------------------------------------

/// This file's name when it stands beside the helper as its program.
const STAND_IN: &str = "Stand In \u{fc} 100% & (x)^";

/// Started as the stand-in, this is no test program: what comes before `main`
/// tells how it was started, and ends it.
#[used]
#[link_section = ".CRT$XCU"]
static BEFORE_MAIN: extern "C" fn() = {
    extern "C" fn stand_in() {
        if std::env::current_exe().is_ok_and(|p| p.file_stem().is_some_and(|n| n == STAND_IN)) {
            tell();
        }
    }
    stand_in
};

extern "system" {
    fn GetCommandLineW() -> *const u16;
}

/// What the stand-in was started with, into the file `DFV_SAYS`; then it waits
/// `DFV_SLEEP` milliseconds and ends with `DFV_CODE`. After `DFV_JOIN`
/// milliseconds, if that is set, it is on the console first: from then on
/// Ctrl+C ends it with 4, when it has tidied up.
fn tell() -> ! {
    let var = |name: &str| std::env::var_os(name);
    let number = |name: &str| var(name).and_then(|v| v.to_str()?.parse::<u64>().ok()).unwrap_or(0);
    let words: Vec<OsString> = std::env::args_os().skip(1).collect();
    let first = words.first().map_or(&b""[..], |w| w.as_encoded_bytes());
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let mut start = STARTUPINFOEXW::default().StartupInfo;
    let text = |v: Option<OsString>| v.map(|v| v.encode_wide().collect::<Vec<_>>());
    // SAFETY: plain calls with live structs of the sizes given; the command line ends in a 0.
    let (line, handles, priority) = unsafe {
        let size = std::mem::size_of_val(&limits) as u32;
        let _ = QueryInformationJobObject(None, JobObjectExtendedLimitInformation, (&raw mut limits).cast(), size, None);
        GetStartupInfoW(&mut start);
        let handles = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|which| GetStdHandle(which).map_or(99, |h| GetFileType(h).0));
        (PCWSTR(GetCommandLineW()).as_wide().to_vec(), handles, GetPriorityClass(GetCurrentProcess()))
    };
    let mut told = format!("line {line:?}\nviewer {}\n", shared::opens_viewer(words.len(), first));
    told += &format!("folder {:?}\nvariable {:?}\n", std::env::current_dir(), text(var("DFV_ODD")));
    told += &format!("handles {handles:?} {:?}\npriority {priority} show {} {}\n", var("DFV_READ").map(|_| std::io::read_to_string(std::io::stdin())), start.dwFlags.0, start.wShowWindow);
    told += &format!("memory {}\n", limits.ProcessMemoryLimit);
    if handles[1] != 0 {
        // (Now: nobody waits for the end of a viewer.)
        let _ = std::io::stdout().write_all(b"[out]").and_then(|_| std::io::stdout().flush());
    }
    if handles[2] != 0 {
        let _ = std::io::stderr().write_all(b"[err]");
    }
    if var("DFV_JOIN").is_some() {
        unsafe extern "system" fn stop(_: u32) -> BOOL {
            std::thread::sleep(Duration::from_millis(300));
            std::process::exit(4);
        }
        std::thread::sleep(Duration::from_millis(number("DFV_JOIN")));
        // SAFETY: plain calls; `stop` may be called at any time.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS).unwrap();
            SetConsoleCtrlHandler(Some(stop), true).unwrap();
        }
    }
    let says = PathBuf::from(var("DFV_SAYS").expect("DFV_SAYS"));
    std::fs::write(says.with_extension("new"), told).unwrap();
    std::fs::rename(says.with_extension("new"), &says).unwrap();
    std::thread::sleep(Duration::from_millis(number("DFV_SLEEP")));
    std::process::exit(number("DFV_CODE") as u32 as i32);
}

/// Wait for what the stand-in tells.
fn told(says: &Path) -> String {
    let began = Instant::now();
    loop {
        if let Ok(told) = std::fs::read_to_string(says) {
            return told;
        }
        assert!(!tries::over(began, Duration::from_secs(60)), "the stand-in told nothing");
        std::thread::sleep(Duration::from_millis(2));
    }
}

// --- Folders and pictures ----------------------------------------------------

/// What is told `both` through the helper and without it: the same. (The
/// priority that both are given is this process's own, which another test may
/// change between the two: `tries::First`.)
fn as_without<T: PartialEq + std::fmt::Debug>(what: &str, mut both: impl FnMut() -> (T, T)) -> T {
    tries::tried(what, 1, || {
        let (through, without) = both();
        if through == without { Ok(through) } else { Err(tries::raced(format!("{through:?}, without it {without:?}"))) }
    })
}

/// A folder of its own for each test, with the helper as `NAME.com` and `program` as `NAME.exe`.
fn beside(test: &str, name: &str, program: &Path) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("dfv-console-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let helper = dir.join(format!("{name}.com"));
    std::fs::copy(HELPER, &helper).unwrap();
    std::fs::copy(program, dir.join(format!("{name}.exe"))).unwrap();
    (dir, helper)
}

/// The helper beside the stand-in, which is a window program like the real one.
fn with_stand_in(test: &str) -> (PathBuf, PathBuf) {
    let (dir, helper) = beside(test, STAND_IN, &std::env::current_exe().unwrap());
    let program = helper.with_extension("exe");
    let mut bytes = std::fs::read(&program).unwrap();
    let header = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
    assert_eq!((&bytes[header..header + 4], bytes[header + 0x5c]), (&b"PE\0\0"[..], 3));
    bytes[header + 0x5c] = 2;
    std::fs::write(&program, bytes).unwrap();
    (dir, helper)
}

/// A folder in the test's folder is all that's left of a test that passed; it is removed.
fn done(dir: &Path) {
    // (A program that has just ended may hold its file a moment longer.)
    for _ in 0..50 {
        if std::fs::remove_dir_all(dir).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn picture(path: &Path, w: usize, h: usize) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut data = format!("P6\n{w} {h}\n255\n").into_bytes();
    data.extend((0..w * h * 3).map(|i| ((i / 3 % w / 3 + i / 3 / w * 2 + i % 3 * 40) ^ (i * 7 / 11 % 5)) as u8));
    std::fs::write(path, data).unwrap();
}

/// 8 pictures in `in`, whose conversion takes some seconds.
fn eight(dir: &Path) {
    picture(&dir.join("in/0.ppm"), 5000, 4000);
    for n in 1..8 {
        std::fs::copy(dir.join("in/0.ppm"), dir.join(format!("in/{n}.ppm"))).unwrap();
    }
}

fn parts(dir: &Path) -> usize {
    std::fs::read_dir(dir).map_or(0, |d| d.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".part")).count())
}

// --- Processes and consoles --------------------------------------------------

/// A running process.
struct Process {
    handle: OwnedHandle,
    /// Its first one, when it was started here.
    thread: Option<OwnedHandle>,
    id: u32,
}

impl Process {
    fn raw(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    /// Its exit code once it has ended by itself; None: it hangs. For what no mark
    /// is meant by: `most` counts only while the PC is quiet (`tries::over`).
    fn ends(&self, most: Duration) -> Option<u32> {
        let began = Instant::now();
        loop {
            let code = self.ended(Duration::from_millis(20));
            if code.is_some() || tries::over(began, most) {
                return code;
            }
        }
    }

    /// Its exit code, or None when it still runs after `most`.
    fn ended(&self, most: Duration) -> Option<u32> {
        let mut code = 0;
        // SAFETY: an open handle and a live number.
        unsafe {
            if WaitForSingleObject(self.raw(), most.as_millis() as u32) != WAIT_OBJECT_0 {
                return None;
            }
            let _ = GetExitCodeProcess(self.raw(), &mut code);
        }
        Some(code)
    }

    fn runs(&self) -> bool {
        self.ended(Duration::ZERO).is_none()
    }

    /// When it was made, by Windows' clock.
    fn made(&self) -> u64 {
        let mut times = [FILETIME::default(); 4];
        let [made, ended, kernel, user] = &mut times;
        // SAFETY: an open handle and four live structs.
        unsafe { GetProcessTimes(self.raw(), made, ended, kernel, user) }.unwrap();
        (times[0].dwHighDateTime as u64) << 32 | times[0].dwLowDateTime as u64
    }

    fn kill(&self) {
        // SAFETY: an open handle.
        let killed = unsafe { TerminateProcess(self.raw(), 1) };
        // (One that has ended by itself can't be, nor one that is just ending.)
        assert!(killed.is_ok() || self.ends(Duration::from_secs(10)).is_some(), "{killed:?}");
    }
}

/// The process that `parent` started, if it is there now.
fn child_now(parent: &Process) -> Option<Process> {
    // SAFETY: a live struct that says its size, and handles that are closed when dropped.
    unsafe {
        let all = OwnedHandle::from_raw_handle(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).unwrap().0);
        let all = HANDLE(all.as_raw_handle());
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(all, &mut entry);
        while more.is_ok() {
            // (A console without a window has a host, which its first process seems to have started.)
            let host = entry.szExeFile.starts_with(&"conhost.exe\0".encode_utf16().collect::<Vec<_>>());
            if entry.th32ParentProcessID == parent.id && !host {
                let asked = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
                if let Ok(h) = OpenProcess(asked, false, entry.th32ProcessID) {
                    let child = Process { handle: OwnedHandle::from_raw_handle(h.0), thread: None, id: entry.th32ProcessID };
                    // (An older one is the child of a process that is gone, and whose number `parent` got.)
                    if child.made() >= parent.made() {
                        return Some(child);
                    }
                }
            }
            more = Process32NextW(all, &mut entry);
        }
    }
    None
}

/// The process that `parent` started, once there is one. Or how `parent` ended without one.
fn child_or_not(parent: &Process) -> Result<Process, String> {
    let began = Instant::now();
    loop {
        let ended = parent.ended(Duration::ZERO);
        if let Some(child) = child_now(parent) {
            return Ok(child);
        }
        if ended.is_some() || tries::over(began, Duration::from_secs(60)) {
            return Err(format!("{} started nothing in {:?}, exit code {ended:x?}", parent.id, began.elapsed()));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn child_of(parent: &Process) -> Process {
    child_or_not(parent).unwrap_or_else(|e| panic!("{e}"))
}

/// Where a process is started: on this console, or as these flags say.
enum On {
    Console(HPCON),
    Flags(PROCESS_CREATION_FLAGS),
}

/// Start `line`, by the file `app` if it is given, in `dir`, with these more
/// variables. It has no standard handles but its console's.
fn start(app: Option<&Path>, line: &[u16], dir: &Path, on: On, more: &[(&str, &str)]) -> Process {
    let wide = |s: &Path| s.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let app = app.map(wide);
    let dir = wide(dir);
    let mut line: Vec<u16> = line.iter().copied().chain([0]).collect();
    let mut variables: Vec<u16> = Vec::new();
    for (name, value) in std::env::vars_os().filter(|(n, _)| !more.iter().any(|m| n.eq_ignore_ascii_case(m.0))).chain(more.iter().map(|m| (m.0.into(), m.1.into()))) {
        variables.extend(name.encode_wide().chain([b'=' as u16]).chain(value.encode_wide()).chain([0]));
    }
    variables.push(0);
    let mut info = STARTUPINFOEXW::default();
    info.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    let mut attributes = [0usize; 16];
    let mut made = PROCESS_INFORMATION::default();
    let mut flags = CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
    // SAFETY: live structs and buffers of the sizes given, all of which last until the process is made.
    unsafe {
        // (None: else it would have this program's own.)
        info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        match &on {
            On::Flags(more) => flags |= *more,
            On::Console(console) => {
                info.lpAttributeList = LPPROC_THREAD_ATTRIBUTE_LIST(attributes.as_mut_ptr().cast());
                InitializeProcThreadAttributeList(Some(info.lpAttributeList), 1, None, &mut std::mem::size_of_val(&attributes)).unwrap();
                let (which, size) = (PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, std::mem::size_of::<HPCON>());
                UpdateProcThreadAttribute(info.lpAttributeList, 0, which, Some(console.0 as *const _), size, None, None).unwrap();
            }
        }
        let app = app.as_ref().map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr()));
        let (line, variables) = (Some(PWSTR(line.as_mut_ptr())), Some(variables.as_ptr().cast()));
        CreateProcessW(app, line, None, None, false, flags, variables, PCWSTR(dir.as_ptr()), &info.StartupInfo, &mut made).unwrap();
        Process {
            handle: OwnedHandle::from_raw_handle(made.hProcess.0),
            thread: Some(OwnedHandle::from_raw_handle(made.hThread.0)),
            id: made.dwProcessId,
        }
    }
}

/// A console without a window, and what runs there.
struct Console {
    console: HPCON,
    keys: std::io::PipeWriter,
    shown: Arc<Mutex<Vec<u8>>>,
    process: Process,
}

impl Console {
    fn new(line: &str, dir: &Path, more: &[(&str, &str)]) -> Console {
        let (keys_in, keys) = std::io::pipe().unwrap();
        let (mut shown_out, shown_in) = std::io::pipe().unwrap();
        // SAFETY: pipes that last until the console has its own handles of them. (Who
        // started this program may have had it ignore Ctrl+C, and its children too.)
        let console = unsafe {
            let _ = SetConsoleCtrlHandler(None, false);
            CreatePseudoConsole(COORD { X: 250, Y: 200 }, HANDLE(keys_in.as_raw_handle()), HANDLE(shown_in.as_raw_handle()), 0).unwrap()
        };
        let shown = Arc::new(Mutex::new(Vec::new()));
        let to = shown.clone();
        std::thread::spawn(move || {
            let mut some = [0; 4096];
            while let Ok(n @ 1..) = shown_out.read(&mut some) {
                to.lock().unwrap().extend(&some[..n]);
            }
        });
        let process = start(None, &line.encode_utf16().collect::<Vec<_>>(), dir, On::Console(console), more);
        Console { console, keys, shown, process }
    }

    fn press(&self, keys: &str) {
        (&self.keys).write_all(keys.as_bytes()).unwrap();
    }

    /// What it showed so far, without the colours and the moves of the cursor.
    fn shown(&self) -> String {
        let bytes = self.shown.lock().unwrap().clone();
        let text = String::from_utf8_lossy(&bytes);
        let mut plain = String::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match (c, chars.peek()) {
                ('\u{1b}', Some('[')) => {
                    chars.next();
                    let mut number = String::new();
                    let end = chars.by_ref().find(|&c| {
                        number.push(c);
                        ('@'..='~').contains(&c)
                    });
                    // (Empty columns are jumped over; a place in another line is a new line.)
                    match end {
                        Some('C') => plain.extend(std::iter::repeat_n(' ', number.trim_end_matches('C').parse().unwrap_or(1))),
                        Some('H') => plain.push('\n'),
                        _ => {}
                    }
                }
                ('\u{1b}', Some(']')) => while chars.next().is_some_and(|c| c != '\u{7}' && c != '\u{1b}') {},
                ('\u{1b}', _) => drop(chars.next()),
                _ => plain.push(c),
            }
        }
        plain
    }

    /// Wait until it shows `text`.
    fn wait_for(&self, text: &str) -> String {
        let began = Instant::now();
        loop {
            let shown = self.shown();
            if shown.contains(text) {
                return shown;
            }
            assert!(!tries::over(began, Duration::from_secs(60)), "never shown: {text}\n{shown}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The window is closed: everything there is told so, and ended after 5 s.
    fn close(&self) {
        // SAFETY: closed once: `drop` doesn't.
        unsafe { ClosePseudoConsole(self.console) };
    }

    /// Its exit code and all it showed.
    fn end(self) -> (u32, String) {
        let code = self.process.ends(Duration::from_secs(120));
        // (What was written last is shown a moment later.)
        std::thread::sleep(Duration::from_millis(200));
        let shown = self.shown();
        self.close();
        (code.unwrap_or_else(|| panic!("it goes on and on\n{shown}")), shown)
    }
}

/// `parts` stand in `text` one after the other.
fn in_order(text: &str, parts: &[&str]) {
    let mut from = 0;
    for part in parts {
        let at = text[from..].find(part);
        from += at.unwrap_or_else(|| panic!("{part:?} isn't there, or too early, in:\n{text}")) + part.len();
    }
}

// --- cmd and PowerShell -------------------------------------------------------

/// What both shells run: the words, the last of what comes on the console, the exit code.
const COMMANDS: [(&str, &str, u32); 6] = [
    ("--help", "4 cancelled.", 0),
    ("--version", "(dfv_core ", 0),
    ("convert p.ppm o.png", "Saved o.png", 0),
    ("convert nothere.ppm x.png", "drive unplugged.", 1),
    ("convert", "convert needs a picture to read", 2),
    ("info p.ppm", "PPM, 9 x 9 px", 0),
];

/// Each text before the script's next line, which has the exit code.
fn texts_and_codes(shown: &str) {
    let codes: Vec<String> = COMMANDS.iter().enumerate().map(|(n, c)| format!("code {n} is {}", c.2)).collect();
    in_order(shown, &COMMANDS.iter().zip(&codes).flat_map(|(c, code)| [c.1, code.as_str()]).collect::<Vec<_>>());
}

const NAME: &str = "Deep Field Viewer";

/// The real program, and a picture.
fn with_the_program(test: &str) -> PathBuf {
    let (dir, _) = beside(test, NAME, Path::new(APP));
    picture(&dir.join("p.ppm"), 9, 9);
    dir
}

fn read(path: PathBuf) -> String {
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
    // (PowerShell 5.1 writes UTF-16.)
    match bytes.strip_prefix(b"\xff\xfe") {
        Some(wide) => String::from_utf16_lossy(&wide.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()),
        None => String::from_utf8_lossy(&bytes).into_owned(),
    }
}

#[test]
fn a_cmd_script() {
    let dir = with_the_program("cmd");
    let mut script = String::from("@echo off\r\n");
    for (n, (words, ..)) in COMMANDS.iter().enumerate() {
        script += &format!("\"%~dp0{NAME}\" {words}\r\necho code {n} is %ERRORLEVEL%\r\n");
    }
    let this = format!("\"%~dp0{NAME}\"");
    script += &format!(
        "{this} --version && echo and: yes || echo and: wrong\r\n\
         {this} convert && echo or: wrong || echo or: yes\r\n\
         {this} --version | findstr /c:\"(dfv_core\" > piped.txt\r\n\
         for /f \"delims=\" %%v in ('\"{this} --version\"') do echo caught: %%v\r\n\
         {this} --help > help.txt\r\n\
         {this} convert nothere.ppm x.png > out.txt 2> err.txt\r\n\
         echo code after files is %ERRORLEVEL%\r\n\
         exit /b 7\r\n"
    );
    std::fs::write(dir.join("a script.cmd"), script).unwrap();
    let (code, shown) = Console::new("cmd.exe /d /c \"\".\\a script.cmd\"\"", &dir, &[]).end();
    assert_eq!(code, 7, "{shown}");
    texts_and_codes(&shown);
    in_order(&shown, &["code 5", "(dfv_core ", "and: yes", "convert needs", "or: yes", "caught: dfv_app ", "code after files is 1"]);
    assert!(!shown.contains(": wrong"), "{shown}");
    assert!(read(dir.join("piped.txt")).contains("(dfv_core "));
    assert!(read(dir.join("help.txt")).ends_with("4 cancelled.\n"));
    assert_eq!(read(dir.join("out.txt")), "");
    assert!(read(dir.join("err.txt")).starts_with("Can't open nothere.ppm:"));
    done(&dir);
}

/// Typed at the prompt, where cmd waits for no window program at all (in a
/// script it does).
#[test]
fn at_cmds_prompt() {
    let dir = with_the_program("prompt");
    let console = Console::new("cmd.exe /d /k prompt ready$G", &dir, &[]);
    console.wait_for("ready>");
    for (n, (words, ..)) in COMMANDS.iter().enumerate() {
        console.press(&format!("\".\\{NAME}\" {words}\recho code {n} is %ERRORLEVEL%\r"));
    }
    console.press("exit 7\r");
    let (code, shown) = console.end();
    assert_eq!(code, 7, "{shown}");
    texts_and_codes(&shown);
    done(&dir);
}

fn powershell(shell: &str, more: &str) {
    let dir = with_the_program(shell.trim_end_matches(".exe"));
    let mut script = format!("$this = Join-Path $PSScriptRoot '{NAME}'\r\n");
    for (n, (words, ..)) in COMMANDS.iter().enumerate() {
        script += &format!("& $this {words}\r\n\"code {n} is $LASTEXITCODE\"\r\n");
    }
    script += "& $this --version; if ($?) { 'and: yes' } else { 'and: wrong' }\r\n\
               & $this convert; if ($?) { 'or: wrong' } else { 'or: yes' }\r\n\
               & $this --version | ForEach-Object { \"piped: $_\" }\r\n\
               $caught = & $this --version; \"caught: $caught\"\r\n\
               & $this --help > help.txt\r\n\
               & $this convert nothere.ppm x.png > out.txt 2> err.txt\r\n\
               \"code after files is $LASTEXITCODE\"\r\n";
    script += more;
    script += "exit 7\r\n";
    std::fs::write(dir.join("a script.ps1"), script).unwrap();
    let (code, shown) = Console::new(&format!("{shell} -NoLogo -NoProfile -ExecutionPolicy Bypass -File \"a script.ps1\""), &dir, &[]).end();
    assert_eq!(code, 7, "{shown}");
    texts_and_codes(&shown);
    in_order(&shown, &["code 5", "(dfv_core ", "and: yes", "convert needs", "or: yes", "piped: dfv_app ", "caught: dfv_app ", "code after files is 1"]);
    if !more.is_empty() {
        in_order(&shown, &["code after files", "(dfv_core ", "and7: yes", "convert needs", "or7: yes"]);
    }
    assert!(!shown.contains(": wrong"), "{shown}");
    assert!(read(dir.join("help.txt")).trim_end().ends_with("4 cancelled."));
    assert_eq!(read(dir.join("out.txt")), "");
    assert!(read(dir.join("err.txt")).contains("Can't open nothere.ppm:"));
    done(&dir);
}

#[test]
fn a_powershell_script() {
    powershell("powershell.exe", "");
}

fn has_powershell_7() -> bool {
    std::env::split_paths(&std::env::var_os("PATH").unwrap()).any(|p| p.join("pwsh.exe").is_file())
}

#[test]
fn a_powershell_7_script() {
    if has_powershell_7() {
        powershell("pwsh.exe", "& $this --version && 'and7: yes' || 'and7: wrong'\r\n& $this convert && 'or7: wrong' || 'or7: yes'\r\n");
    } else {
        println!("PowerShell 7 isn't on this machine: skipped");
    }
}

// --- The program is started as the helper was ---------------------------------

/// Pseudo-random numbers, the same in every run of one seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as usize % sides
    }
}

/// A command line after the program's name: quotes, backslashes, spaces, and
/// what else shells and names have, words of the grammar among them.
fn random_line(dice: &mut Dice) -> Vec<u16> {
    const BITS: [&str; 35] = [
        " ", " ", "  ", "\t", "\"", "\"", "\"\"", "\\", "\\\\", "\\\"", "\\\\\"", "\"\"\"", "convert", "info", "decode", "formats", "thumbnails", "-", "--help", "--",
        "%PATH%", "^", "&", "|", "<>", "*.*", "a", "photo.jpg", "C:\\a b\\", "'", "\u{fc}\u{df}", "\u{4e2d}\u{6587}", "\u{1f600}", "\u{a0}", "@x",
    ];
    let mut line = Vec::new();
    let most = [3, 8, 20, 60][dice.roll(4)];
    for _ in 0..dice.roll(most + 1) {
        match dice.roll(20) {
            0 => line.push(0xd800 + dice.roll(0x800) as u16),
            1 => line.push(1 + dice.roll(0xd7ff) as u16),
            _ => line.extend(BITS[dice.roll(BITS.len())].encode_utf16()),
        }
    }
    line
}

/// The stand-in's own look at the same line says whether the viewer would open.
/// Then the helper doesn't wait (0), else it gives the program's code (77).
#[test]
fn command_lines_arrive_as_they_are() {
    let (dir, helper) = with_stand_in("lines");
    let name = |s: String| s.encode_utf16().collect::<Vec<u16>>();
    let quoted = name(format!("\"{}\"", helper.display()));
    // How the helper's own name may stand there: anything, as Windows gets its file apart from it.
    let names = [quoted.clone(), quoted, name("\"Deep Field Viewer\"".into()), name("x".into()), name("a\" b\"c".into()), name("\"open".into()), vec![]];
    let long = |c: &str, n: usize| (" convert ".to_owned() + &c.repeat(n)).encode_utf16().take(32_766 - names[0].len()).collect::<Vec<u16>>();
    let most = std::env::var("DFV_LINES").ok().and_then(|n| n.parse().ok()).unwrap_or(240);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let opened = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if n >= most {
                    return;
                }
                let mut dice = Dice(0x9e37_79b9_7f4a_7c15 ^ (n as u64 + 1).wrapping_mul(0xd134_2543_de82_ef95));
                let mut line = names[dice.roll(names.len())].clone();
                match n {
                    0 => line = [names[0].clone(), long("x", 40_000)].concat(),
                    1 => line = [names[0].clone(), long("\u{1f600} ", 20_000)].concat(),
                    2 => line = [names[0].clone(), long("\"\\", 20_000)].concat(),
                    3 => line = [names[0].clone(), vec![b' ' as u16; 32_000]].concat(),
                    _ => {
                        line.push(b' ' as u16);
                        line.extend(random_line(&mut dice));
                    }
                }
                let says = dir.join(format!("says{n}"));
                let run = start(Some(&helper), &line, &dir, On::Flags(CREATE_NO_WINDOW), &[("DFV_SAYS", says.to_str().unwrap()), ("DFV_CODE", "77")]);
                let code = run.ends(Duration::from_secs(60)).expect("it ends");
                let told = told(&says);
                assert!(told.starts_with(&format!("line {line:?}\n")), "{n}: {line:?}\n{told}");
                let opens = told.contains("\nviewer true\n");
                assert_eq!(code, if opens { 0 } else { 77 }, "{n}: {:?}", String::from_utf16_lossy(&line));
                opened.fetch_add(opens as usize, std::sync::atomic::Ordering::Relaxed);
                let _ = std::fs::remove_file(says);
            });
        }
    });
    let opened = opened.into_inner();
    println!("{most} lines, {opened} for the viewer");
    assert!(opened * 10 > most && opened * 10 < most * 9, "{opened} of {most}: too one-sided");
    done(&dir);
}

/// Folder, environment, standard handles, priority and window state: started
/// through the helper it finds what it finds without it.
#[test]
fn it_is_started_as_the_helper_was() {
    let (dir, helper) = with_stand_in("as-is");
    let program = helper.with_extension("exe");
    let folder = dir.join("a folder \u{4e2d}");
    std::fs::create_dir(&folder).unwrap();
    let odd = OsString::from_wide(&[0x61, 0xd83d, 0x20, 0x4e2d, 0x3d, 0x25, 0x62, 0x25]);
    let file = |name: &str| Stdio::from(std::fs::File::create(dir.join(name)).unwrap());
    let input = || Stdio::from(std::fs::File::open(dir.join("input")).unwrap());
    std::fs::write(dir.join("input"), "read this").unwrap();
    for words in ["convert \"a  b\"", "photo.jpg"] {
        let run = |exe: &Path, kind: usize| {
            let says = dir.join("says");
            let _ = std::fs::remove_file(&says);
            let mut c = Command::new(exe);
            c.raw_arg(words).current_dir(&folder).env("DFV_ODD", &odd).env("DFV_SAYS", &says).creation_flags(CREATE_NO_WINDOW.0);
            match kind {
                0 => drop(c.stdin(input()).stdout(file("out")).stderr(file("err")).env("DFV_READ", "1")),
                1 => drop(c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).env("DFV_READ", "1")),
                2 => drop(c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())),
                _ => drop(c.stdin(input()).stdout(Stdio::piped()).stderr(file("err")).creation_flags((CREATE_NO_WINDOW | HIGH_PRIORITY_CLASS).0)),
            }
            let mut child = c.spawn().unwrap();
            if let Some(mut to) = child.stdin.take() {
                to.write_all(b"through a pipe").unwrap();
            }
            // (The pipes end when the program has, however long the helper stays.)
            let out = child.wait_with_output().unwrap();
            let all = format!("{} {}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
            let mut told = told(&says);
            if kind == 0 {
                told += &format!("{}{}", read(dir.join("out")), read(dir.join("err")));
            }
            // (The first word is the file it was started by.)
            let (line, told) = told.split_once('\n').unwrap();
            assert!(line.starts_with("line "));
            (told.to_owned(), all)
        };
        for kind in 0..4 {
            let through = as_without(&format!("{words} {kind}"), || (run(&helper, kind), run(&program, kind)));
            assert!(through.0.contains("a folder \u{4e2d}") && through.0.contains(&format!("{:?}", Some(odd.encode_wide().collect::<Vec<_>>()))), "{through:?}");
            match kind {
                0 => assert!(through.0.contains("handles [1, 1, 1] Some(Ok(\"read this\"))") && through.0.ends_with("[out][err]"), "{through:?}"),
                1 => assert!(through.0.contains("handles [3, 3, 3] Some(Ok(\"through a pipe\"))") && through.1.starts_with("[out] [err]"), "{through:?}"),
                2 => assert!(through.0.contains("handles [2, 2, 2]"), "{through:?}"),
                _ => assert!(through.0.contains("handles [1, 3, 1]") && through.0.contains("priority 128 "), "{through:?}"),
            }
        }
    }
    done(&dir);
}

/// On a console, with some of the handles elsewhere: as without the helper. cmd
/// starts both. Without a console and without handles, too.
#[test]
fn it_has_the_handles_that_cmd_gives() {
    let (dir, helper) = with_stand_in("handles");
    std::fs::write(dir.join("input"), "read this").unwrap();
    for words in ["convert x", "photo.jpg"] {
        let mut seen = Vec::new();
        for elsewhere in ["", "> out", "2> err", "> out 2>&1", "< input", "< input > out 2> err", "> nul"] {
            let run = |ending: &str| {
                let says = dir.join(format!("says{ending}"));
                let _ = std::fs::remove_file(&says);
                let line = format!("cmd.exe /d /c \"\"{}\" {words} {elsewhere}\"", helper.with_extension(ending).display());
                let console = Console::new(&line, &dir, &[("DFV_SAYS", says.to_str().unwrap()), ("DFV_CODE", "77")]);
                let told = told(&says);
                let (code, _) = console.end();
                (told.split_once('\n').unwrap().1.to_owned(), code)
            };
            let through = as_without(&format!("{words} {elsewhere}"), || {
                let (through, without) = (run("com"), run("exe"));
                ((through.0.clone(), through.1), (without.0, through.1))
            });
            assert_eq!(through.1, if words == "convert x" { 77 } else { 0 }, "{words} {elsewhere}");
            seen.push(through.0.lines().find(|l| l.starts_with("handles")).unwrap().to_owned());
        }
        println!("{words}: {seen:?}");
        let run = |ending: &str| {
            let says = dir.join("says");
            let _ = std::fs::remove_file(&says);
            let line: Vec<u16> = format!("x {words}").encode_utf16().collect();
            start(Some(&helper.with_extension(ending)), &line, &dir, On::Flags(DETACHED_PROCESS), &[("DFV_SAYS", says.to_str().unwrap())]);
            told(&says)
        };
        assert_eq!(run("com"), run("exe"));
    }
    done(&dir);
}

#[test]
fn every_exit_code_comes_back() {
    let (dir, helper) = with_stand_in("codes");
    for code in [0u32, 1, 2, 3, 4, 5, 127, 259, 65536, 0x4001_0004, 0x8000_0000, 0xc000_0005, 0xc000_013a, 0xc000_0409, u32::MAX] {
        let line: Vec<u16> = "x info y".encode_utf16().collect();
        let more = [("DFV_SAYS", dir.join("says").to_str().unwrap().to_owned()), ("DFV_CODE", code.to_string())];
        let more = [(more[0].0, more[0].1.as_str()), (more[1].0, more[1].1.as_str())];
        let run = start(Some(&helper), &line, &dir, On::Flags(CREATE_NO_WINDOW), &more);
        assert_eq!(run.ends(Duration::from_secs(60)), Some(code));
    }
    done(&dir);
}

/// The viewer's words don't hold up the prompt, and what they opened runs on.
#[test]
fn the_viewer_is_not_waited_for() {
    let (dir, helper) = with_stand_in("viewer");
    let mut times = Vec::new();
    for words in ["", "photo.jpg", "\"C:\\my pictures\\convert\"", "Convert", ""] {
        let says = dir.join("says");
        let line: Vec<u16> = format!("x {words}").encode_utf16().collect();
        tries::tried(words, 1, || {
            let _ = std::fs::remove_file(&says);
            let began = Instant::now();
            let run = start(Some(&helper), &line, &dir, On::Flags(CREATE_NO_WINDOW), &[("DFV_SAYS", says.to_str().unwrap()), ("DFV_SLEEP", "60000")]);
            let code = run.ended(Duration::from_secs(20));
            let viewer = child_of(&run);
            if code.is_none() {
                run.kill();
                viewer.kill();
                return Err("the prompt isn't back after 20 s".to_string());
            }
            assert_eq!(code, Some(0), "{words}");
            times.push(began.elapsed());
            told(&says);
            assert_eq!(viewer.ended(Duration::from_millis(300)), None, "{words}: it ended with the helper");
            viewer.kill();
            Ok(())
        });
    }
    println!("back after {times:?}");
    done(&dir);
}

/// The program is held to what its caller may use, and asks its own job for it.
#[test]
fn a_limit_on_memory_holds_for_the_program_too() {
    let (dir, helper) = with_stand_in("limit");
    let says = dir.join("says");
    let line: Vec<u16> = "x convert y".encode_utf16().collect();
    let run = start(Some(&helper), &line, &dir, On::Flags(CREATE_NO_WINDOW | CREATE_SUSPENDED), &[("DFV_SAYS", says.to_str().unwrap())]);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
    limits.ProcessMemoryLimit = 500 << 20;
    // SAFETY: a live struct of the size given, and open handles.
    let _job = unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, None).unwrap().0);
        let h = HANDLE(job.as_raw_handle());
        let size = std::mem::size_of_val(&limits) as u32;
        SetInformationJobObject(h, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size).unwrap();
        AssignProcessToJobObject(h, run.raw()).unwrap();
        ResumeThread(HANDLE(run.thread.as_ref().unwrap().as_raw_handle()));
        job
    };
    assert_eq!(run.ends(Duration::from_secs(60)), Some(0));
    assert!(told(&says).contains(&format!("\nmemory {}\n", 500 << 20)), "{}", told(&says));
    done(&dir);
}

#[test]
fn a_program_that_is_missing_or_cannot_run() {
    let (dir, helper) = with_stand_in("missing");
    let program = helper.with_extension("exe");
    let run = |words: &str| {
        let out = Command::new(&helper).raw_arg(words).creation_flags(CREATE_NO_WINDOW.0).output().unwrap();
        assert_eq!((out.status.code(), out.stdout.len()), (Some(127), 0), "{words}");
        String::from_utf8(out.stderr).unwrap()
    };
    std::fs::remove_file(&program).unwrap();
    for words in ["--version", "convert a b", "photo.jpg", ""] {
        assert_eq!(run(words), format!("Deep Field Viewer can't start: {} is missing.\r\n", program.display()));
    }
    // One that is damaged, and one that this user may not run (a folder: access denied).
    std::fs::write(&program, "no program").unwrap();
    let damaged = run("--version");
    std::fs::remove_file(&program).unwrap();
    std::fs::create_dir(&program).unwrap();
    let denied = run("--version");
    for said in [&damaged, &denied] {
        assert!(said.starts_with(&format!("Deep Field Viewer can't start: {}: ", program.display())), "{said}");
        assert!(said.ends_with("\r\n") && said.matches("\r\n").count() == 1 && !said.contains("%1"), "{said}");
    }
    assert_ne!(damaged.len(), denied.len());
    done(&dir);
}

// --- Stopping -----------------------------------------------------------------

/// The real program, and 8 pictures.
fn with_eight(test: &str) -> PathBuf {
    let dir = with_the_program(test);
    eight(&dir);
    dir
}

/// `line` on a console, where `this` is the helper.
fn begin(dir: &Path, line: &str) -> Console {
    Console::new(&line.replace("this", &format!("\"{}\"", dir.join(NAME).with_extension("com").display())), dir, &[])
}

/// The real program in the middle of a conversion that takes a moment, into the
/// folder `o`, on a console: the console, and what was started there.
fn converting(dir: &Path, line: &str, o: &str) -> (Console, Process) {
    // (One picture may be done before this thread has looked: once more, then.)
    for _ in 0..10 {
        let _ = std::fs::remove_dir_all(dir.join(o));
        std::fs::create_dir_all(dir.join(o)).unwrap();
        let console = begin(dir, line);
        let first = match child_or_not(&console.process) {
            Ok(first) => first,
            // (Or all eight, and its helper has ended with it.)
            Err(_) if console.process.ended(Duration::ZERO) == Some(0) => {
                drop(console.end());
                continue;
            }
            Err(e) => panic!("{e}\n{}", console.shown()),
        };
        while console.process.runs() {
            if parts(&dir.join(o)) > 0 {
                return (console, first);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(console.end());
    }
    panic!("no .part seen");
}

const MANY: &str = "this convert in --to png --out o --test-workers 3";

/// It has stopped by itself, before the helper: nothing half done is left. An
/// error: not within 30 s, or it was through before it heard.
fn stopped_cleanly(dir: &Path, helper: &Process, program: &Process) -> Result<(), tries::Miss> {
    let began = Instant::now();
    let Some(code) = helper.ended(Duration::from_secs(30)) else {
        helper.kill();
        program.kill();
        return Err("it goes on after 30 s".to_string().into());
    };
    if (code, program.ended(Duration::ZERO)) == (0, Some(0)) {
        return Err(tries::raced("through before it heard"));
    }
    // (None: the helper ended before the program.)
    assert_eq!((code, program.ended(Duration::ZERO)), (4, Some(4)), "after {:?}", began.elapsed());
    assert_eq!(parts(&dir.join("o")), 0);
    assert!(std::fs::read_dir(dir.join("o")).unwrap().count() < 8);
    Ok(())
}

#[test]
fn ctrl_c_leaves_no_part() {
    let dir = with_eight("ctrl-c");
    for line in [MANY, "this convert in\\0.ppm o\\0.png --test-workers 2"] {
        tries::tried(line, 3, || {
            let (console, program) = converting(&dir, line, "o");
            console.press(CTRL_C);
            let stopped = stopped_cleanly(&dir, &console.process, &program);
            let (_, shown) = console.end();
            assert!(stopped.is_err() || shown.contains("Cancelled"), "{shown}");
            stopped
        });
    }
    done(&dir);
}

/// With its output in a file the program joins the console for Ctrl+C alone.
#[test]
fn ctrl_c_with_the_output_in_a_file() {
    let dir = with_eight("ctrl-c-file");
    tries::tried("Ctrl+C", 3, || {
        let (console, helper) = converting(&dir, &format!("cmd.exe /d /c \"{MANY} > out.txt 2>&1\""), "o");
        let program = child_of(&helper);
        console.press(CTRL_C);
        let stopped = stopped_cleanly(&dir, &helper, &program);
        drop(console.end());
        stopped
    });
    assert!(read(dir.join("out.txt")).contains("Cancelled"));
    done(&dir);
}

/// Ctrl+Break as the keyboard has it (a key of its own: win32-input-mode).
#[test]
fn ctrl_break_leaves_no_part() {
    let dir = with_eight("break");
    tries::tried("Ctrl+Break", 3, || {
        let (console, program) = converting(&dir, MANY, "o");
        console.press("\u{1b}[3;70;3;1;264;1_");
        let stopped = stopped_cleanly(&dir, &console.process, &program);
        drop(console.end());
        stopped
    });
    done(&dir);
}

#[test]
fn closing_the_window_leaves_no_part() {
    let dir = with_eight("close");
    tries::tried("the window is closed", 3, || {
        let (console, program) = converting(&dir, MANY, "o");
        console.close();
        stopped_cleanly(&dir, &console.process, &program)
    });
    done(&dir);
}

/// One of three tries does it (`f`); those that a busy PC spoiled don't count.
fn one_of_three(what: &str, mut f: impl FnMut() -> bool) {
    tries::tried(what, 4, || if f() { Ok(()) } else { Err(tries::missed(3, "it didn't stop by itself in time")) });
}

/// Without its helper the program stops by itself, as after Ctrl+C. False: that
/// took too long (it ends itself by force then, or it is still there after 2 s), or
/// it was through with all its pictures before.
fn stopped_alone(dir: &Path, o: &str, helper: &Process, program: &Process, console: &Console) -> bool {
    assert!(helper.ends(Duration::from_secs(30)).is_some(), "the helper ends");
    let gone = Instant::now();
    let code = program.ended(Duration::from_secs(2));
    println!("{o}: gone {:?} after the helper: {code:x?}", gone.elapsed());
    let saved = || std::fs::read_dir(dir.join(o)).unwrap().count();
    if code.is_none() {
        program.kill();
        return false;
    }
    if code == Some(0xc000_013a) || code == Some(0) && saved() == 8 && parts(&dir.join(o)) == 0 {
        return false;
    }
    assert_eq!(code, Some(4), "after the helper");
    assert_eq!(parts(&dir.join(o)), 0, "{o}");
    assert!(saved() < 8);
    console.wait_for("Cancelled");
    true
}

/// Ended by force the helper leaves nothing half done, and nothing that
/// converts on unseen.
#[test]
fn the_program_never_outlives_the_helper() {
    let dir = with_eight("kill");
    for moment in [0, 7, 30, 70, 120, 200] {
        one_of_three(&format!("after {moment} ms"), || {
            let (console, program) = converting(&dir, MANY, "o");
            std::thread::sleep(Duration::from_millis(moment));
            console.process.kill();
            let stopped = stopped_alone(&dir, "o", &console.process, &program, &console);
            console.close();
            stopped
        });
    }
    // At any moment of the program's start.
    let runs: Vec<(Console, String)> = (0..30)
        .map(|n| {
            let o = format!("o{n}");
            let console = begin(&dir, &format!("this convert in --to png --out {o} --test-workers 1"));
            std::thread::sleep(Duration::from_millis(n * 8));
            console.process.kill();
            (console, o)
        })
        .collect();
    std::thread::sleep(Duration::from_secs(2));
    for (console, o) in runs {
        assert!(child_now(&console.process).is_none(), "{o}: it converts on unseen");
        assert_eq!(parts(&dir.join(&o)), 0, "{o}");
        console.close();
    }
    done(&dir);
}

/// When PowerShell takes a program's output, it ends that program by force on
/// Ctrl+C: the helper. The program stops by itself all the same.
#[test]
fn ctrl_c_in_powershell_leaves_no_part() {
    let dir = &with_eight("ctrl-c-ps");
    std::thread::scope(|s| {
        for (n, way) in ["& $this @words > log.txt", "$x = & $this @words", "& $this @words | Out-Host"].into_iter().enumerate() {
            s.spawn(move || {
                let o = format!("o{n}");
                let script = format!("$this = Join-Path $PSScriptRoot '{NAME}'\r\n$words = -split 'convert in --to png --out {o} --test-workers 2'\r\n{way}\r\n");
                std::fs::write(dir.join(format!("way{n}.ps1")), script).unwrap();
                let shells = ["powershell.exe", "pwsh.exe"].into_iter().take(1 + has_powershell_7() as usize);
                for (shell, moment) in shells.flat_map(|shell| [0, 10, 40, 90, 200].map(|m| (shell, m))) {
                    let line = format!("{shell} -NoLogo -NoProfile -ExecutionPolicy Bypass -File way{n}.ps1");
                    one_of_three(&format!("{way}, after {moment} ms"), || {
                        let (console, helper) = converting(dir, &line, &o);
                        let program = child_of(&helper);
                        std::thread::sleep(Duration::from_millis(moment));
                        console.press(CTRL_C);
                        let stopped = stopped_alone(dir, &o, &helper, &program, &console);
                        drop(console.end());
                        stopped
                    });
                }
            });
        }
    });
    done(dir);
}

/// Pressed while the program isn't on the console yet, Ctrl+C is heard by the
/// helper alone, and still stops it.
#[test]
fn ctrl_c_while_it_starts() {
    let dir = with_eight("ctrl-c-start");
    let one = "this convert in --to png --out o --test-workers 1";
    for line in [one, &format!("cmd.exe /d /c \"{one} > out.txt 2>&1\"")] {
        let mut codes = Vec::new();
        for moment in (0..=150).step_by(10) {
            let _ = std::fs::remove_dir_all(dir.join("o"));
            let console = begin(&dir, line);
            let began = line.starts_with("cmd").then(|| child_of(&console.process));
            let helper = began.as_ref().unwrap_or(&console.process);
            // (Before this the helper may not be on the console itself: then nobody hears it.)
            let name = shared::name(b'c', helper.id);
            // SAFETY: a name that ends in a 0; the handle is closed at once.
            while let Err(e) = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())).map(|h| drop(OwnedHandle::from_raw_handle(h.0))) } {
                assert!(helper.runs(), "{e}");
            }
            std::thread::sleep(Duration::from_millis(moment));
            console.press(CTRL_C);
            let code = helper.ends(Duration::from_secs(60)).expect("it ends");
            // (Windows' own code: pressed before the helper or the program listened, and nothing had begun.)
            assert!([4, 0xc000_013a].contains(&code), "{line}, after {moment} ms: {code:#x}, {}", console.shown());
            assert!(child_now(helper).is_none());
            let saved = std::fs::read_dir(dir.join("o")).map_or(0, |d| d.count());
            assert_eq!(parts(&dir.join("o")), 0);
            codes.push((code, saved));
            drop(console.end());
        }
        println!("{line}: {codes:x?}");
    }
    done(&dir);
}

/// Work that waits for what never comes (its list from a pipe that nobody
/// writes to) can't stop by itself. A second Ctrl+C ends it, and so does the
/// end of the helper, a moment later.
#[test]
fn work_that_never_stops_is_ended() {
    let dir = with_the_program("stuck");
    let name = format!("\\\\.\\pipe\\dfv-console-{}", std::process::id());
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let stopped = |kill: bool| -> Result<(), String> {
        // SAFETY: a name that ends in a 0; the handle is new and owned here.
        let pipe = unsafe { OwnedHandle::from_raw_handle(CreateNamedPipeW(PCWSTR(wide.as_ptr()), PIPE_ACCESS_OUTBOUND, PIPE_TYPE_BYTE, 1, 0, 0, 0, None).0) };
        let console = begin(&dir, &format!("this convert @{name} --to png --out o"));
        let program = child_of(&console.process);
        // Until it has opened its list, and then waits. (An error: it was there first.)
        // SAFETY: the pipe's handle, which stays open.
        let _ = unsafe { ConnectNamedPipe(HANDLE(pipe.as_raw_handle()), None) };
        std::thread::sleep(Duration::from_millis(500));
        assert!(program.runs(), "{}", console.shown());
        let (last, most) = if kill {
            console.process.kill();
            assert!(console.process.ends(Duration::from_secs(30)).is_some());
            (&program, Duration::from_secs(2))
        } else {
            console.press(CTRL_C);
            assert_eq!(program.ended(Duration::from_millis(shared::AGAIN + 200)), None);
            console.press(CTRL_C);
            (&console.process, Duration::from_secs(10))
        };
        let gone = Instant::now();
        let code = last.ended(most);
        println!("ended after {:?}, by force: {kill}", gone.elapsed());
        if code.is_none() {
            program.kill();
        }
        console.close();
        if code.is_none() {
            return Err(format!("still there after {most:?}"));
        }
        assert_eq!(code, Some(0xc000_013a));
        assert!(!program.runs());
        Ok(())
    };
    for kill in [false, true] {
        tries::tried("it is ended", 1, || stopped(kill));
    }
    done(&dir);
}

/// A program that isn't on the console doesn't hear Ctrl+C (small work with its
/// output elsewhere). One is waited out, keys held down are one, and a second
/// one ends it. And so does closing the window, when Windows has waited.
#[test]
fn a_second_ctrl_c_ends_what_hears_none() {
    let (dir, helper) = with_stand_in("deaf");
    let says = dir.join("says");
    let line = format!("\"{}\" convert x", helper.display());
    let more = [("DFV_SAYS", says.to_str().unwrap()), ("DFV_SLEEP", "120000")];
    // (`None` from one of these: not within its time.)
    let late = |code: Option<u32>, console: &Console, program: &Process, most: u64| {
        if code.is_none() {
            program.kill();
            console.close();
            return Err(format!("still there after {most} s"));
        }
        Ok(())
    };
    tries::tried("the second one ends it", 1, || -> Result<(), String> {
        let _ = std::fs::remove_file(&says);
        let console = Console::new(&line, &dir, &more);
        told(&says);
        let program = child_of(&console.process);
        console.press(&CTRL_C.repeat(2));
        assert_eq!(console.process.ended(Duration::from_millis(shared::AGAIN + 300)), None);
        assert!(program.runs());
        console.press(CTRL_C);
        let code = console.process.ended(Duration::from_secs(10));
        late(code, &console, &program, 10)?;
        assert_eq!((code, program.ended(Duration::ZERO)), (Some(0xc000_013a), Some(0xc000_013a)));
        console.close();
        Ok(())
    });

    // On the console after the first one: the second is the first it hears, and it stops by itself.
    tries::tried("the second one is heard", 1, || -> Result<(), String> {
        let _ = std::fs::remove_file(&says);
        let console = Console::new(&line, &dir, &[more[0], more[1], ("DFV_JOIN", "1000")]);
        let program = child_of(&console.process);
        console.press(CTRL_C);
        let pressed = Instant::now();
        told(&says);
        std::thread::sleep(Duration::from_millis(shared::AGAIN + 100).saturating_sub(pressed.elapsed()));
        console.press(CTRL_C);
        let code = console.process.ended(Duration::from_secs(10));
        late(code, &console, &program, 10)?;
        assert_eq!(code, Some(4));
        console.close();
        Ok(())
    });

    tries::tried("the window is closed", 1, || {
        let _ = std::fs::remove_file(&says);
        let console = Console::new(&line, &dir, &more);
        told(&says);
        let program = child_of(&console.process);
        let began = Instant::now();
        console.close();
        let helper = console.process.ended(Duration::from_secs(30));
        if helper.is_none() || program.ended(Duration::from_secs(2)).is_none() {
            program.kill();
            return Err(format!("the helper {helper:?} after 30 s at most, the program still there 2 s later"));
        }
        println!("closed: both gone after {:?}", began.elapsed());
        Ok(())
    });
    done(&dir);
}

/// Ended at any moment of its start, the helper leaves nothing behind.
#[test]
fn nothing_is_left_of_a_start_cut_short() {
    let (dir, helper) = with_stand_in("cut");
    let line: Vec<u16> = "x convert y".encode_utf16().collect();
    let begin = |says: &Path| start(Some(&helper), &line, &dir, On::Flags(CREATE_NO_WINDOW), &[("DFV_SAYS", says.to_str().unwrap()), ("DFV_SLEEP", "60000")]);
    let began = Instant::now();
    let whole = begin(&dir.join("says"));
    told(&dir.join("says"));
    // (On a busy PC a start takes half a minute now and then: 40 of those are too many.)
    let takes = began.elapsed().min(Duration::from_secs(1));
    whole.kill();
    let mut begun = 0;
    let runs: Vec<Process> = (0..40)
        .map(|n| {
            let says = dir.join(format!("says{n}"));
            let run = begin(&says);
            std::thread::sleep(takes * n / 30);
            run.kill();
            begun += says.exists() as u32;
            run
        })
        .chain([whole])
        .collect();
    std::thread::sleep(Duration::from_secs(2));
    println!("{begun} of 40 had come so far that the program ran");
    for run in &runs {
        assert!(child_now(run).is_none(), "a program is left");
    }
    done(&dir);
}
