//! Where every thread of this process stands, told from inside it when a piece of work
//! takes too long (P6-H1): so that a wait seen once names its place. A module by itself.
//!
//! What it says are lines that begin with "stands". On Windows and Linux they are written by
//! a thread that asks for no memory and takes no lock of the program's: each thread, how long
//! it has run in all, and its calls, the last first, as `module+offset`, with the name of the
//! function exported next below. (The program itself is stripped of its names. The same
//! sources built the same way but for `RUSTFLAGS="-C strip=none"` have them: `addr2line -e FILE
//! -f -i 0x140000000+offset`. Most of that program lies where the stripped one has it, some
//! functions up to a few KB off: a name that doesn't fit its neighbours in the stack is wrong.
//! Built with `CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`
//! from the start, as for a search by hand, every name is right.)
//! On macOS whoever started this process is asked for them, by `HERE`: `sample` tells it.
#![allow(dead_code)]

use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The line after which the parent is to look (macOS).
pub const HERE: &str = "stands here";

/// When the piece of work is too long at it, in ms since `began`; 0: none is.
static LATE: AtomicU64 = AtomicU64::new(0);
/// The pieces so far.
static PIECE: AtomicU64 = AtomicU64::new(0);

fn began() -> Instant {
    static BEGAN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *BEGAN.get_or_init(Instant::now)
}

fn now() -> u64 {
    began().elapsed().as_millis() as u64
}

/// A thread that looks after the pieces of work (`from`), for good.
pub fn watch() {
    began();
    let look = || {
        // (Of one piece three times at most: once late, 15 s after, and 30 s after that.)
        let (mut piece, mut told) = (0, 0);
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let (late, this) = (LATE.load(Relaxed), PIECE.load(Relaxed));
            if this != piece {
                (piece, told) = (this, 0);
            }
            if late == 0 || told == 3 || now() < late + [0, 15_000, 45_000][told] {
                continue;
            }
            told += 1;
            let mut line = Line::new();
            let _ = write!(line, "stands: late by {} ms", now() - late);
            line.end();
            system::tell();
        }
    };
    std::thread::Builder::new().name("stands".into()).spawn(look).unwrap();
}

/// A piece of work begins that is late after `most`.
pub fn from(most: Duration) {
    PIECE.fetch_add(1, Relaxed);
    LATE.store(now() + (most.as_millis() as u64).max(1), Relaxed);
}

/// It has ended.
pub fn over() {
    LATE.store(0, Relaxed);
}

/// A line, made and written without asking for memory.
struct Line([u8; 4000], usize);

impl Line {
    fn new() -> Line {
        Line([0; 4000], 0)
    }

    fn end(&mut self) {
        self.0[self.1] = b'\n';
        system::out(&self.0[..self.1 + 1]);
        self.1 = 0;
    }
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.0.len() - 1 - self.1);
        self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
        self.1 += n;
        Ok(())
    }
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use system::disturb;

#[cfg(windows)]
mod system {
    use super::Line;
    use std::fmt::Write;
    use std::ptr::null_mut;

    type Handle = *mut u8;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn WriteFile(to: Handle, bytes: *const u8, n: u32, wrote: *mut u32, _: *mut u8) -> i32;
        fn SuspendThread(thread: Handle) -> u32;
        fn ResumeThread(thread: Handle) -> u32;
        fn GetThreadId(thread: Handle) -> u32;
        fn GetCurrentThreadId() -> u32;
        fn GetThreadTimes(thread: Handle, begun: *mut u64, ended: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
        fn GetThreadDescription(thread: Handle, name: *mut *mut u16) -> i32;
        fn LocalFree(of: *mut u16) -> *mut u8;
        fn CloseHandle(h: Handle) -> i32;
        fn GetThreadContext(thread: Handle, context: *mut Context) -> i32;
        fn RtlLookupFunctionEntry(pc: u64, base: *mut u64, history: *mut u8) -> *const u32;
        fn RtlVirtualUnwind(kind: u32, base: u64, pc: u64, entry: *const u32, context: *mut Context, data: *mut *mut u8, frame: *mut u64, pointers: *mut u8) -> *mut u8;
        fn RtlPcToFileHeader(pc: u64, base: *mut u64) -> u64;
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtGetNextThread(process: isize, before: Handle, access: u32, attributes: u32, flags: u32, next: *mut Handle) -> i32;
    }

