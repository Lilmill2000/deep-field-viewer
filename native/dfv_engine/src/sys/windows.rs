//! Windows' side of `sys`: only what is asked for on every system under one
//! name. The rest of Windows' calls stay in the files that need them.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};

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

/// `size` bytes that this process can count on from now on; no page of them is there until it
/// is used. Null when there are none to be had. To be given back with `give_back`.
pub(super) fn promise(size: usize) -> *mut u8 {
    use windows::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE};
    // SAFETY: new pages of our own.
    unsafe { VirtualAlloc(None, size, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast()
}

/// # Safety
/// `at` is `promise`'s, and nothing uses it any more.
pub(super) unsafe fn give_back(at: *mut u8) {
    // SAFETY: the caller's promise.
    unsafe { unreserve(at, 0) }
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

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlDllShutdownInProgress() -> u8;
}

/// (`sys::is_ending`.)
pub(super) fn is_ending() -> bool {
    // SAFETY: a plain question, answered from a variable of ntdll's.
    unsafe { RtlDllShutdownInProgress() != 0 }
}

// -- Before `main` (P6-H2) ----------------------------------------------------------
//
// The C++ libraries in the program make tables of theirs before Rust begins. With the
// 0.6 MB for them not there one threw std::bad_alloc (a table of libjxl's), and as nobody catches
// that there the program ended in "terminate called" and 3.

#[cfg(all(target_arch = "x86_64", target_env = "gnu"))]
extern "C" {
    #[link_name = "_ZSt13set_terminatePFvvE"]
    fn set_terminate(to: extern "C" fn()) -> extern "C" fn();
}

/// What libstdc++ had there; 0: `before_rust` wasn't called.
#[cfg(all(target_arch = "x86_64", target_env = "gnu"))]
static ENDS_IT: AtomicUsize = AtomicUsize::new(0);

#[cfg(all(target_arch = "x86_64", target_env = "gnu"))]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(which: u32) -> *mut u8;
    fn WriteFile(to: *mut u8, bytes: *const u8, n: u32, wrote: *mut u32, _: *mut u8) -> i32;
}

