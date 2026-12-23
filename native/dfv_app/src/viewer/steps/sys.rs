//! What the steps count, on Linux and macOS (P6-L5). Both tell the CPU time to
//! the nanosecond, so "cycles" are that here, and the counter is the clock.

use std::sync::atomic::{AtomicU64, Ordering};

/// A thread that any other may ask the times of: its number on Linux, its port
/// on macOS. (Of one that has ended nothing is told.)
pub type Handle = u32;

fn clock(which: libc::clockid_t) -> Option<u64> {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: one timespec to write.
    (unsafe { libc::clock_gettime(which, &mut t) } == 0).then_some(t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64)
}

pub fn tsc() -> u64 {
    clock(libc::CLOCK_MONOTONIC).unwrap_or(0)
}

/// The process's CPU time (every thread, user and kernel).
pub fn process_cycles() -> u64 {
    clock(libc::CLOCK_PROCESS_CPUTIME_ID).unwrap_or(0)
}

fn usage() -> Option<libc::rusage> {
    // SAFETY: numbers only, for which zeros are fine; one of them to write.
    unsafe {
        let mut u: libc::rusage = std::mem::zeroed();
        (libc::getrusage(libc::RUSAGE_SELF, &mut u) == 0).then_some(u)
    }
}

/// The process's user and kernel CPU-seconds.
pub fn process_cpu() -> (f64, f64) {
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    usage().map_or((f64::NAN, f64::NAN), |u| (secs(u.ru_utime), secs(u.ru_stime)))
}

/// (page faults, private bytes, resident set, its peak, peak private).
pub fn memory() -> (u32, u64, u64, u64, u64) {
    /// The most private bytes seen at a look (Linux doesn't keep them).
    static MOST: AtomicU64 = AtomicU64::new(0);
    let faults = usage().map_or(0, |u| (u.ru_minflt + u.ru_majflt) as u32);
    let (private, ws, peak_ws, peak) = held().unwrap_or_default();
    (faults, private, ws, peak_ws, peak.max(MOST.fetch_max(private, Ordering::Relaxed)).max(private))
}

pub use each::{here, thread_cpu, thread_cycles, threads_now};
use each::held;

#[cfg(target_os = "linux")]
mod each {
    use super::*;

    pub fn here() -> (u32, Handle) {
        // SAFETY: no arguments.
        let id = unsafe { libc::syscall(libc::SYS_gettid) } as u32;
        (id, id)
    }

    /// The bytes of a line of /proc/self/status ("VmRSS:	   12345 kB").
    fn kb(status: &str, name: &str) -> u64 {
        let line = status.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':'));
        line.and_then(|l| l.split_whitespace().next()?.parse::<u64>().ok()).map_or(0, |n| n << 10)
    }

    /// (private, resident, its peak, peak private): private is what belongs
    /// to no file, in memory or swapped out.
    pub fn held() -> Option<(u64, u64, u64, u64)> {
        let s = std::fs::read_to_string("/proc/self/status").ok()?;
        Some((kb(&s, "RssAnon") + kb(&s, "VmSwap"), kb(&s, "VmRSS"), kb(&s, "VmHWM"), 0))
    }

    /// The clock of a thread's CPU time (`pthread_getcpuclockid`'s, made from
    /// its number: that may be asked for a thread that has ended).
    pub fn thread_cycles(t: Handle) -> u64 {
        clock((!(t as libc::clockid_t) << 3) | 6).unwrap_or(0)
    }

    pub fn thread_cpu(t: Handle) -> Option<(f64, f64)> {
        let stat = std::fs::read_to_string(format!("/proc/self/task/{t}/stat")).ok()?;
        // (After its name, which may hold anything: the 14th and the 15th.)
        let mut rest = stat[stat.rfind(')')? + 1..].split_whitespace().skip(11);
        // SAFETY: a number is asked for.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        let mut secs = || Some(rest.next()?.parse::<f64>().ok()? / hz);
        Some((secs()?, secs()?))
    }

    /// Every live thread of this process: (id, name, user s, kernel s, cycles).
    /// The name is the first 15 bytes of what it was called; one that was
    /// given none has that of the thread that made it, which is told as none.
    pub fn threads_now() -> Vec<(u32, String, f64, f64, u64)> {
        let name = |t: u32| std::fs::read_to_string(format!("/proc/self/task/{t}/comm")).unwrap_or_default();
        let main = name(std::process::id());
        let Ok(tasks) = std::fs::read_dir("/proc/self/task") else { return Vec::new() };
        let ids = tasks.filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok());
        ids.filter_map(|t: u32| {
            let (u, k) = thread_cpu(t)?;
            let name = Some(name(t)).filter(|n| *n != main).unwrap_or_default();
            Some((t, name.trim_end().into(), u, k, thread_cycles(t)))
        })
        .collect()
    }
}

