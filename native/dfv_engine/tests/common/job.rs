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

/// Windows on Arm, which runs this program, made for x86-64, by translating it as it goes.
/// (The one made for Arm runs there as any program does.)
pub fn is_translated() -> bool {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn IsWow64Process2(process: isize, its: *mut u16, machine: *mut u16) -> i32;
    }
    let (mut its, mut machine) = (0, 0);
    // SAFETY: this process's pseudo handle and two live numbers.
    assert_ne!(unsafe { IsWow64Process2(GetCurrentProcess(), &mut its, &mut machine) }, 0);
    machine == 0xAA64 && cfg!(target_arch = "x86_64") // IMAGE_FILE_MACHINE_ARM64
}

/// The output of `run`, which sets itself a limit. None, and said, when Windows on Arm
/// ended it, five times one after the other.
///
/// There a process whose memory is used up can be ended on the spot, with
/// STATUS_INSUFFICIENT_RESOURCES; most likely it is the translator, which takes memory of
/// its own from the same limit. The program can't help it (windows-11-arm runner,
/// 2026-12-25): no exception comes (a handler put before all others heard none in 56 such
/// ends), it is so with 64 MB kept from large requests as with 2, the same program on x64
/// never ends so, and no code of ours ends with that number. Any other end counts as ever.
pub fn limited(run: &mut std::process::Command, what: &str) -> Option<std::process::Output> {
    const NO_RESOURCES: i32 = 0xC000_009A_u32 as i32;
    for _ in 0..5 {
        let out = run.output().unwrap();
        if out.status.code() != Some(NO_RESOURCES) || !is_translated() {
            return Some(out);
        }
        println!("told: {what}: Windows on Arm ended the program, 0xC000009A");
    }
    println!("{what}: ended by Windows on Arm each time, with 0xC000009A: skipped");
    None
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

/// Of that, what no part of the program has: free pieces that the C library's and Windows'
/// heaps keep for the next request. libaom asks for thousands of blocks under 1 MB, and on
/// eight threads up to 25 MB stay so; no more after 36 rounds than after twelve (P6-L9).
pub fn free_in_heaps() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct Entry {
        data: usize,
        bytes: u32,
        overhead: u8,
        region: u8,
        flags: u16,
        more: [usize; 3],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcessHeaps(most: u32, heaps: *mut isize) -> u32;
        fn HeapLock(heap: isize) -> i32;
        fn HeapUnlock(heap: isize) -> i32;
        fn HeapWalk(heap: isize, entry: *mut Entry) -> i32;
    }
    /// A block in use, a stretch without memory; a region's head is neither.
    const NOT_FREE: u16 = 1 | 2 | 4;
    let mut heaps = [0; 64];
    let mut free = 0;
    // SAFETY: room for 64; each heap is locked while it is walked, and nothing is asked for then.
    unsafe {
        let n = GetProcessHeaps(64, heaps.as_mut_ptr()) as usize;
        for &heap in &heaps[..n.min(64)] {
            if HeapLock(heap) == 0 {
                continue;
            }
            let mut entry = Entry::default();
            while HeapWalk(heap, &mut entry) != 0 {
                if entry.flags & NOT_FREE == 0 {
                    free += u64::from(entry.bytes);
                }
            }
            HeapUnlock(heap);
        }
    }
    free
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