/// Called before all that (`dfv_app`'s main.rs): a refusal there is said in words, and the
/// program ends with 1, as when `guard` finds too little.
#[cfg(all(target_arch = "x86_64", target_env = "gnu"))]
pub extern "C" fn before_rust() {
    extern "C" fn none_to_start_with() {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        // SAFETY: plain calls with bytes that live. (Not by `exit`: nothing has begun yet that
        // would have to end, and what ends it may want memory.)
        unsafe {
            let err = GetStdHandle(-12i32 as u32);
            for bytes in [crate::messages::NO_MEMORY_START.as_bytes(), b"\n"] {
                let mut wrote = 0;
                WriteFile(err, bytes.as_ptr(), bytes.len() as u32, &mut wrote, std::ptr::null_mut());
            }
            let _ = TerminateProcess(GetCurrentProcess(), 1);
        }
    }
    // SAFETY: libstdc++'s own function; `guard` puts back what was there.
    ENDS_IT.store(unsafe { set_terminate(none_to_start_with) } as usize, Ordering::Release);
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

/// Memory held back that nothing lies in: whoever needs some has a piece of it taken back by
/// the system, which then has that much to give.
struct Pages {
    size: usize,
    piece: usize,
    /// Where it is (0: there is none).
    at: AtomicUsize,
    /// How much of it is left, from its beginning on; in the upper half how often a piece was given,
    /// so that `refill` sees that some was even if as much is left again.
    left: AtomicU64,
    /// How many threads are giving a piece back at this moment.
    giving: AtomicUsize,
}

static STACKS: Pages = Pages::new(FOR_STACKS, PIECE);

impl Pages {
    const fn new(size: usize, piece: usize) -> Pages {
        Pages { size, piece, at: AtomicUsize::new(0), left: AtomicU64::new(0), giving: AtomicUsize::new(0) }
    }

    fn left(&self) -> usize {
        Self::part_of(self.left.load(Ordering::Acquire))
    }

    /// How much is left, of what `left` says.
    fn part_of(left: u64) -> usize {
        left as u32 as usize
    }

    /// Its addresses, once.
    fn begin(&self) -> bool {
        let at = reserve(self.size);
        if let Ok(at) = &at {
            self.at.store(*at as usize, Ordering::Release);
        }
        at.is_ok()
    }

    /// Hold back again what was taken, if there is memory again. (Not while a piece is on its way back,
    /// nor if one was given since: it would go after it had been counted as held again.)
    fn refill(&self) {
        let (at, was) = (self.at.load(Ordering::Acquire), self.left.load(Ordering::Acquire));
        let left = Self::part_of(was);
        // SAFETY: our own addresses; memory that is there already stays as it is.
        if at != 0 && left < self.size && self.giving.load(Ordering::Acquire) == 0 && unsafe { commit((at + left) as *mut u8, self.size - left) } {
            // (Some was taken meanwhile: next time.)
            let _ = self.left.compare_exchange(was, was + (self.size - left) as u64, Ordering::AcqRel, Ordering::Relaxed);
        }
    }

    /// The system gets a piece back, as long as `keep` stays held: false when it wouldn't.
    fn give(&self, keep: usize) -> bool {
        self.giving.fetch_add(1, Ordering::AcqRel);
        let given = self.give_one(keep);
        self.giving.fetch_sub(1, Ordering::AcqRel);
        given
    }

    fn give_one(&self, keep: usize) -> bool {
        let one_less = |was: u64| {
            let left = Self::part_of(was).checked_sub(self.piece).filter(|l| *l >= keep)?;
            Some((was >> 32).wrapping_add(1) << 32 | left as u64)
        };
        let Ok(was) = self.left.try_update(Ordering::AcqRel, Ordering::Acquire, one_less) else {
            return false;
        };
        let left = Self::part_of(was);
        // SAFETY: our own addresses, and this piece of them is this call's alone.
        unsafe { decommit((self.at.load(Ordering::Acquire) + left - self.piece) as *mut u8, self.piece) };
        true
    }
}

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
        #[cfg(all(target_arch = "x86_64", target_env = "gnu"))]
        if let before @ 1.. = ENDS_IT.swap(0, Ordering::AcqRel) {
            // SAFETY: libstdc++'s own function, and the one it had there.
            unsafe { set_terminate(std::mem::transmute::<usize, extern "C" fn()>(before)) };
        }
        let _ = dfv_core::api::MEMORY_LEFT.set(memory);
        if STACKS.begin() {
            STACKS.refill();
            // SAFETY: our own addresses.
            if STACKS.left() == 0 && unsafe { commit(STACKS.at.load(Ordering::Acquire) as *mut u8, 2 * PIECE) } {
                STACKS.left.store(2 * PIECE as u64, Ordering::Release);
            }
            on_exceptions();
            for_threads();
            crate::jpeg::turbo::ready();
        }
    });
    STACKS.left() > 2 * PIECE
}

/// From the first call on `on_raised` hears of every exception. (`views::map` calls it too.)
pub(super) fn on_exceptions() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: `on_raised` has the form asked for and stays for good.
        unsafe { AddVectoredExceptionHandler(1, on_raised) };
    });
}

/// Hold back again what the stacks and the threads that began have taken, if there is memory again.
pub(super) fn refill() {
    STACKS.refill();
    HEAPS.refill();
    hold();
}

// -- Threads that begin when there is no memory (P6-N3g) ---------------------------
//
// A thread's first steps take from Windows' heap where nobody can be told "no": the place
// for the thread's own values (Rust's std ends the program without it: "failed to set FLS
// value"), and on Arm the C library's record of the thread (ucrtbase.dll ends the program
// without it, and says nothing; msvcrt.dll, x86-64's, makes it before it starts the thread).
// Whether there is room is asked before a thread is started, but it may be gone when it
// begins, and the C libraries start theirs themselves. So these things are made as Windows
// announces the thread, before anyone else's code runs on it, and some blocks are held in
// the heap for them.