    /// CONTEXT of x86-64, and of ARM64 (912 bytes): only the registers named here are read.
    #[repr(C, align(16))]
    struct Context([u64; 154]);

    #[cfg(target_arch = "x86_64")]
    impl Context {
        fn new() -> Context {
            let mut c = Context([0; 154]);
            // (ContextFlags: CONTEXT_CONTROL | CONTEXT_INTEGER of AMD64.)
            c.0[6] = 0x10_0003;
            c
        }
        fn pc(&self) -> u64 {
            self.0[31]
        }
        /// # Safety
        /// Of a thread that stands still, just begun a function without tables.
        unsafe fn back(&mut self) {
            self.0[31] = unsafe { *(self.0[19] as *const u64) };
            self.0[19] += 8;
        }
    }

    #[cfg(target_arch = "aarch64")]
    impl Context {
        fn new() -> Context {
            let mut c = Context([0; 154]);
            c.0[0] = 0x40_0003;
            c
        }
        fn pc(&self) -> u64 {
            self.0[33]
        }
        unsafe fn back(&mut self) {
            self.0[33] = self.0[31];
        }
    }

    pub fn out(bytes: &[u8]) {
        let mut wrote = 0;
        // SAFETY: the bytes live.
        unsafe { WriteFile(GetStdHandle(-11i32 as u32), bytes.as_ptr(), bytes.len() as u32, &mut wrote, null_mut()) };
    }

    /// Each thread but this one, its handle closed after `f`.
    fn each(f: &mut dyn FnMut(Handle, u32)) {
        let mut thread: Handle = null_mut();
        loop {
            let mut next: Handle = null_mut();
            // SAFETY: plain calls; THREAD_SUSPEND_RESUME | GET_CONTEXT | QUERY_INFORMATION.
            unsafe {
                let end = NtGetNextThread(-1, thread, 0x2 | 0x8 | 0x40 | 0x800, 0, 0, &mut next) < 0;
                if !thread.is_null() {
                    CloseHandle(thread);
                }
                if end {
                    return;
                }
                thread = next;
                let id = GetThreadId(thread);
                if id != GetCurrentThreadId() {
                    f(thread, id);
                }
            }
        }
    }

    /// Bytes of a loaded module.
    unsafe fn at<T: Copy>(base: u64, offset: u32) -> T {
        unsafe { ((base + offset as u64) as *const T).read_unaligned() }
    }

    /// `module!function+offset (+offset in the module)`, read from the module itself, as
    /// asking Windows would take the lock that somebody may wait for.
    unsafe fn name(line: &mut Line, pc: u64) {
        let mut base = 0;
        unsafe {
            if RtlPcToFileHeader(pc, &mut base) == 0 {
                let _ = write!(line, " {pc:x}");
                return;
            }
            let own = (pc - base) as u32;
            let text = |offset: u32| {
                let from = (base + offset as u64) as *const u8;
                let n = (0..80).take_while(|&i| *from.add(i) != 0).count();
                std::str::from_utf8(std::slice::from_raw_parts(from, n)).unwrap_or("?")
            };
            // (The first of the optional header's directories, of a 64-bit module.)
            let exports: u32 = at(base, at::<u32>(base, 0x3C) + 24 + 112);
            if exports == 0 {
                let _ = write!(line, " program+{own:x}");
                return;
            }
            let [module, _, _, names, functions, list, numbers]: [u32; 7] = at(base, exports + 12);
            let mut best = (0, 0);
            for i in 0..names {
                let f: u32 = at(base, functions + 4 * at::<u16>(base, numbers + 2 * i) as u32);
                if f <= own && f > best.0 {
                    best = (f, i);
                }
            }
            let module = text(module);
            match best.0 {
                0 => write!(line, " {module}+{own:x}"),
                f => write!(line, " {module}!{}+{:x}(+{own:x})", text(at(base, list + 4 * best.1)), own - f),
            }
            .unwrap_or(());
        }
    }

