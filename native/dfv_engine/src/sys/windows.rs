//! Windows' side of `sys`: only what is asked for on every system under one
//! name. The rest of Windows' calls stay in the files that need them.

use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;
use std::path::Path;

/// The size of a page of memory.
pub fn page() -> usize {
    4096
}

/// Whether this process can have `bytes` more memory and `spare` besides: by
/// what Windows has left to promise (memory and page file) and by the limit of
/// the job the process runs in, if there is one. About 3 us.
///
/// Only when Windows has too little left is that much asked for and given back,
/// which has it make the page file larger if it may (and when the limit is on
/// all of the job's processes together: what they use, Windows doesn't say).
/// Always asking would be simpler, but for that moment the other threads would
/// find nothing.
pub fn room_for(bytes: usize, spare: usize) -> bool {
    use windows::Win32::System::JobObjects::*;
    use windows::Win32::System::Memory::{VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE};
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let wanted = bytes.saturating_add(spare);
    let mut job = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let mut used = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    let mut system = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: live structs of the sizes given; no job: this process's own. The
    // new block of memory is nobody else's, and goes back at once.
    unsafe {
        let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        // (Fails, and leaves no limits, when there is no job.)
        let _ = QueryInformationJobObject(None, JobObjectExtendedLimitInformation, &raw mut job as *mut _, size, None);
        let limits = job.BasicLimitInformation.LimitFlags;
        if limits.contains(JOB_OBJECT_LIMIT_PROCESS_MEMORY)
            && K32GetProcessMemoryInfo(GetCurrentProcess(), &mut used, used.cb).as_bool()
            && job.ProcessMemoryLimit.saturating_sub(used.PagefileUsage) < wanted
        {
            return false;
        }
        let left = GlobalMemoryStatusEx(&mut system).is_ok() && system.ullAvailPageFile >= wanted as u64;
        if left && !limits.contains(JOB_OBJECT_LIMIT_JOB_MEMORY) {
            return true;
        }
        let p = VirtualAlloc(None, wanted, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        !p.is_null() && VirtualFree(p, 0, MEM_RELEASE).is_ok()
    }
}

/// Room for `len` bytes among this process's addresses, without memory behind
/// it (`commit`). To be given back with `unreserve`.
pub fn reserve(len: usize) -> io::Result<*mut u8> {
    use windows::Win32::System::Memory::{VirtualAlloc, MEM_RESERVE, PAGE_READWRITE};
    // SAFETY: new addresses, wherever Windows likes.
    let p = unsafe { VirtualAlloc(None, len, MEM_RESERVE, PAGE_READWRITE) };
    if p.is_null() { Err(io::Error::last_os_error()) } else { Ok(p.cast()) }
}

/// Have memory behind the pages of `ptr..ptr + len`: zeros where there was
/// none. False when there is none to be had.
///
/// # Safety
/// The range lies inside one `reserve`.
pub unsafe fn commit(ptr: *mut u8, len: usize) -> bool {
    use windows::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, PAGE_READWRITE};
    // SAFETY: the caller's promise.
    len == 0 || !unsafe { VirtualAlloc(Some(ptr as *const _), len, MEM_COMMIT, PAGE_READWRITE) }.is_null()
}

/// Give the memory behind whole pages back; their addresses stay ours.
///
/// # Safety
/// As `commit`; nothing uses what is there any more.
pub unsafe fn decommit(ptr: *mut u8, len: usize) {
    use windows::Win32::System::Memory::{VirtualFree, MEM_DECOMMIT};
    if len > 0 {
        // SAFETY: the caller's promise.
        let _ = unsafe { VirtualFree(ptr.cast(), len, MEM_DECOMMIT) };
    }
}

/// Give back what `reserve` gave, with the memory behind it.
///
/// # Safety
/// `ptr` and `len` are `reserve`'s, and nothing uses them any more.
pub unsafe fn unreserve(ptr: *mut u8, _len: usize) {
    use windows::Win32::System::Memory::{VirtualFree, MEM_RELEASE};
    // SAFETY: the caller's promise.
    let _ = unsafe { VirtualFree(ptr.cast(), 0, MEM_RELEASE) };
}

/// The memory this process can still commit, in bytes, never more than a job
/// that holds it allows; None when Windows doesn't say. (Its answer to a
/// request can be a "yes" beyond this, where the paging file grows.)
pub fn memory() -> Option<u64> {
    use windows::Win32::System::JobObjects::{
        JobObjectExtendedLimitInformation, QueryInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut all = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let mut job = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
    // SAFETY: live structures of the sizes given; no job named: this process's own.
    let held = unsafe {
        GlobalMemoryStatusEx(&mut all).ok()?;
        QueryInformationJobObject(None, JobObjectExtendedLimitInformation, &mut job as *mut _ as *mut _, size, None).is_ok()
    };
    let limits = [(JOB_OBJECT_LIMIT_PROCESS_MEMORY, job.ProcessMemoryLimit), (JOB_OBJECT_LIMIT_JOB_MEMORY, job.JobMemoryLimit)];
    let limit = limits.iter().filter(|(flag, _)| held && job.BasicLimitInformation.LimitFlags.contains(*flag)).map(|l| l.1 as u64).min();
    let Some(limit) = limit else { return Some(all.ullAvailPageFile) };
    let mut own = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: this process's pseudo handle and a live structure of the size it says.
    if !unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut own, own.cb) }.as_bool() {
        return None;
    }
    Some(all.ullAvailPageFile.min(limit.saturating_sub(own.PagefileUsage as u64)))
}

/// The bytes that this user can still write on the disk `folder` is on; None
/// when Windows doesn't say. (A drive that sleeps or is far away takes its time.)
pub fn disk_left(folder: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let name: Vec<u16> = crate::paths::long_path(folder).as_os_str().encode_wide().chain(Some(0)).collect();
    let mut left = 0;
    // SAFETY: a NUL-terminated name and a number to write to.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(name.as_ptr()), Some(&mut left), None, None) }.ok()?;
    Some(left)
}

/// Read into `buf` from byte `at` of `file`: how many bytes came (0 at its end).
pub fn read_at(file: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    match file.seek_read(buf, at) {
        // Reading at or past the end of a file is an error on Windows (38).
        Err(e) if e.raw_os_error() == Some(38) => Ok(0),
        read => read,
    }
}