/// The blocks. A thread needs some 2 KB of them; it goes on when that much is left as well for
/// what its first steps ask for next (with more than 64 of Windows' indexes in use, 8 KB at once).
///
/// More than 16 KB each: up to there Windows' heap turns to serving a size that is often asked for
/// from a store of that size's own, and a block given back to it is no room for any other request.
/// With 12 KB the blocks were used up for good, one in each shortage, and after some 15 there was none.
const FOR_THREADS: usize = 16;
const BLOCK: Layout = Layout::new::<[u64; 2560]>();

static BLOCKS: [AtomicPtr<u8>; FOR_THREADS] = [const { AtomicPtr::new(std::ptr::null_mut()) }; FOR_THREADS];

/// The index of a value of each thread's that is there to have Windows make the place for them.
static OWN: AtomicU32 = AtomicU32::new(NONE);
const NONE: u32 = u32::MAX;

/// Windows has two kinds of heap. In the older one, which programs on x86-64 have, a block that
/// is given back serves any smaller request. In the newer one ("segment heap", which Windows 11
/// gives them on Arm, as we conclude from what failed there: `no_memory_many` prints which it is) small blocks come from pages of their own size alone, and where there is
/// none of the size it wants new pages: all 16 blocks were given back, and the thread still
/// waited (GitHub, 2026-12-29, 2 of 31 shortages; here with that heap, in 18 of 30). It needs
/// memory that no heap has, some 100 KB for 60 threads. So some is held for that as well.
static HEAPS: Pages = Pages::new(512 << 10, 16 << 10);

type Begins = unsafe extern "system" fn(*mut u8, u32, *mut u8);

/// Where Windows looks for whom to tell of a new thread.
#[used]
#[unsafe(link_section = ".CRT$XLB")]
static TOLD: Begins = begins;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn FlsAlloc(ends: *const u8) -> u32;
    fn FlsSetValue(index: u32, value: usize) -> i32;
    fn Sleep(ms: u32);
    fn GetTickCount64() -> u64;
}

#[cfg(not(target_arch = "x86_64"))]
unsafe extern "C" {
    /// 0, or an error where the C library has no record of this thread and can't make one.
    fn _set_errno(value: i32) -> i32;
}

fn for_threads() {
    // SAFETY: a static that nobody writes to. (Read, so that the linker keeps it.)
    unsafe { (&raw const TOLD).read_volatile() };
    HEAPS.begin();
    HEAPS.refill();
    hold();
    // SAFETY: a plain call.
    OWN.store(unsafe { FlsAlloc(std::ptr::null()) }, Ordering::Release);
    #[cfg(not(target_arch = "x86_64"))]
    if begun() {
        ends::make_room();
    }
}

/// Where the system itself has each thread's own values (Arm), std notes those that have an end in
/// a list of the thread's. It grows as they are first used, to 4, 8, 16 ... of them, in Windows' heap, and
/// refused that std ends the program ("Failed to grow TLS destructor list": GitHub, 2026-12-30). So it
/// is grown at a thread's beginning, by values of no use: with the 33rd it has room for 64. All of the
/// engine's, its crates' and std's that have an end are some 19, and the window's some 14 more, never
/// all on one thread.
#[cfg(not(target_arch = "x86_64"))]
mod ends {
    use super::{GlobalAlloc, Layout, System};

    struct Ends;

    impl Drop for Ends {
        fn drop(&mut self) {}
    }

    macro_rules! values {
        ($($name:ident)*) => {
            thread_local! { $(static $name: Ends = const { Ends };)* }

            /// The list gets its room, once for each thread. (Whoever calls it has asked `fits`.)
            pub fn make_room() {
                $(let _ = $name.try_with(|_| ());)*
            }

            const _: () = assert!([$(stringify!($name)),*].len() == 33);
        };
    }
    values!(A0 A1 A2 A3 A4 A5 A6 A7 B0 B1 B2 B3 B4 B5 B6 B7 C0 C1 C2 C3 C4 C5 C6 C7 D0 D1 D2 D3 D4 D5 D6 D7 E0);