    pub fn tell() {
        const DEEP: usize = 48;
        each(&mut |thread, id| {
            let (mut pcs, mut n) = ([0u64; DEEP], 0);
            // SAFETY: the thread stands still while its stack is read, by tables that Windows
            // finds without a lock.
            unsafe {
                if SuspendThread(thread) == u32::MAX {
                    return;
                }
                let mut c = Context::new();
                if GetThreadContext(thread, &mut c) != 0 {
                    while n < DEEP && c.pc() > 1 << 16 {
                        pcs[n] = c.pc();
                        n += 1;
                        let (mut base, mut data, mut frame) = (0, null_mut(), 0);
                        // (A return address may lie behind the function's last byte.)
                        let entry = RtlLookupFunctionEntry(c.pc() - (n > 1) as u64, &mut base, null_mut());
                        if entry.is_null() {
                            if n > 1 {
                                break;
                            }
                            c.back();
                        } else {
                            RtlVirtualUnwind(0, base, c.pc(), entry, &mut c, &mut data, &mut frame, null_mut());
                        }
                    }
                }
                ResumeThread(thread);
                let (mut begun, mut ended, mut kernel, mut user) = (0, 0, 0, 0);
                GetThreadTimes(thread, &mut begun, &mut ended, &mut kernel, &mut user);
                let mut line = Line::new();
                let _ = write!(line, "stands {id}, ran {} ms:", (kernel + user) / 10_000);
                pcs[..n].iter().for_each(|&pc| name(&mut line, pc));
                line.end();
            }
        });
        // (Last: for these Windows asks for memory.)
        let mut line = Line::new();
        let _ = write!(line, "stands, names:");
        each(&mut |thread, id| unsafe {
            let mut name = null_mut();
            if GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                let n = (0..40).take_while(|&i| *name.add(i) != 0).count();
                let _ = write!(line, " {id}=");
                for c in char::decode_utf16(std::slice::from_raw_parts(name, n).iter().copied()) {
                    let _ = line.write_char(c.unwrap_or('?'));
                }
                LocalFree(name);
            }
        });
        line.end();
    }

    /// From now on threads of this process, the system's own among them, stand still now and
    /// then for a moment, one at a time, as if others had the processor; while `when` says so.
    pub fn disturb(seed: u64, when: fn() -> bool) {
        std::thread::spawn(move || {
            let mut rng = seed | 1;
            let mut random = |below: u64| {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (rng >> 33) % below
            };
            loop {
                if !when() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                let (mut n, mut all) = (0, 0);
                each(&mut |_, _| all += 1);
                let one = random(all.max(1));
                let us = match random(100) {
                    0..=59 => random(300),
                    60..=95 => random(5_000),
                    _ => random(40_000),
                };
                each(&mut |thread, _| {
                    if n == one {
                        // SAFETY: it goes on after.
                        unsafe {
                            if SuspendThread(thread) != u32::MAX {
                                std::thread::sleep(std::time::Duration::from_micros(us));
                                ResumeThread(thread);
                            }
                        }
                    }
                    n += 1;
                });
            }
        });
    }
}

#[cfg(target_os = "macos")]
mod system {
    pub fn out(bytes: &[u8]) {
        // SAFETY: the bytes live.
        unsafe { libc::write(1, bytes.as_ptr().cast(), bytes.len()) };
    }

    pub fn tell() {
        out(super::HERE.as_bytes());
        out(b"\n");
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::Line;
    use std::fmt::Write;
    use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering::*};

    pub fn out(bytes: &[u8]) {
        // SAFETY: the bytes live.
        unsafe { libc::write(1, bytes.as_ptr().cast(), bytes.len()) };
    }

