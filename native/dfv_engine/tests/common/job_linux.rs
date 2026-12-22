//! `job.rs` for Linux and macOS. On Linux a limit on the addresses this
//! process may use (`RLIMIT_AS`), as the system's own when it promises no more
//! memory. macOS takes such a limit and holds nobody to it: there the
//! program's allocator is told (P6-S5). It answers for this program's own big
//! blocks; what a C library takes for itself passes it by.
#![allow(dead_code)]

/// As the program has it: macOS never refuses memory by itself, and Linux
/// too late.
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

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

/// (The most it ever had in memory: macOS tells no more without its own calls.)
#[cfg(target_os = "macos")]
pub fn committed() -> u64 {
    peak()
}

/// What this process has in memory now, files aside. (Addresses alone cost
/// nothing: glibc keeps up to 40 MB of the stacks of threads that have ended.)
#[cfg(target_os = "linux")]
pub fn held() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("RssAnon:")).unwrap();
    line.trim().split(' ').next().unwrap().parse::<u64>().unwrap() << 10
}

#[cfg(target_os = "macos")]
pub fn held() -> u64 {
    peak()
}

/// The most this process ever had in memory; what it asked for and never
/// wrote to doesn't count here, as it does on Windows.
pub fn peak() -> u64 {
    dfv_engine::sys::peak().unwrap()
}

/// How many files, pipes and the like it has open.
pub fn handles() -> usize {
    std::fs::read_dir("/dev/fd").unwrap().count()
}
