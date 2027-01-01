//! Start-up steps (PHASE4_DESIGN §3.1, P4-1): what each step of the start
//! costs, stamped where it happens.
//!
//! - `stamp(step)`: the first time each step is reached, one entry
//!   `[name, t, proc_user, proc_kernel, ui_user, ui_kernel, faults, threads,
//!   private, ws, proc_cycles, ui_cycles, tsc]`: Unix seconds; the process's
//!   CPU (`GetProcessTimes`) and the UI thread's (`GetThreadTimes`), in
//!   CPU-seconds; page faults, private bytes and working set
//!   (`K32GetProcessMemoryInfo`); threads DFV has started (`spawned` + the
//!   pool's own count). The last three are additions to the design's list:
//!   `GetProcessTimes` and `GetThreadTimes` move in clock ticks (15.6 ms),
//!   too coarse for steps of a few ms, so the process's and the UI thread's
//!   cycle counts (`QueryProcessCycleTime`, `QueryThreadCycleTime`, user and
//!   kernel together) and the time-stamp counter are kept too; `tsc_hz`
//!   (measured against the system clock since `init`) turns cycles into
//!   CPU-seconds. (On Windows on Arm both counts are the CPU time of the ticks
//!   after all, in 100 ns, and 0 before the first: `sys::tsc` says why; there
//!   `t` tells more of a short step.) Only when `init(true)`
//!   (DFV_TRACE or DFV_SIM_EXIT_AT set): an untraced run calls nothing but
//!   one atomic load per step.
//! - The messages the window gets during the show (`show_begin` to
//!   `show_end`), at most 64, for the trace's `show_messages`.
//! - `cpu_json`: CPU by thread, summed by name (the test pipe's `cpu`).
//!
//! On Linux and macOS the same are counted, as those systems have them (`sys.rs`).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::json;

#[cfg(unix)]
mod sys;

pub use sys::{memory, process_cpu, process_cycles, threads_now, tsc};
use sys::{here, thread_cpu, thread_cycles, Handle};

/// The steps, in the order of §3.1 (the later ones may come in any order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Main,
    Dpi,
    Ini,
    Class,
    Created,
    Dwm,
    ShowBegin,
    ShowEnd,
    Published,
    FirstFrameDrawn,
    FirstPaint,
    AfterFirstBegin,
    AfterFirstEnd,
    Loaded,
    LevelsDone,
    PreviewWritten,
    PrefetchDone,
}

pub const NAMES: [&str; 17] = [
    "main",
    "dpi",
    "ini",
    "class",
    "created",
    "dwm",
    "show_begin",
    "show_end",
    "published",
    "first_frame_drawn",
    "first_paint",
    "after_first_begin",
    "after_first_end",
    "loaded",
    "levels_done",
    "preview_written",
    "prefetch_done",
];

impl Step {
    pub fn name(self) -> &'static str {
        NAMES[self as usize]
    }

    /// `DFV_SIM_EXIT_AT`'s names.
    pub fn exit_point(name: &str) -> Option<Step> {
        match name.trim() {
            "main" => Some(Step::Main),
            "created" => Some(Step::Created),
            "shown" => Some(Step::ShowEnd),
            _ => None,
        }
    }
}

/// One stamp.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stamp {
    pub step: usize,
    pub t: f64,
    pub proc_user: f64,
    pub proc_kernel: f64,
    pub ui_user: f64,
    pub ui_kernel: f64,
    pub faults: u32,
    pub threads: usize,
    pub private: u64,
    pub ws: u64,
    pub proc_cycles: u64,
    pub ui_cycles: u64,
    pub tsc: u64,
}

