//! `job.rs` for Linux and macOS. On Linux a limit on the addresses this
//! process may use (`RLIMIT_AS`), as the system's own when it promises no more
//! memory. macOS takes such a limit and holds nobody to it: there the
//! program's allocator is told (P6-S5). It answers for this program's own big
//! blocks (over 1 MB); smaller ones, and what a C library takes for itself, pass
//! it by.
#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout};

use dfv_engine::sys::alloc::Alloc;

/// As the program has it: macOS never refuses memory by itself, and Linux
/// too late.
#[global_allocator]
static ALLOC: Small = Small;

/// A `Box`, an `Arc` or a `String` can't be told that there is no memory: the
/// process ends. Linux never tells it for such small blocks, only the limit set
/// here does; so up to `SMALL` it gives way. What asks for more has to take a
/// no (a decoder's tables of 6 KB in a `Box` didn't), and a C library always.
struct Small;

const SMALL: usize = 4096;

fn way(size: usize) -> bool {
    if size > SMALL || !cfg!(target_os = "linux") {
        return false;
    }
    let now = limit();
    let new = libc::rlimit { rlim_cur: now.rlim_cur.saturating_add(1 << 20).min(now.rlim_max), ..now };
    // SAFETY: a live struct of the kind asked for.
    new.rlim_cur > now.rlim_cur && unsafe { libc::setrlimit(libc::RLIMIT_AS, &new) } == 0
}

// SAFETY: every request goes to `Alloc` as it came, once more when it was refused.
unsafe impl GlobalAlloc for Small {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { Alloc.alloc(layout) };
        if p.is_null() && way(layout.size()) { unsafe { Alloc.alloc(layout) } } else { p }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { Alloc.alloc_zeroed(layout) };
        if p.is_null() && way(layout.size()) { unsafe { Alloc.alloc_zeroed(layout) } } else { p }
    }
    unsafe fn realloc(&self, old: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let p = unsafe { Alloc.realloc(old, layout, size) };
        if p.is_null() && way(size) { unsafe { Alloc.realloc(old, layout, size) } } else { p }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { Alloc.dealloc(p, layout) }
    }
}

/// For as long as the process runs.
pub struct Job(libc::rlim_t);

fn limit() -> libc::rlimit {
    let mut now = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: a live struct of the kind asked for.
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut now) }, 0);
    now
}

impl Job {
    /// No limit beyond the process' own yet.
    pub fn of_this_process() -> Job {
        Job(limit().rlim_cur)
    }

    /// The process may use no more than `bytes` in all; None for no limit.
    pub fn set(&self, bytes: Option<u64>) {
        if cfg!(target_os = "macos") {
            return dfv_engine::sys::alloc::allow(bytes.map_or(usize::MAX, |n| n as usize));
        }
        let new = libc::rlimit { rlim_cur: bytes.unwrap_or(self.0), rlim_max: limit().rlim_max };
        // SAFETY: as above.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_AS, &new) }, 0);
    }
}

/// `run` such that the limit it sets itself is felt: glibc reserves 64 MB for
/// each thread's small blocks and keeps large ones for the next time.
pub fn felt(run: &mut std::process::Command) -> &mut std::process::Command {
    run.env("GLIBC_TUNABLES", "glibc.malloc.arena_max=1:glibc.malloc.mmap_threshold=131072")
}

/// The output of `run`, which sets itself a limit. (Never None here: `job.rs`.)
pub fn limited(run: &mut std::process::Command, _what: &str) -> Option<std::process::Output> {
    Some(felt(run).output().unwrap())
}

/// Not here (`job.rs`).
pub fn is_translated() -> bool {
    false
}

/// What was freed goes back to the system, whose allocator may keep it for the
/// next time: before a test measures what the next step holds.
pub fn settle() {
    dfv_engine::sys::trim();
}

