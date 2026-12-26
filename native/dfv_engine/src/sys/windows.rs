//! Windows' side of `sys`: only what is asked for on every system under one
//! name. The rest of Windows' calls stay in the files that need them.

use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

pub use super::views::{broken, map, unmap};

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
    match crate::drives::lost_read(file, at, buf.len()).and_then(|()| file.seek_read(buf, at)) {
        // Reading at or past the end of a file is an error on Windows (38).
        Err(e) if e.raw_os_error() == Some(38) => Ok(0),
        Err(e) => {
            if e.raw_os_error().is_some_and(crate::first_look::drive_went) {
                crate::mapped::note_lost();
            }
            Err(e)
        }
        read => read,
    }
}

// -- Stacks that can't grow (P6-W5) ------------------------------------------------
//
// A thread's stack has its addresses from the start, but its memory page by
// page: the page below what is in use is marked, and when it is touched Windows
// takes the next ones. When there is none to be had the program ends with "stack
// overflow", though the stack is nowhere near its end. So some memory is held back
// for them too: apart from `spare`'s, as only the system can put it there.

/// What is held back for them: 42 pieces. (Most of what a thread ever needs it
/// takes at its first work, before anything is short.)
const FOR_STACKS: usize = 1 << 20;

/// What a stack grows by: the pages Windows marks below one of Rust's threads
/// (std has it leave 5 for the report of a stack that is really full, and one).
const PIECE: usize = 6 << 12;

/// Where it is (0: there is none), and how much of it is left, from its beginning on.
static STACKS: AtomicUsize = AtomicUsize::new(0);
static LEFT: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct Raised {
    record: *const Record,
    context: *const u8,
}

/// The beginning of an EXCEPTION_RECORD. (`more` is there only as far as `count` says.)
#[repr(C)]
struct Record {
    code: u32,
    flags: u32,
    next: *const Record,
    from: *const u8,
    count: u32,
    more: [usize; 2],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*const Raised) -> i32) -> *mut u8;
}

/// From the first call on a stack grows also when there is no memory left. `main`
/// calls it first thing; about 10 us. False when there isn't enough memory for
/// that: enough to say so, and no more.
pub fn guard() -> bool {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = dfv_core::api::MEMORY_LEFT.set(memory);
        if let Ok(at) = reserve(FOR_STACKS) {
            STACKS.store(at as usize, Ordering::Release);
            refill();
            // SAFETY: our own addresses.
            if LEFT.load(Ordering::Acquire) == 0 && unsafe { commit(at, 2 * PIECE) } {
                LEFT.store(2 * PIECE, Ordering::Release);
            }
            on_exceptions();
            crate::jpeg::turbo::ready();
        }
    });
    LEFT.load(Ordering::Acquire) > 2 * PIECE
}

/// From the first call on `on_raised` hears of every exception. (`views::map` calls it too.)
pub(super) fn on_exceptions() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: `on_raised` has the form asked for and stays for good.
        unsafe { AddVectoredExceptionHandler(1, on_raised) };
    });
}

/// Hold back again what the stacks have taken, if there is memory again.
pub(super) fn refill() {
    let (at, left) = (STACKS.load(Ordering::Acquire), LEFT.load(Ordering::Acquire));
    // SAFETY: our own addresses; memory that is there already stays as it is.
    if at != 0 && left < FOR_STACKS && unsafe { commit((at + left) as *mut u8, FOR_STACKS - left) } {
        // (Some was taken meanwhile: next time.)
        let _ = LEFT.compare_exchange(left, FOR_STACKS, Ordering::AcqRel, Ordering::Relaxed);
    }
}

const PASS_ON: i32 = 0;
const GO_ON: i32 = -1;

/// A page of a mapped file that can't be read is `views`' to mend, a stack that found no
/// memory `grow`'s. Any other exception is passed on. (It runs in the middle of anything:
/// plain system calls and atomics only.)
unsafe extern "system" fn on_raised(raised: *const Raised) -> i32 {
    const ACCESS_VIOLATION: u32 = 0xC000_0005;
    const IN_PAGE_ERROR: u32 = 0xC000_0006;
    const STACK_OVERFLOW: u32 = 0xC000_00FD;
    // SAFETY: Windows' own description of it.
    let record = unsafe { &*(*raised).record };
    match record.code {
        // (What was to be done there: 0 is a read, 1 a write; and where.)
        ACCESS_VIOLATION | IN_PAGE_ERROR if record.count >= 2 && record.more[0] < 2 => {
            if super::views::on_lost(record.more[1], record.more[0] == 1) {
                return GO_ON;
            }
            // SAFETY: plain calls.
            while record.more[1] < 1 << 16 && unsafe { in_the_heif_codec(record.from) } {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
            PASS_ON
        }
        // SAFETY: on the stack it is about.
        STACK_OVERFLOW => unsafe { grow(raised) },
        _ => PASS_ON,
    }
}

/// Whether `code` is of Windows' HEIF codec or HEVC decoder. Refused memory, their own
/// threads write to address 0, and the program ended (P6-W5d's review: 18 of 520 loads in a
/// job whose limit fell). A thread of theirs stops there for good instead; whoever waits
/// for it is told that there is no memory, as with those that wait for ever
/// (`small::crew`: every call into them is one that can be left).
unsafe fn in_the_heif_codec(code: *const u8) -> bool {
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::*;
    let mut of = HMODULE::default();
    // SAFETY: an address, no name; and names.
    unsafe {
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, PCWSTR(code.cast()), &mut of).is_ok()
            && [w!("HEVCDECODER_STORE.dll"), w!("msheif_store.dll")].into_iter().any(|name| GetModuleHandleW(name).is_ok_and(|m| m == of))
    }
}

/// Windows found no memory for the pages below a stack: it gets a piece of ours,
/// marked as Windows marks it, and goes on; all work is told to stop. A stack that is
/// really full is passed on. (It runs on that very stack.)
unsafe fn grow(raised: *const Raised) -> i32 {
    use windows::Win32::System::Memory::*;
    // SAFETY: this thread's stack, whose pages
    // below those in use are nobody's; a piece that no other thread got.
    unsafe {
        if STACKS.load(Ordering::Acquire) == 0 {
            return PASS_ON; // (`guard` was never called.)
        }
        // Its addresses from the lowest on: those without memory yet, then those in use.
        let look = |at: *const _| {
            let mut found = MEMORY_BASIC_INFORMATION::default();
            VirtualQuery(Some(at), &mut found, size_of::<MEMORY_BASIC_INFORMATION>());
            found
        };
        let end = look((&raw const raised).cast()).AllocationBase;
        let free = look(end);
        if free.State != MEM_RESERVE || free.RegionSize < 2 * PIECE {
            return PASS_ON;
        }
        super::spare::stop_all(1000);
        let below = (end as usize + free.RegionSize - PIECE) as *const _;
        while let Ok(left) = LEFT.try_update(Ordering::AcqRel, Ordering::Acquire, |left| left.checked_sub(PIECE)) {
            decommit((STACKS.load(Ordering::Acquire) + left - PIECE) as *mut u8, PIECE);
            // (Another may have been quicker: then the next piece.)
            if !VirtualAlloc(Some(below), PIECE, MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD).is_null() {
                return GO_ON;
            }
        }
        // The work that was stopped gives its memory back.
        for _ in 0..2000 {
            std::thread::sleep(std::time::Duration::from_millis(1));
            if !VirtualAlloc(Some(below), PIECE, MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD).is_null() {
                return GO_ON;
            }
        }
    }
    PASS_ON
}