#[cfg(target_os = "macos")]
mod each {
    use super::*;

    extern "C" {
        fn mach_port_deallocate(task: libc::mach_port_t, name: libc::mach_port_t) -> libc::kern_return_t;
    }

    fn task() -> libc::mach_port_t {
        // SAFETY: a number that never changes.
        #[allow(deprecated)] // (libc would have a crate of its own for this)
        unsafe {
            libc::mach_task_self()
        }
    }

    pub fn here() -> (u32, Handle) {
        // SAFETY: the port of the calling thread, which stays its own.
        let port = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
        (port, port)
    }

    /// (private, resident, its peak, peak private), as Activity Monitor counts.
    pub fn held() -> Option<(u64, u64, u64, u64)> {
        // SAFETY: numbers only; one of version 4 to write, as asked for.
        let r = unsafe {
            let mut r: libc::rusage_info_v4 = std::mem::zeroed();
            let to = (&mut r as *mut libc::rusage_info_v4).cast();
            (libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, to) == 0).then_some(r)?
        };
        // (Bytes here; Linux has kB.)
        let peak_ws = usage().map_or(0, |u| u.ru_maxrss as u64);
        Some((r.ri_phys_footprint, r.ri_resident_size, peak_ws, r.ri_lifetime_max_phys_footprint))
    }

    fn info(t: Handle) -> Option<libc::thread_extended_info> {
        // SAFETY: numbers only; one of them to write, its size given.
        unsafe {
            let mut i: libc::thread_extended_info = std::mem::zeroed();
            let mut n = libc::THREAD_EXTENDED_INFO_COUNT;
            let to = (&mut i as *mut libc::thread_extended_info).cast();
            (libc::thread_info(t, libc::THREAD_EXTENDED_INFO as _, to, &mut n) == 0).then_some(i)
        }
    }

    pub fn thread_cycles(t: Handle) -> u64 {
        info(t).map_or(0, |i| i.pth_user_time + i.pth_system_time)
    }

    pub fn thread_cpu(t: Handle) -> Option<(f64, f64)> {
        info(t).map(|i| (i.pth_user_time as f64 / 1e9, i.pth_system_time as f64 / 1e9))
    }

    /// Every live thread of this process: (id, name, user s, kernel s, cycles).
    pub fn threads_now() -> Vec<(u32, String, f64, f64, u64)> {
        let mut out = Vec::new();
        // SAFETY: the kernel makes the list, `n` ports long; each port and
        // the list are given back here.
        unsafe {
            let (mut list, mut n) = (std::ptr::null_mut(), 0);
            if libc::task_threads(task(), &mut list, &mut n) != 0 {
                return out;
            }
            for &t in std::slice::from_raw_parts(list, n as usize) {
                if let Some(i) = info(t) {
                    let name: Vec<u8> = i.pth_name.iter().map(|c| *c as u8).take_while(|c| *c != 0).collect();
                    let (u, k) = (i.pth_user_time, i.pth_system_time);
                    out.push((t, String::from_utf8_lossy(&name).into_owned(), u as f64 / 1e9, k as f64 / 1e9, u + k));
                }
                mach_port_deallocate(task(), t);
            }
            libc::vm_deallocate(task(), list as _, n as usize * std::mem::size_of::<u32>());
        }
        out
    }
}