    /// Whether Windows' heap has what the list takes on its way there: 16 bytes for each.
    pub fn fits() -> bool {
        let of = |n: usize| Layout::new::<[usize; 2]>().repeat(n).map(|(all, _)| all);
        let sizes = [4, 8, 16, 32, 64].map(|n| of(n).expect("1 KB at the most"));
        // SAFETY: none is of size 0, and each goes back as it was asked for.
        let blocks = sizes.map(|size| unsafe { System.alloc(size) });
        for (block, size) in blocks.into_iter().zip(sizes) {
            if !block.is_null() {
                // SAFETY: as above.
                unsafe { System.dealloc(block, size) };
            }
        }
        blocks.iter().all(|block| !block.is_null())
    }
}

/// Hold the blocks that aren't held.
#[inline(never)]
fn hold() {
    for held in &BLOCKS {
        if held.load(Ordering::Relaxed).is_null() {
            // SAFETY: not of size 0.
            let block = unsafe { System.alloc(BLOCK) };
            if block.is_null() {
                return;
            }
            if held.compare_exchange(std::ptr::null_mut(), block, Ordering::AcqRel, Ordering::Relaxed).is_err() {
                // SAFETY: just taken; another thread was quicker.
                unsafe { System.dealloc(block, BLOCK) };
            }
        }
    }
}

/// A small request was refused: Windows' heap gets half of what is held for it. On x86-64
/// Rust's std asks it, not our allocator, for each of a thread's own values at its first use,
/// and ends the program without ("Allocation failure"). None of what we ask for reaches the
/// heap by then (`spare::keeps_away`).
pub(super) fn for_std() {
    for held in &BLOCKS[..FOR_THREADS / 2] {
        let block = held.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !block.is_null() {
            // SAFETY: ours, and in nobody's place any more.
            unsafe { System.dealloc(block, BLOCK) };
        }
    }
    while HEAPS.give(HEAPS.size / 2) {}
}

/// Make what this thread needs at its beginning: false when some of it can't be had.
#[inline(never)]
fn begun() -> bool {
    // SAFETY: our own index, whose value nobody reads; plain calls; a block just taken.
    unsafe {
        if FlsSetValue(OWN.load(Ordering::Acquire), 1) == 0 {
            return false;
        }
        #[cfg(not(target_arch = "x86_64"))]
        if _set_errno(0) != 0 || !ends::fits() {
            return false;
        }
        // (Room in the older kind of heap is a block of it; the newer one makes room for whatever
        // is asked for next of memory that it doesn't have yet.)
        if heap_kind() == "segment" {
            let pages = promise(4 * HEAPS.piece);
            return !pages.is_null() && { give_back(pages); true };
        }
        let block = System.alloc(BLOCK);
        if !block.is_null() {
            System.dealloc(block, BLOCK);
        }
        !block.is_null()
    }
}

/// How many threads found too little at their beginning, or for their stack, with all that is
/// held given back.
static WAITED: AtomicUsize = AtomicUsize::new(0);

/// For the tests, which ask when there is nothing left (it takes no memory): how many threads had
/// to wait so far, at their beginning (`begins`) or for their stack (`grow`).
pub fn threads_that_waited() -> usize {
    WAITED.load(Ordering::Acquire)
}

/// For the tests, as `threads_that_waited`: what is held now, as the number of blocks for threads
/// that begin, and as bytes for Windows' heap and for stacks.
pub fn held_for_threads() -> [usize; 3] {
    let blocks = BLOCKS.iter().filter(|b| !b.load(Ordering::Acquire).is_null()).count();
    [blocks, HEAPS.left(), STACKS.left()]
}

/// Which kind of heap Windows gave this process (by its mark: no call tells).
pub fn heap_kind() -> &'static str {
    use windows::Win32::System::Memory::GetProcessHeap;
    // SAFETY: the heap's own first bytes, which are there as long as the process.
    match unsafe { GetProcessHeap() }.map(|heap| unsafe { heap.0.cast::<u32>().add(4).read() }) {
        Ok(0xDDEE_DDEE) => "segment",
        Ok(0xFFEE_FFEE) => "plain",
        _ => "?",
    }
}