static ON: AtomicBool = AtomicBool::new(false);
static SEEN: AtomicU32 = AtomicU32::new(0);
static STAMPS: Mutex<Vec<Stamp>> = Mutex::new(Vec::new());
/// Threads the app itself has started (the pool counts its own).
static THREADS: AtomicUsize = AtomicUsize::new(0);
/// The UI thread: its id and a handle any thread may ask its times with.
static UI: OnceLock<(u32, Handle)> = OnceLock::new();
/// The time-stamp counter and the clock at `init`: `tsc_hz`.
static TSC0: OnceLock<(u64, f64)> = OnceLock::new();

static SHOWING: AtomicBool = AtomicBool::new(false);
const SHOW_MAX: usize = 64;
static SHOW_MSGS: Mutex<Vec<(u32, f64)>> = Mutex::new(Vec::new());
static SHOW_LOST: AtomicUsize = AtomicUsize::new(0);

/// Called first thing on the UI thread: stamps are taken from now on when `on`.
pub fn init(on: bool) {
    let _ = UI.set(here());
    let _ = TSC0.set((tsc(), super::trace::now()));
    ON.store(on, Ordering::Release);
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// The UI thread's id (0 before `init`).
pub fn ui_thread() -> u32 {
    UI.get().map_or(0, |u| u.0)
}

/// A thread the app started (called after each successful spawn).
pub fn spawned() {
    THREADS.fetch_add(1, Ordering::Relaxed);
}

/// Threads DFV has started so far: the app's and the pool's.
pub fn threads() -> usize {
    THREADS.load(Ordering::Relaxed) + dfv_core::api::pool_threads_started()
}

/// The counter's rate, measured against the system clock since `init`;
/// None until 5 ms have passed.
pub fn tsc_hz() -> Option<f64> {
    let (c0, t0) = *TSC0.get()?;
    let (c1, t1) = (tsc(), super::trace::now());
    (t1 - t0 >= 0.005 && c1 > c0).then(|| (c1 - c0) as f64 / (t1 - t0))
}

/// Stamp `step` the first time it is reached (any thread).
pub fn stamp(step: Step) {
    if !on() {
        return;
    }
    let bit = 1u32 << step as u32;
    if SEEN.fetch_or(bit, Ordering::AcqRel) & bit != 0 {
        return;
    }
    let t = super::trace::now();
    let (pu, pk) = process_cpu();
    let (uu, uk) = UI.get().filter(|u| u.1 != 0).and_then(|u| thread_cpu(u.1)).unwrap_or((f64::NAN, f64::NAN));
    let (faults, private, ws, _, _) = memory();
    let ui_cycles = UI.get().filter(|u| u.1 != 0).map_or(0, |u| thread_cycles(u.1));
    let s = Stamp {
        step: step as usize,
        t,
        proc_user: pu,
        proc_kernel: pk,
        ui_user: uu,
        ui_kernel: uk,
        faults,
        threads: threads(),
        private,
        ws,
        proc_cycles: process_cycles(),
        ui_cycles,
        tsc: tsc(),
    };
    STAMPS.lock().unwrap_or_else(|p| p.into_inner()).push(s);
}

/// The stamps so far, in the order they were taken.
pub fn list() -> Vec<Stamp> {
    STAMPS.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn num(v: f64, places: usize) -> String {
    if v.is_finite() {
        format!("{v:.places$}")
    } else {
        "null".into()
    }
}

/// The trace's `steps`: `[[name, t, proc_user, proc_kernel, ui_user,
/// ui_kernel, faults, threads, private, ws], ...]`.
pub fn json(stamps: &[Stamp]) -> String {
    let items: Vec<String> = stamps
        .iter()
        .map(|s| {
            format!(
                "[{},{},{},{},{},{},{},{},{},{},{},{},{}]",
                json::str(NAMES[s.step]),
                num(s.t, 6),
                num(s.proc_user, 6),
                num(s.proc_kernel, 6),
                num(s.ui_user, 6),
                num(s.ui_kernel, 6),
                s.faults,
                s.threads,
                s.private,
                s.ws,
                s.proc_cycles,
                s.ui_cycles,
                s.tsc
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

// ------------------------------------------------------------------ the show

/// The show starts: the window procedure records its messages from now on.
pub fn show_begin() {
    stamp(Step::ShowBegin);
    if on() {
        SHOWING.store(true, Ordering::Release);
    }
}

pub fn show_end() {
    SHOWING.store(false, Ordering::Release);
    stamp(Step::ShowEnd);
}

/// A message the window got (the window procedure, first thing).
#[inline]
pub fn message(msg: u32) {
    if !SHOWING.load(Ordering::Relaxed) {
        return;
    }
    let mut v = SHOW_MSGS.lock().unwrap_or_else(|p| p.into_inner());
    if v.len() < SHOW_MAX {
        v.push((msg, super::trace::now()));
    } else {
        SHOW_LOST.fetch_add(1, Ordering::Relaxed);
    }
}

/// The trace's `show_messages`: `[[message, t], ...]` (null when no show was
/// recorded); messages beyond 64 are counted as `[-1, count]` at the end.
pub fn show_messages_json() -> String {
    let v = SHOW_MSGS.lock().unwrap_or_else(|p| p.into_inner());
    if v.is_empty() && !on() {
        return "null".into();
    }
    let mut items: Vec<String> = v.iter().map(|(m, t)| format!("[{m},{}]", num(*t, 6))).collect();
    let lost = SHOW_LOST.load(Ordering::Relaxed);
    if lost > 0 {
        items.push(format!("[-1,{lost}]"));
    }
    format!("[{}]", items.join(","))
}

// ------------------------------------------------------------------ CPU by thread

/// The group a thread's name is summed under.
pub fn group(name: &str, is_ui: bool) -> String {
    if is_ui {
        "ui".into()
    } else if name.is_empty() {
        if cfg!(windows) { "windows" } else { "system" }.into()
    } else if name.starts_with("dfv-core-") {
        "dfv-core".into()
    } else {
        name.into()
    }
}

/// The pipe's `cpu`: the process's CPU, and the live threads' summed by
/// group (`ui`, `dfv-core`, `dfv-open`, ..., `windows` or `system` for unnamed ones);
/// `exited` is the process's CPU less the live threads' (threads that ended).
pub fn cpu_json() -> String {
    let (pu, pk) = process_cpu();
    let ui = ui_thread();
    let live = threads_now();
    let pc = process_cycles();
    let mut groups: Vec<(String, usize, f64, f64, u64)> = Vec::new();
    let (mut su, mut sk, mut sc) = (0.0, 0.0, 0u64);
    for (id, name, u, k, c) in &live {
        su += u;
        sk += k;
        sc += c;
        let g = group(name, *id == ui);
        match groups.iter_mut().find(|x| x.0 == g) {
            Some(x) => {
                x.1 += 1;
                x.2 += u;
                x.3 += k;
                x.4 += c;
            }
            None => groups.push((g, 1, *u, *k, *c)),
        }
    }
    groups.sort_by(|a, b| b.4.cmp(&a.4));
    let items: Vec<String> = groups
        .iter()
        .map(|(g, n, u, k, c)| {
            format!(
                "{{\"name\":{},\"threads\":{n},\"user\":{},\"kernel\":{},\"cycles\":{c}}}",
                json::str(g),
                num(*u, 6),
                num(*k, 6)
            )
        })
        .collect();
    format!(
        "{{\"t\":{},\"tsc_hz\":{},\"process_user\":{},\"process_kernel\":{},\"process_cycles\":{pc},\"live_threads\":{},\"started_threads\":{},\"exited_user\":{},\"exited_kernel\":{},\"exited_cycles\":{},\"groups\":[{}]}}",
        num(super::trace::now(), 6),
        tsc_hz().map_or("null".into(), |h| num(h, 0)),
        num(pu, 6),
        num(pk, 6),
        live.len(),
        threads(),
        num((pu - su).max(0.0), 6),
        num((pk - sk).max(0.0), 6),
        pc.saturating_sub(sc),
        items.join(",")
    )
}

#[cfg(windows)]
mod sys {
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32};
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThreadId, GetProcessTimes, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };

    // GetThreadDescription, declared here: the `windows` crate's wrapper turns
    // the HRESULT into an Error, whose conversion would make oleaut32.dll a
    // load-time import (startup.rs explains; §1.2 of PHASE3_DESIGN).
    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn GetThreadDescription(thread: HANDLE, description: *mut *mut u16) -> i32;
        #[cfg(target_arch = "x86_64")]
        fn QueryProcessCycleTime(process: HANDLE, cycles: *mut u64) -> i32;
        #[cfg(target_arch = "x86_64")]
        fn QueryThreadCycleTime(thread: HANDLE, cycles: *mut u64) -> i32;
        fn LocalFree(mem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }

    /// A thread's handle; 0: none.
    pub type Handle = isize;

    /// This thread's id, and a handle that is kept for the process's life.
    pub fn here() -> (u32, Handle) {
        // SAFETY: no arguments, and this thread's own id.
        let id = unsafe { GetCurrentThreadId() };
        (id, unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, id) }.map_or(0, |h| h.0 as isize))
    }

    /// The time-stamp counter (the unit of Windows' cycle times).
    #[cfg(target_arch = "x86_64")]
    pub fn tsc() -> u64 {
        // SAFETY: RDTSC exists on every x86-64 CPU.
        unsafe { core::arch::x86_64::_rdtsc() }
    }

    /// On Arm Windows counts a core's own cycles, whose length changes with its speed and which no clock
    /// runs with: "cycles" are the CPU time there, in its 100 ns (it moves with the clock's ticks), and this a clock.
    #[cfg(not(target_arch = "x86_64"))]
    pub fn tsc() -> u64 {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64 / 100 + 1
    }

    /// The process's cycles (every thread, user and kernel).
    #[cfg(target_arch = "x86_64")]
    pub fn process_cycles() -> u64 {
        let mut c = 0u64;
        // SAFETY: the pseudo-handle and a u64 to write.
        unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut c) };
        c
    }

    #[cfg(not(target_arch = "x86_64"))]
    pub fn process_cycles() -> u64 {
        ticks(process_cpu())
    }

    #[cfg(target_arch = "x86_64")]
    pub fn thread_cycles(h: Handle) -> u64 {
        let mut c = 0u64;
        // SAFETY: a thread handle with query rights and a u64 to write.
        unsafe { QueryThreadCycleTime(HANDLE(h as *mut _), &mut c) };
        c
    }

    #[cfg(not(target_arch = "x86_64"))]
    pub fn thread_cycles(h: Handle) -> u64 {
        thread_cpu(h).map_or(0, ticks)
    }

    /// Seconds, user and kernel, in 100 ns (nothing where they weren't told).
    #[cfg(not(target_arch = "x86_64"))]
    fn ticks((user, kernel): (f64, f64)) -> u64 {
        ((user + kernel) * 1e7).round() as u64
    }

    fn secs(ft: FILETIME) -> f64 {
        (((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64) as f64 / 1e7
    }

    /// The process's user and kernel CPU-seconds.
    pub fn process_cpu() -> (f64, f64) {
        let (mut c, mut e, mut k, mut u) = Default::default();
        // SAFETY: four FILETIMEs to write; the pseudo-handle.
        match unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } {
            Ok(()) => (secs(u), secs(k)),
            Err(_) => (f64::NAN, f64::NAN),
        }
    }

    pub fn thread_cpu(h: Handle) -> Option<(f64, f64)> {
        let (mut c, mut e, mut k, mut u) = Default::default();
        // SAFETY: a thread handle with query rights; four FILETIMEs to write.
        unsafe { GetThreadTimes(HANDLE(h as *mut _), &mut c, &mut e, &mut k, &mut u) }.ok().map(|_| (secs(u), secs(k)))
    }

    /// (page faults, private bytes, working set, peak working set, peak private).
    pub fn memory() -> (u32, u64, u64, u64, u64) {
        let mut m = PROCESS_MEMORY_COUNTERS_EX { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        // SAFETY: the EX struct begins with PROCESS_MEMORY_COUNTERS; its size is given.
        let ok = unsafe {
            K32GetProcessMemoryInfo(GetCurrentProcess(), (&mut m as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(), m.cb)
        };
        if !ok.as_bool() {
            return (0, 0, 0, 0, 0);
        }
        (m.PageFaultCount, m.PrivateUsage as u64, m.WorkingSetSize as u64, m.PeakWorkingSetSize as u64, m.PeakPagefileUsage as u64)
    }

    fn description(h: HANDLE) -> String {
        let mut p: *mut u16 = std::ptr::null_mut();
        // SAFETY: a thread handle with query rights; Windows allocates the text, freed below.
        let hr = unsafe { GetThreadDescription(h, &mut p) };
        if hr < 0 || p.is_null() {
            return String::new();
        }
        // SAFETY: a NUL-terminated wide string from GetThreadDescription.
        let s = unsafe {
            let mut n = 0;
            while *p.add(n) != 0 && n < 512 {
                n += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
        };
        // SAFETY: allocated by GetThreadDescription with LocalAlloc.
        unsafe { LocalFree(p.cast()) };
        s
    }

    /// Every live thread of this process: (id, name, user s, kernel s, cycles).
    pub fn threads_now() -> Vec<(u32, String, f64, f64, u64)> {
        let pid = std::process::id();
        let mut out = Vec::new();
        // SAFETY: a snapshot of every thread, walked and closed here.
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else { return out };
            let mut e = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
            let mut ok = Thread32First(snap, &mut e).is_ok();
            while ok {
                if e.th32OwnerProcessID == pid {
                    if let Ok(h) = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, e.th32ThreadID) {
                        let at = h.0 as isize;
                        let (u, k) = thread_cpu(at).unwrap_or((0.0, 0.0));
                        out.push((e.th32ThreadID, description(h), u, k, thread_cycles(at)));
                        let _ = CloseHandle(h);
                    }
                }
                ok = Thread32Next(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        out
    }
}

/// For a test that needs a process of its own (`test`: its whole name). True in
/// that one; in the one that starts it false, once the test has passed there.
#[cfg(test)]
pub fn alone(test: &str) -> bool {
    const THERE: &str = "DFV_TEST_ALONE";
    if std::env::var_os(THERE).is_some() {
        return true;
    }
    let me = std::env::current_exe().unwrap();
    let out = std::process::Command::new(me).args([test, "--exact", "--nocapture"]).env(THERE, "1").output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    print!("{said}");
    assert!(out.status.success() && said.contains("test result: ok. 1 passed"), "{said}");
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The counts are right, not only there: a block of memory of a known size,
    /// and a thread that has worked for a known time.
    #[test]
    fn the_counts_are_what_was_used() {
        if !alone("viewer::steps::tests::the_counts_are_what_was_used") {
            return;
        }
        const BLOCK: u64 = 200 << 20;
        let (faults, private, ws, _, _) = memory();
        let block = vec![1u8; std::hint::black_box(BLOCK as usize)];
        let now = memory();
        drop(std::hint::black_box(block));
        let after = memory();
        let near = |n: u64, of: u64| n.abs_diff(of) < BLOCK / 10;
        assert!(near(now.1 - private, BLOCK) && near(now.2 - ws, BLOCK) && now.0 > faults, "{private} {ws} {now:?}");
        // (Linux counts on each processor by itself and adds up now and then: the peak may be told a little lower.)
        let reached = |peak: u64, n: u64| peak + BLOCK / 100 >= n;
        assert!(near(now.1 - after.1, BLOCK) && reached(after.3, now.2) && reached(after.4, now.1), "{now:?} {after:?}");

        // It works for 400 ms by its own clock, nearly all of it outside the kernel.
        let (ticks, t) = (tsc(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(100));
        let hz = (tsc() - ticks) as f64 / t.elapsed().as_secs_f64();
        // (Whoever runs when a tick comes is charged for all of it: where many others want the
        // processor the ticks say too little or too much, and it is counted anew.)
        crate::tries::tried("the time a thread has worked", 1, || {
            let start = process_cpu();
            let work = std::thread::Builder::new().name("dfv-work".into()).spawn(move || {
                let (id, at) = here();
                let (mut n, from) = (1u64, thread_cycles(at));
                while ((thread_cycles(at) - from) as f64) < 0.4 * hz {
                    n = std::hint::black_box((0..200_000).fold(n, |n, i| n.wrapping_mul(6364136223846793005).wrapping_add(i)));
                }
                // (To list the threads is work too: 100 ms where many programs run.)
                let worked = thread_cpu(at).unwrap();
                let listed = threads_now().into_iter().find(|t| t.0 == id).unwrap();
                (worked, listed, thread_cpu(at).unwrap())
            });
            let ((user, kernel), listed, end) = work.unwrap().join().unwrap();
            let all = process_cpu();
            println!("a thread: {user:.3} + {kernel:.3} s; {listed:?}; at its end {end:?}; the process: {all:?} after {start:?}");
            // (Counted in ticks of 10 ms, on Windows of 16.)
            let between = |n: f64, from: f64, to: f64| n > from - 0.02 && n < to + 0.02;
            assert_eq!(listed.1, "dfv-work");
            let kept = (user + kernel - 0.4).abs() < 0.08
                && user > 0.3
                && between(listed.2, user, end.0)
                && between(listed.3, kernel, end.1)
                && (all.0 + all.1 - start.0 - start.1 - end.0 - end.1).abs() < 0.08;
            kept.then_some(()).ok_or_else(|| format!("{user} {kernel} {listed:?} {end:?}; {start:?} {all:?}"))
        });
    }

    #[test]
    fn names_follow_the_enum() {
        assert_eq!(Step::Main.name(), "main");
        assert_eq!(Step::FirstFrameDrawn.name(), "first_frame_drawn");
        assert_eq!(Step::PrefetchDone.name(), "prefetch_done");
        assert_eq!(NAMES.len(), Step::PrefetchDone as usize + 1);
        assert_eq!(Step::exit_point("main"), Some(Step::Main));
        assert_eq!(Step::exit_point("created"), Some(Step::Created));
        assert_eq!(Step::exit_point("shown"), Some(Step::ShowEnd));
        assert_eq!(Step::exit_point("paint"), None);
    }

    #[test]
    fn stamps_once_each_with_counters() {
        init(true);
        // Where the counts move with the clock's ticks (Windows on Arm) they are 0 for the first 15.6 ms of
        // work: it works until they have moved. Another test's thread may be the one that called `init` first.
        let (me, at) = *UI.get().unwrap();
        let mine = me == here().0;
        let from = std::time::Instant::now();
        while process_cycles() == 0 || mine && thread_cycles(at) == 0 {
            assert!(from.elapsed().as_secs() < 60, "the counts never move: {} {}", process_cycles(), thread_cycles(at));
            std::hint::black_box((0..200_000u64).fold(1, |n: u64, i| n.wrapping_mul(6364136223846793005).wrapping_add(i)));
        }
        let ticks = cfg!(all(windows, not(target_arch = "x86_64")));
        stamp(Step::Main);
        stamp(Step::Main);
        spawned();
        stamp(Step::Dpi);
        // (The tests that run the whole viewer stamp too, but never these two.)
        let mut v = list();
        v.retain(|s| [Step::Main as usize, Step::Dpi as usize].contains(&s.step));
        let mains = v.iter().filter(|s| s.step == Step::Main as usize).count();
        assert_eq!(mains, 1, "{v:?}");
        let d = v.iter().find(|s| s.step == Step::Dpi as usize).unwrap();
        assert!(d.t > 1e9 && d.proc_user >= 0.0 && d.proc_kernel >= 0.0 && d.faults > 0 && d.private > 0 && d.ws > 0, "{d:?}");
        assert!(d.ui_user >= 0.0 && d.threads >= 1, "{d:?}");
        assert!(d.proc_cycles > 0 && (d.ui_cycles > 0 || ticks && !mine) && d.tsc > 0, "{d:?}");
        let j = json(&v);
        assert!(j.starts_with("[[\"main\",") && j.contains("[\"dpi\","), "{j}");
        let c = cpu_json();
        assert!(c.contains("\"ui\"") && c.contains("\"groups\":["), "{c}");
        assert!(threads_now().len() >= 1);
    }

    /// While nothing happens no thread of the viewer runs, not even to look at
    /// a clock: five seconds, in a process of its own (the other tests' threads
    /// are not the viewer's), counted by the kernel.
    #[cfg(target_os = "linux")]
    #[test]
    fn nothing_wakes_an_idle_viewer() {
        use std::collections::BTreeMap;
        use std::time::Duration;
        if !alone("viewer::steps::tests::nothing_wakes_an_idle_viewer") {
            return;
        }
        use super::super::app_start::{pictures, Viewer};
        let dir = pictures("asleep", &[("1.tif", 900, 600, [200, 0, 0]), ("2.tif", 900, 600, [0, 200, 0]), ("3.tif", 900, 600, [0, 0, 200])]);
        let v = Viewer::open_ahead(dir.join("1.tif"), (900, 641));
        v.until_shown("1.tif");
        // (A weak PC reads nothing ahead here.)
        let ahead = if super::super::cache::weak_pc() { 0 } else { 2 };
        v.until("the pictures ahead", |a| a.cache.report().entries.iter().filter(|e| e.2.is_some()).count() == ahead);
        v.until("no timer", |a| a.win.seen(|s| s.timers.is_empty() && s.posted.is_empty()));
        // How often each thread was put on a processor.
        let runs = || -> BTreeMap<u32, u64> {
            let count = |t: u32| {
                let s = std::fs::read_to_string(format!("/proc/self/task/{t}/status")).unwrap();
                s.lines().filter_map(|l| l.split_once("ctxt_switches:")?.1.trim().parse::<u64>().ok()).sum::<u64>()
            };
            threads_now().iter().map(|t| (t.0, count(t.0))).collect()
        };
        // (What ends just now is not counted: the second second is quiet.)
        std::thread::sleep(Duration::from_secs(1));
        let before = runs();
        let cycles = process_cycles();
        std::thread::sleep(Duration::from_secs(5));
        let used = process_cycles() - cycles;
        let after = runs();
        let woken: Vec<(u32, u64)> = after.iter().map(|(t, n)| (*t, n - before.get(t).unwrap_or(&0))).filter(|(t, n)| *n > 0 && *t != here().0).collect();
        println!("{} threads, 5 s: {} woken; {:.3} ms of processor time", after.len(), woken.len(), used as f64 / 1e6);
        assert!(woken.is_empty() && after.len() == before.len(), "{woken:?} of {:?}", threads_now());
        assert!(v.win.seen(|s| s.timers.is_empty() && s.posted.is_empty()));
        v.end(dir);
    }

    #[test]
    fn groups_by_name() {
        assert_eq!(group("dfv-core-12", false), "dfv-core");
        assert_eq!(group("", false), if cfg!(windows) { "windows" } else { "system" });
        assert_eq!(group("anything", true), "ui");
        assert_eq!(group("dfv-open", false), "dfv-open");
    }
}