/// What this process uses of it now.
#[cfg(target_os = "linux")]
pub fn committed() -> u64 {
    let pages = std::fs::read_to_string("/proc/self/statm").unwrap();
    // SAFETY: asks for a number.
    pages.split(' ').next().unwrap().parse::<u64>().unwrap() * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64
}

/// What macOS counts as this process' own memory: what it has written to and not given
/// back, whether it lies in memory, is pressed together or swapped out; no files. Now, and
/// the most it ever was. (`getrusage`, asked here before 2026-12-25, knows only a most, so
/// all that was ever used was "kept".)
#[cfg(target_os = "macos")]
fn footprint() -> [u64; 2] {
    // SAFETY: the structure this flavour fills in.
    unsafe {
        let mut now: libc::rusage_info_v4 = std::mem::zeroed();
        let at = &mut now as *mut libc::rusage_info_v4 as *mut libc::rusage_info_t;
        assert_eq!(libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, at), 0);
        [now.ri_phys_footprint, now.ri_lifetime_max_phys_footprint]
    }
}

#[cfg(target_os = "macos")]
pub fn committed() -> u64 {
    footprint()[0]
}

/// What this process has in memory now, files aside. (Addresses alone cost
/// nothing: glibc keeps up to 40 MB of the stacks of threads that have ended.)
/// What glibc keeps for the next request is given back first: 20 to 27 MB after an
/// AVIF on eight threads, as much after nine errors as after a hundred.
#[cfg(target_os = "linux")]
pub fn held() -> u64 {
    #[cfg(target_env = "gnu")]
    // SAFETY: only gives back what is free.
    unsafe {
        libc::malloc_trim(0);
    }
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("RssAnon:")).unwrap();
    line.trim().split(' ').next().unwrap().parse::<u64>().unwrap() << 10
}

/// (Its allocator is asked to give back what it keeps, as glibc's above.)
#[cfg(target_os = "macos")]
pub fn held() -> u64 {
    settle();
    committed()
}

/// Nothing: `held` has them given back first (`job.rs`).
pub fn free_in_heaps() -> u64 {
    0
}

/// What is in use of the blocks this process has from macOS' allocator, and in large ones
/// past it (those of 1 to 8 MB count twice, which only makes it more): not what the allocator keeps of freed ones, which `committed`
/// has too. None where the allocator doesn't count right: it is tried with 64 MB first.
#[cfg(target_os = "macos")]
pub fn in_use() -> Option<u64> {
    fn from_allocator() -> u64 {
        // SAFETY: fills in the struct; no zone: all of them.
        unsafe {
            let mut all: libc::malloc_statistics_t = std::mem::zeroed();
            libc::malloc_zone_statistics(std::ptr::null_mut(), &mut all);
            all.size_in_use as u64
        }
    }
    let before = from_allocator();
    let blocks: Vec<Vec<u8>> = (0..256).map(|_| vec![1; 256 << 10]).collect();
    let with = from_allocator();
    drop(std::hint::black_box(blocks));
    let after = from_allocator();
    // (Only on Apple's chips are there blocks past the allocator: `sys::counted`.)
    let held = if cfg!(target_arch = "aarch64") { dfv_engine::sys::alloc::held() as u64 } else { 0 };
    let right = with >= before + (60 << 20) && after + (60 << 20) <= with;
    println!("told: in use: {} MB, {} with 64 more, {} without; in large blocks {}", before >> 20, with >> 20, after >> 20, held >> 20);
    right.then_some(after + held)
}

/// The most this process ever had in memory; what it asked for and never
/// wrote to doesn't count here, as it does on Windows.
#[cfg(target_os = "linux")]
pub fn peak() -> u64 {
    dfv_engine::sys::peak().unwrap()
}

#[cfg(target_os = "macos")]
pub fn peak() -> u64 {
    footprint()[1]
}

/// How many files, pipes and the like it has open.
pub fn handles() -> usize {
    std::fs::read_dir("/dev/fd").unwrap().count()
}