/// Look whether it is `ready` until it is, for `WAIT` at the most. (By the clock: a `Sleep(1)`
/// takes up to 17 ms, and no other thread can begin or end meanwhile.)
fn waits(mut ready: impl FnMut() -> bool) -> bool {
    // SAFETY: plain calls.
    let since = unsafe { GetTickCount64() };
    while unsafe { GetTickCount64() } - since < WAIT {
        unsafe { Sleep(1) };
        if ready() {
            return true;
        }
    }
    false
}

/// In milliseconds.
const WAIT: u64 = 2000;

/// Windows calls it on every new thread first of all, with its lock held for which other threads
/// wait that begin or end: no panic, and nothing of std's that is each thread's own.
unsafe extern "system" fn begins(_: *mut u8, why: u32, _: *mut u8) {
    const THREAD_BEGINS: u32 = 2;
    if why != THREAD_BEGINS || OWN.load(Ordering::Acquire) == NONE {
        return;
    }
    if begun() || begun_with_what_is_held() {
        // (These are std's, but the system has made room for them by now, and `begun` for their list.)
        #[cfg(not(target_arch = "x86_64"))]
        ends::make_room();
    }
}

/// `begun`, as what is held goes back piece by piece; then it waits.
#[cold]
fn begun_with_what_is_held() -> bool {
    for held in &BLOCKS {
        let block = held.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !block.is_null() {
            // SAFETY: ours, and in nobody's place any more.
            unsafe { System.dealloc(block, BLOCK) };
            if begun() {
                return true;
            }
        }
    }
    while HEAPS.give(0) {
        if begun() {
            return true;
        }
    }
    // The work that is stopped gives its memory back.
    WAITED.fetch_add(1, Ordering::AcqRel);
    super::spare::stop_all(1000);
    waits(begun)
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
        if STACKS.at.load(Ordering::Acquire) == 0 {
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
        while STACKS.give(0) {
            // (Another may have been quicker: then the next piece.)
            if !VirtualAlloc(Some(below), PIECE, MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD).is_null() {
                return GO_ON;
            }
        }
        // The work that was stopped gives its memory back.
        WAITED.fetch_add(1, Ordering::AcqRel);
        for _ in 0..2000 {
            std::thread::sleep(std::time::Duration::from_millis(1));
            if !VirtualAlloc(Some(below), PIECE, MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD).is_null() {
                return GO_ON;
            }
        }
    }
    PASS_ON
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_given_down_to_what_is_kept_and_held_again() {
        static OF: Pages = Pages::new(64 << 10, 16 << 10);
        assert!(!OF.give(0), "there are none yet");
        assert!(OF.begin());
        OF.refill();
        while OF.give(OF.size / 2) {}
        assert_eq!(OF.left(), 32 << 10);
        assert!(OF.give(0) && OF.give(0) && !OF.give(0));
        OF.refill();
        assert_eq!(OF.left(), OF.size);
        let end = (OF.at.load(Ordering::Acquire) + OF.size - 1) as *mut u8;
        // SAFETY: our own, and there again.
        unsafe { end.write_volatile(1) };
        // By many at once: what is counted as held is there.
        for _ in 0..500 {
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        for _ in 0..20 {
                            OF.give(0);
                            OF.refill();
                        }
                    });
                }
            });
            OF.refill();
            assert_eq!(OF.left(), OF.size);
            for page in (0..OF.size).step_by(page()) {
                // SAFETY: our own, in nobody's use.
                unsafe { (OF.at.load(Ordering::Acquire) as *mut u8).add(page).write_volatile(1) };
            }
        }
    }

    /// Every thread that begins or ends stands still meanwhile: it is over after 2 seconds, however
    /// long a `Sleep(1)` takes (it was over half a minute).
    #[test]
    fn a_thread_waits_for_memory_by_the_clock() {
        let (since, mut looks) = (std::time::Instant::now(), 0);
        assert!(!waits(|| {
            looks += 1;
            false
        }));
        let took = since.elapsed().as_millis();
        assert!((1900..5000).contains(&took), "{took} ms, {looks} looks");
        assert!(waits(|| true));
    }
}
