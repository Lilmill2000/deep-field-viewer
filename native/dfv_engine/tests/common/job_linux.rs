//! `job.rs` for Linux: a limit on the addresses this process may use
//! (`RLIMIT_AS`), as the system's own when it promises no more memory.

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
        let new = libc::rlimit { rlim_cur: bytes.unwrap_or(self.0), rlim_max: limit().rlim_max };
        // SAFETY: as above.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_AS, &new) }, 0);
    }
}

/// What this process uses of it now.
pub fn committed() -> u64 {
    let pages = std::fs::read_to_string("/proc/self/statm").unwrap();
    // SAFETY: asks for a number.
    pages.split(' ').next().unwrap().parse::<u64>().unwrap() * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64
}
