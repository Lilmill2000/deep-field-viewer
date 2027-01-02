//! The system calls a worker may make on Arm (ENGINE_DESIGN 5.2). **Not tested on such a
//! machine**: made from the list for x86-64 and the kernel's table for this processor
//! (include/uapi/asm-generic/unistd.h), which has none of the old calls (`open`, `stat`,
//! `access`, `unlink`, `rename`, `readlink`, `poll`, `time`): the C library uses those
//! with a folder's handle, and `ppoll`.

use libc::*;

/// What the filter takes this processor for: `AUDIT_ARCH_AARCH64`. (A 32-bit call, whose
/// numbers mean others, ends the process.)
pub const ARCH: u32 = 0xC000_00B7;

// (The crate has no names for these two.)
#[allow(non_upper_case_globals)]
const SYS_renameat: c_long = 38;
#[allow(non_upper_case_globals)]
const SYS_getrlimit: c_long = 163;
#[allow(non_upper_case_globals)]
const SYS_fchmodat2: c_long = 452;

/// Allowed as they are; the frequent ones first, as they are looked through in this order.
pub const ALLOWED: &[c_long] = &[
    SYS_futex, SYS_sched_yield, SYS_madvise, SYS_munmap, SYS_mprotect, SYS_read, SYS_pread64, SYS_write, SYS_pwrite64,
    SYS_mincore, SYS_brk, SYS_mremap, SYS_openat, SYS_close, SYS_fstat, SYS_newfstatat, SYS_statx,
    SYS_lseek, SYS_readv, SYS_writev, SYS_faccessat, SYS_faccessat2, SYS_getdents64, SYS_getcwd,
    SYS_readlinkat, SYS_statfs, SYS_fstatfs, SYS_fadvise64,
    // (In its own folder only: Landlock.)
    SYS_unlinkat, SYS_renameat, SYS_renameat2, SYS_ftruncate,
    // Threads, and signals to itself.
    SYS_gettid, SYS_getpid, SYS_set_robust_list, SYS_rseq, SYS_set_tid_address, SYS_rt_sigprocmask, SYS_rt_sigaction,
    SYS_rt_sigreturn, SYS_sigaltstack, SYS_sched_getaffinity, SYS_getcpu, SYS_membarrier, SYS_restart_syscall, SYS_exit, SYS_exit_group,
    // What only tells something, or waits.
    SYS_clock_gettime, SYS_clock_getres, SYS_gettimeofday, SYS_clock_nanosleep, SYS_nanosleep, SYS_ppoll, SYS_getrandom,
    SYS_getrusage, SYS_getrlimit, SYS_sysinfo, SYS_uname, SYS_getuid, SYS_geteuid, SYS_getgid, SYS_getegid,
];

/// Refused with EPERM: these work on files that can't be opened, too.
pub const MODES: &[c_long] = &[SYS_fchmod, SYS_fchmodat, SYS_fchmodat2];