    const DEEP: usize = 48;
    static CALLS: [AtomicPtr<libc::c_void>; DEEP] = [const { AtomicPtr::new(std::ptr::null_mut()) }; DEEP];
    /// How many there are, and one more; 0: not told yet.
    static TOLD: AtomicUsize = AtomicUsize::new(0);

    /// On the thread that is asked: whichever wait it is in is taken up again after.
    extern "C" fn asked(_: libc::c_int) {
        #[cfg(target_env = "gnu")]
        // SAFETY: room for `DEEP`; it was called once before (the first time it loads a library).
        let n = unsafe { libc::backtrace(CALLS.as_ptr() as *mut _, DEEP as i32) } as usize;
        #[cfg(not(target_env = "gnu"))]
        let n = 0;
        TOLD.store(n + 1, Release);
    }

    pub fn tell() {
        // SAFETY: plain calls, with memory that lives.
        unsafe {
            #[cfg(target_env = "gnu")]
            libc::backtrace(CALLS.as_ptr() as *mut _, 1);
            let mut how: libc::sigaction = std::mem::zeroed();
            how.sa_sigaction = asked as *const () as usize;
            how.sa_flags = libc::SA_RESTART;
            libc::sigaction(libc::SIGUSR2, &how, std::ptr::null_mut());
            let folder = libc::opendir(c"/proc/self/task".as_ptr());
            if folder.is_null() {
                return;
            }
            let own = libc::syscall(libc::SYS_gettid);
            loop {
                let entry = libc::readdir(folder);
                if entry.is_null() {
                    break;
                }
                let name = std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()).to_str().unwrap_or("");
                let Some(id) = name.parse::<i64>().ok().filter(|&id| id != own) else { continue };
                let mut line = Line::new();
                let _ = write!(line, "stands {id}");
                for what in ["comm", "wchan", "syscall"] {
                    let mut path = Line::new();
                    let _ = write!(path, "/proc/self/task/{id}/{what}\0");
                    let file = libc::open(path.0.as_ptr().cast(), libc::O_RDONLY);
                    let mut text = [0u8; 200];
                    let n = libc::read(file, text.as_mut_ptr().cast(), text.len()).max(0) as usize;
                    libc::close(file);
                    let _ = write!(line, ", {what} {}", std::str::from_utf8(&text[..n]).unwrap_or("?").trim_end());
                }
                TOLD.store(0, Release);
                if libc::syscall(libc::SYS_tgkill, libc::getpid() as libc::c_long, id, libc::SIGUSR2 as libc::c_long) == 0 {
                    let mut looks = 0;
                    while TOLD.load(Acquire) == 0 && looks < 200 {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        looks += 1;
                    }
                }
                let _ = write!(line, ":");
                for pc in &CALLS[..TOLD.load(Acquire).saturating_sub(1)] {
                    let pc = pc.load(Relaxed);
                    let mut of: libc::Dl_info = std::mem::zeroed();
                    if libc::dladdr(pc, &mut of) == 0 {
                        let _ = write!(line, " {pc:p}");
                        continue;
                    }
                    let text = |p: *const libc::c_char| if p.is_null() { "" } else { std::ffi::CStr::from_ptr(p).to_str().unwrap_or("?") };
                    let file = text(of.dli_fname).rsplit('/').next().unwrap_or("");
                    let _ = write!(line, " {file}!{}(+{:x})", text(of.dli_sname), pc as usize - of.dli_fbase as usize);
                }
                line.end();
            }
            libc::closedir(folder);
        }
    }
}

#[cfg(target_os = "macos")]
/// What `sample` says of process `id`: each thread's calls, without the list of modules.
pub fn sampled(id: u32) -> String {
    let run = std::process::Command::new("/usr/bin/sample").args([&id.to_string(), "1", "-file", "/dev/stdout"]).output();
    let text = run.map_or_else(|e| e.to_string(), |o| String::from_utf8_lossy(&o.stdout).into_owned());
    text.split("Binary Images:").next().unwrap_or("").lines().map(|l| format!("stands {l}\n")).collect()
}
