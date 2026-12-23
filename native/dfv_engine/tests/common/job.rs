//! A limit on what this process may commit, as a full or a small PC gives:
//! for tests that run in a child process of their own. A module by itself
//! (`#[path = "common/job.rs"] mod job;`). And what the process holds, for
//! tests that count it. `job_linux.rs` is the same for the other systems.
#![allow(dead_code)]

/// JOBOBJECT_EXTENDED_LIMIT_INFORMATION.
#[repr(C)]
#[derive(Default)]
struct Limits {
    times: [i64; 2],
    flags: u32,
    working_set: [usize; 2],
    processes: u32,
    affinity: usize,
    classes: [u32; 2],
    io: [u64; 6],
    process_memory: usize,
    rest: [usize; 3],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const u8, name: *const u16) -> isize;
    fn SetInformationJobObject(job: isize, class: i32, info: *const Limits, size: u32) -> i32;
    fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
    fn GetCurrentProcess() -> isize;
}

/// A job that holds this process alone, for as long as it runs.
pub struct Job(isize);

impl Job {
    /// No limit on memory yet. A crash ends the process without Windows' error box.
    pub fn of_this_process() -> Job {
        // SAFETY: plain calls; the job's handle stays open.
        unsafe {
            let job = Job(CreateJobObjectW(std::ptr::null(), std::ptr::null()));
            assert_ne!(job.0, 0);
            job.set(None);
            assert_ne!(AssignProcessToJobObject(job.0, GetCurrentProcess()), 0);
            job
        }
    }

    /// The process may commit no more than `bytes` in all; None for no limit.
    pub fn set(&self, bytes: Option<u64>) {
        // JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, _PROCESS_MEMORY.
        let limits = Limits {
            flags: 0x400 | if bytes.is_some() { 0x100 } else { 0 },
            process_memory: bytes.unwrap_or(0) as usize,
            ..Default::default()
        };
        // SAFETY: class 9 takes this struct, of this size.
        assert_ne!(unsafe { SetInformationJobObject(self.0, 9, &limits, std::mem::size_of::<Limits>() as u32) }, 0);
    }
}

/// `run` such that the limit it sets itself is felt as it is told: nothing to do on Windows.
pub fn felt(run: &mut std::process::Command) -> &mut std::process::Command {
    run
}

/// What was freed goes back to the system: Windows keeps none of it.
pub fn settle() {}

fn counters() -> windows::Win32::System::ProcessStatus::PROCESS_MEMORY_COUNTERS {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: this process's pseudo handle and a live struct of the size it says.
    assert!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) }.as_bool());
    m
}

/// What this process holds now: on Windows all it has committed.
pub fn held() -> u64 {
    committed()
}

/// What this process has committed now.
pub fn committed() -> u64 {
    counters().PagefileUsage as u64
}

/// The most it ever had committed.
pub fn peak() -> u64 {
    counters().PeakPagefileUsage as u64
}

/// How many handles it has open.
pub fn handles() -> usize {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut handles = 0;
    // SAFETY: this process's pseudo handle and a live number.
    unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut handles) }.unwrap();
    handles as usize
}
