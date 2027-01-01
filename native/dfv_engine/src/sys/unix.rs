//! Linux and macOS: the system's calls behind `sys` (PHASE6_DESIGN 3). What
//! the signal handler and the allocator use takes no memory and no lock.

use std::cell::UnsafeCell;
use std::fs::File;
use std::io;
use std::mem::{transmute, zeroed, MaybeUninit};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};

use libc::{c_int, c_void, siginfo_t};

// -- Files in memory ---------------------------------------------------------------

/// How much of a mapped file, from its start, the system is asked to fetch at
/// once: left alone it reads 128 KB at a time. In WSL, cold, an 8 MB file took
/// 2.9 ms instead of 10.6; in memory already, asking costs 0.04 ms. No more,
/// because a camera RAW or a big TIFF is often read only in part.
const AHEAD: usize = 16 << 20;

/// Asked for in pieces: Linux takes no more than one of the drive's own
/// requests from a call (often 1280 KB, on some drives less).
const PIECE: usize = 256 << 10;

/// `len` bytes of `file`, mapped to be read; None when it can't be mapped
/// (it is then read). To be given back with `unmap`.
pub fn map(file: &File, len: usize) -> Option<*const u8> {
    map_ahead(file, len, AHEAD)
}

/// As `map`; the system is asked for `ahead` bytes at once, from the start.
pub fn map_ahead(file: &File, len: usize, ahead: usize) -> Option<*const u8> {
    guard();
    // Read-only, so the two kinds show the same. Some of Linux' network file
    // systems map only privately; macOS puts a layer of its own under that.
    #[cfg(target_os = "linux")]
    let kind = libc::MAP_PRIVATE;
    #[cfg(target_os = "macos")]
    let kind = libc::MAP_SHARED;
    // SAFETY: a new mapping, wherever the system likes, of an open file.
    let ptr = unsafe { libc::mmap(null_mut(), len, libc::PROT_READ, kind, file.as_raw_fd(), 0) };
    if ptr == libc::MAP_FAILED {
        return None;
    }
    for at in (0..len.min(ahead)).step_by(PIECE) {
        // SAFETY: a part of the mapping just made; only advice.
        unsafe { libc::madvise(ptr.byte_add(at), PIECE.min(len - at), libc::MADV_WILLNEED) };
    }
    enter(ptr, len, false).then_some(ptr as *const u8)
}

/// Give back a mapping of `map` or `scratch`.
///
/// # Safety
/// `ptr` and `len` are those of one mapping, which nothing uses any more.
pub unsafe fn unmap(ptr: *const u8, len: usize) {
    // Forgotten first: once unmapped, its place can be another mapping's.
    let one = lock();
    if let Some(m) = MAPS.iter().find(|m| m.start.load(Ordering::Relaxed) == ptr as usize) {
        m.set(0, 0, false);
    }
    drop(one);
    // SAFETY: the caller's promise.
    unsafe { libc::munmap(ptr as *mut c_void, len) };
}

/// Let go of the memory under whole pages of a mapping of `map` or `scratch`:
/// they come from the file again if asked for. (`MADV_FREE` must never stand
/// here: it may throw away what was written to a scratch file.)
///
/// # Safety
/// The range lies inside one mapping of `map` or `scratch`.
pub unsafe fn drop_pages(ptr: *const u8, len: usize) {
    // SAFETY: the caller's promise; a file's pages keep their bytes.
    unsafe { libc::madvise(ptr as *mut c_void, len, libc::MADV_DONTNEED) };
}

/// Room for `len` bytes among this process's addresses, without memory behind
/// it (`commit`). To be given back with `unreserve`.
pub fn reserve(len: usize) -> io::Result<*mut u8> {
    let kind = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
    // SAFETY: a new mapping, wherever the system likes, that nothing may touch.
    let ptr = unsafe { libc::mmap(null_mut(), len, libc::PROT_NONE, kind, -1, 0) };
    if ptr == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(ptr.cast()) }
}

/// Have memory behind the pages of `ptr..ptr + len`: zeros where there was
/// none. False when there is none to be had.
///
/// # Safety
/// The range lies inside one `reserve`.
pub unsafe fn commit(ptr: *mut u8, len: usize) -> bool {
    let from = ptr as usize / page() * page();
    // SAFETY: whole pages of the caller's own mapping.
    len == 0 || unsafe { libc::mprotect(from as *mut c_void, ptr as usize + len - from, libc::PROT_READ | libc::PROT_WRITE) } == 0
}

/// Give the memory behind whole pages back; their addresses stay ours.
///
/// # Safety
/// As `commit`; nothing uses what is there any more.
pub unsafe fn decommit(ptr: *mut u8, len: usize) {
    let kind = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE | libc::MAP_FIXED;
    if len > 0 {
        // SAFETY: a new mapping over pages of the caller's own.
        unsafe { libc::mmap(ptr.cast(), len, libc::PROT_NONE, kind, -1, 0) };
    }
}

/// Give back what `reserve` gave, with the memory behind it.
///
/// # Safety
/// `ptr` and `len` are `reserve`'s, and nothing uses them any more.
pub unsafe fn unreserve(ptr: *mut u8, len: usize) {
    // SAFETY: the caller's promise.
    unsafe { libc::munmap(ptr.cast(), len) };
}

/// The addresses a thread takes that a library starts as the system has it.
#[cfg(not(target_os = "macos"))]
pub fn thread_takes() -> usize {
    let mut size = 0;
    // SAFETY: attributes of our own, asked once they are begun.
    unsafe {
        let mut like = zeroed();
        if libc::pthread_attr_init(&mut like) == 0 {
            libc::pthread_attr_getstacksize(&like, &mut size);
            libc::pthread_attr_destroy(&mut like);
        }
    }
    size.max(2 << 20)
}

/// Whether there are `len` addresses in one piece now.
#[cfg(not(target_os = "macos"))]
pub fn has_addresses(len: usize) -> bool {
    // SAFETY: reserved just now, and used by nobody.
    reserve(len).map(|at| unsafe { unreserve(at, len) }).is_ok()
}

/// The size of a page of memory (16 KiB on Apple's processors).
pub fn page() -> usize {
    // SAFETY: only asks.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
}

/// Read into `buf` from byte `at` of `file`: how many bytes came (0 at its end).
pub fn read_at(file: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, at)
}

/// `len` zeroed bytes in a file without a name on the disk, mapped to be read
/// and written, so that they needn't stay in memory. To be given back with
/// `unmap`. `beside`: a folder for it when those for such files won't do.
pub fn scratch(len: usize, beside: Option<&Path>) -> io::Result<*mut u8> {
    guard();
    let file = nameless(len, beside)?;
    let prot = libc::PROT_READ | libc::PROT_WRITE;
    // SAFETY: a new mapping, wherever the system likes, of an open file; it
    // keeps the file by itself.
    let ptr = unsafe { libc::mmap(null_mut(), len, prot, libc::MAP_SHARED, file.as_raw_fd(), 0) };
    if ptr == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    if !enter(ptr, len, true) {
        return Err(io::ErrorKind::OutOfMemory.into());
    }
    Ok(ptr as *mut u8)
}

/// A new file of `len` zeros that no folder lists, with its room on the disk
/// taken now: a full disk is an error here, not a fault while it is written.
fn nameless(len: usize, beside: Option<&Path>) -> io::Result<File> {
    let temp = std::env::temp_dir();
    // (Linux keeps /tmp in memory on many systems, /var/tmp never.)
    #[cfg(target_os = "linux")]
    let folders = [Some(Path::new("/var/tmp")), beside, Some(&temp)];
    #[cfg(target_os = "macos")]
    let folders = [Some(&*temp), beside];
    let mut answer = Err(io::ErrorKind::NotFound.into());
    for folder in folders.into_iter().flatten() {
        if cfg!(target_os = "linux") && folder == temp && matches!(&answer, Err(e) if full(e)) {
            break; // (memory again, perhaps)
        }
        match nameless_in(folder, len) {
            Err(e) if matches!(&answer, Err(first) if !full(first)) => answer = Err(e),
            Err(_) => {}
            made => return made,
        }
    }
    answer
}

fn full(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

fn nameless_in(folder: &Path, len: usize) -> io::Result<File> {
    let file = new_in(folder)?;
    // (Asked for more than there is, Linux takes the whole disk before it says so,
    // and for that moment every other program finds it full. Some say 0 and mean nothing by it.)
    #[cfg(target_os = "linux")]
    if disk_left(folder).is_some_and(|left| left > 0 && left < len as u64) {
        return Err(io::Error::from_raw_os_error(libc::ENOSPC));
    }
    #[cfg(target_os = "linux")]
    // SAFETY: an open file of ours.
    let take = || unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, len as libc::off_t) };
    #[cfg(target_os = "macos")]
    let take = || {
        let mut room = libc::fstore_t {
            fst_flags: libc::F_ALLOCATEALL,
            fst_posmode: libc::F_PEOFPOSMODE,
            fst_offset: 0,
            fst_length: len as libc::off_t,
            fst_bytesalloc: 0,
        };
        // SAFETY: an open file of ours and the structure this call takes.
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut room) }
    };
    while take() == -1 {
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::ENOSPC | libc::EDQUOT) => return Err(e),
            // A file system that can't take room in advance is used all the
            // same: a disk that fills up is found later (`Frame::kept`).
            _ => break,
        }
    }
    file.set_len(len as u64)?;
    Ok(file)
}

fn new_in(folder: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut how = std::fs::OpenOptions::new();
    how.read(true).write(true).mode(0o600);
    // Linux makes a file that never had a name, where the file system can.
    #[cfg(target_os = "linux")]
    if let Ok(file) = how.clone().custom_flags(libc::O_TMPFILE).open(folder) {
        return Ok(file);
    }
    static N: AtomicUsize = AtomicUsize::new(0);
    let name = folder.join(format!("dfv-reduced-{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let file = how.create_new(true).open(&name)?;
    std::fs::remove_file(&name)?;
    Ok(file)
}

// -- Mapped files that change under us ---------------------------------------------

/// A mapping of ours, as the signal handler finds it.
struct Map {
    /// Odd while the other fields change.
    turn: AtomicUsize,
    /// 0: a free place.
    start: AtomicUsize,
    len: AtomicUsize,
    /// It is written too (`scratch`).
    write: AtomicBool,
    broken: AtomicBool,
    /// How often the handler came for it.
    faults: AtomicUsize,
}

/// Far more than are ever open at once; a file that finds no place is read.
static MAPS: [Map; 512] = [const {
    Map {
        turn: AtomicUsize::new(0),
        start: AtomicUsize::new(0),
        len: AtomicUsize::new(0),
        write: AtomicBool::new(false),
        broken: AtomicBool::new(false),
        faults: AtomicUsize::new(0),
    }
}; 512];

/// Held while a place in `MAPS` is taken or left. The handler never takes it.
static CHANGE: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    CHANGE.lock().unwrap_or_else(|p| p.into_inner())
}

/// Put a new mapping into `MAPS`; unmapped and false when all places are taken.
/// (It goes to the end of its last page: a reader may look a little too far.)
fn enter(ptr: *mut c_void, len: usize, write: bool) -> bool {
    let len = len.next_multiple_of(page());
    let _one = lock();
    let place = MAPS.iter().find(|m| m.start.load(Ordering::Relaxed) == 0);
    match place {
        Some(m) => m.set(ptr as usize, len, write),
        // SAFETY: the caller's new mapping, which nobody has yet.
        None => unsafe {
            libc::munmap(ptr, len);
        },
    }
    place.is_some()
}

impl Map {
    /// (Under `CHANGE`.)
    fn set(&self, start: usize, len: usize, write: bool) {
        self.turn.fetch_add(1, Ordering::AcqRel);
        self.start.store(start, Ordering::Release);
        self.len.store(len, Ordering::Release);
        self.write.store(write, Ordering::Release);
        self.broken.store(false, Ordering::Release);
        self.faults.store(0, Ordering::Release);
        self.turn.fetch_add(1, Ordering::Release);
    }

    /// The end of this mapping, if `at` lies in it. A place that changes just
    /// now is another's: a mapping stays where it is while it is read.
    fn end_if_holds(&self, at: usize) -> Option<usize> {
        let turn = self.turn.load(Ordering::Acquire);
        let (start, len) = (self.start.load(Ordering::Acquire), self.len.load(Ordering::Acquire));
        let holds = at.checked_sub(start).is_some_and(|n| n < len);
        (holds && turn % 2 == 0 && self.turn.load(Ordering::Acquire) == turn).then(|| start + len)
    }
}

/// Whether the mapping that `ptr` points into lost pages of its file: the
/// file was cut short, or its drive is gone. They read as zeros.
pub fn broken(ptr: *const u8) -> bool {
    MAPS.iter().any(|m| m.broken.load(Ordering::Acquire) && m.end_if_holds(ptr as usize).is_some())
}

/// What `guard` found in place, for faults that are not ours.
struct Before(UnsafeCell<MaybeUninit<libc::sigaction>>);

// SAFETY: written once, before the handler that reads it is in place.
unsafe impl Sync for Before {}

static BEFORE: Before = Before(UnsafeCell::new(MaybeUninit::uninit()));

/// `page()`, for the handler.
static PAGE: AtomicUsize = AtomicUsize::new(4096);

/// From the first call on, a mapped file that another program cuts short gives
/// a damaged picture, not the end of this program. `main` calls it first
/// thing; `map` and `scratch` make sure of it. False when there is next to no
/// memory, so that the program can't begin (P6-W5).
pub fn guard() -> bool {
    static ONCE: Once = Once::new();
    static ROOM: AtomicBool = AtomicBool::new(true);
    ONCE.call_once(|| {
        ROOM.store(dfv_core::api::room_for_a_thread().is_ok(), Ordering::Relaxed);
        #[cfg(target_os = "linux")]
        if ROOM.load(Ordering::Relaxed) {
            // glibc sets 64 MB of addresses aside for the small blocks of each thread,
            // and keeps them: under `ulimit -v` the pictures lack them, also the one that
            // a batch converts by itself after the others.
            #[cfg(target_env = "gnu")]
            if addresses().is_some() {
                const M_ARENA_MAX: c_int = -8;
                // SAFETY: only sets a number.
                unsafe { libc::mallopt(M_ARENA_MAX, 1) };
            }
            main_stack();
        }
        on_faults();
    });
    ROOM.load(Ordering::Relaxed)
}

/// Before Rust's own start (`dfv_app` has it called then): where it finds a
/// handler for SIGSEGV and SIGBUS it sets none, and starts every thread without
/// a signal stack. That one would be asked of the system, and no is the end of the
/// program (P6-W5). What is given up is a line of words when a stack is full.
/// And what threads do at their end is written down where memory is held back (`at_end`).
#[cfg(target_os = "linux")]
pub extern "C" fn before_rust() {
    extern "C" fn fall(signal: c_int) {
        // SAFETY: the system's own answer from now on: the fault comes again.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
    #[cfg(target_env = "gnu")]
    super::at_end::begin();
    on_faults();
    // SAFETY: a handler of the form this call asks for.
    unsafe { libc::signal(libc::SIGSEGV, fall as extern "C" fn(c_int) as libc::sighandler_t) };
}

fn on_faults() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        PAGE.store(page(), Ordering::Relaxed);
        let before = BEFORE.0.get() as *mut libc::sigaction;
        // SAFETY: `before` is written before `on_bus` is in place, and never
        // again; `on_bus` has the form SA_SIGINFO asks for. What the handler
        // before it had (its mask, SA_RESTART) goes on holding. On the
        // signal's own stack, where Rust's report of a full stack needs it.
        unsafe {
            if libc::sigaction(libc::SIGBUS, null_mut(), before) == 0 {
                let mut ours = *before;
                ours.sa_sigaction = on_bus as *const () as usize;
                ours.sa_flags = (ours.sa_flags | libc::SA_SIGINFO | libc::SA_ONSTACK) & !libc::SA_RESETHAND;
                libc::sigaction(libc::SIGBUS, &ours, null_mut());
            }
        }
    });
}

/// On the main thread: a megabyte more of its stack now. Linux gives that one
/// its addresses only as it grows, and ends the program when there are none left
/// (`ulimit -v`). One page of it is touched; no memory is behind the others.
#[cfg(target_os = "linux")]
fn main_stack() {
    const MORE: usize = 1 << 20;
    let mut may = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: plain questions, the last with a live struct to fill.
    let main = unsafe { libc::syscall(libc::SYS_gettid) == libc::getpid() as libc::c_long && libc::getrlimit(libc::RLIMIT_STACK, &mut may) == 0 };
    if !main || (may.rlim_cur as usize) < 4 * MORE {
        return;
    }
    // SAFETY: the stack may grow so far (asked just now); its pointer goes there,
    // as old kernels want it before they let it grow, writes a zero, and comes back.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::asm!("mov {old}, rsp", "sub rsp, {more}", "mov byte ptr [rsp], 0", "mov rsp, {old}", old = out(reg) _, more = const MORE);
    }
    // SAFETY: as above.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        std::arch::asm!("mov {old}, sp", "sub {new}, {old}, {more}", "mov sp, {new}", "strb wzr, [sp]", "mov sp, {old}",
            old = out(reg) _, new = out(reg) _, more = in(reg) MORE);
    }
}

/// SIGBUS: memory that can't be had. In a mapping of ours its file no longer
/// has these bytes: zeros are put in their place, and the read goes on. Any
/// other is passed on. (Only plain system calls and atomics in here.)
extern "C" fn on_bus(signal: c_int, info: *mut siginfo_t, context: *mut c_void) {
    // SAFETY: the system's own description of the fault.
    let at = unsafe { (*info).si_addr() } as usize;
    // Sent by a program (`kill`), not a fault; or the right place read the
    // wrong way, which zeros don't help. macOS tells neither for sure (its
    // code for all of them depends on the processor): there the place decides.
    #[cfg(target_os = "linux")]
    let (sent, wrong) = unsafe { ((*info).si_code <= libc::SI_USER, (*info).si_code == libc::BUS_ADRALN) };
    #[cfg(target_os = "macos")]
    let (sent, wrong) = (false, false);
    if !sent && !wrong && MAPS.iter().any(|m| mend(m, at)) {
        return;
    }
    // SAFETY: `guard` filled it in before this handler was in place.
    let before = unsafe { &*(BEFORE.0.get() as *const libc::sigaction) };
    match before.sa_sigaction {
        libc::SIG_IGN if sent => {}
        // The system's own answer: a fault comes again once this returns.
        libc::SIG_DFL | libc::SIG_IGN => unsafe {
            libc::sigaction(signal, before, null_mut());
            if sent {
                libc::raise(signal);
            }
        },
        // SAFETY: the handler that was there, called as it asked to be.
        f if before.sa_flags & libc::SA_SIGINFO != 0 => unsafe {
            transmute::<usize, extern "C" fn(c_int, *mut siginfo_t, *mut c_void)>(f)(signal, info, context)
        },
        f => unsafe { transmute::<usize, extern "C" fn(c_int)>(f)(signal) },
    }
}

/// Faults after which a file's mapping isn't mended any more. One is enough
/// for all that is lost, but every thread that reads there may bring its own.
/// One that comes again and again is another: macOS sends this signal too
/// when a program writes where it may only read, and that has to end it.
const FAULTS: usize = 4096;

/// If `at` lies in `m`: zeros from its page on, to the end of a file's
/// mapping (what follows is as gone), one page of a scratch file's (the rest
/// holds what was written).
fn mend(m: &Map, at: usize) -> bool {
    let Some(end) = m.end_if_holds(at) else { return false };
    if m.faults.fetch_add(1, Ordering::Relaxed) >= FAULTS && !m.write.load(Ordering::Acquire) {
        return false;
    }
    let page = PAGE.load(Ordering::Relaxed);
    let from = at / page * page;
    let (len, prot) = match m.write.load(Ordering::Acquire) {
        true => (page, libc::PROT_READ | libc::PROT_WRITE),
        false => (end - from, libc::PROT_READ),
    };
    m.broken.store(true, Ordering::Release);
    let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED;
    // SAFETY: whole pages of a mapping of ours, which stays mapped.
    unsafe { libc::mmap(from as *mut c_void, len, prot, flags, -1, 0) != libc::MAP_FAILED }
}

// -- Memory and time ---------------------------------------------------------------

/// The memory a program can still have, in bytes, never more than a container
/// allows; None when the system doesn't say. (The allocator asks too: it must
/// take no memory.)
#[cfg(target_os = "linux")]
pub fn memory() -> Option<u64> {
    let mut buf = [0u8; 8192];
    let free = field(peek(b"/proc/meminfo\0", &mut buf)?, b"MemAvailable:")?.saturating_mul(1024);
    let groups = peek(b"/proc/self/cgroup\0", &mut buf).and_then(|g| contained(g, b"/sys/fs/cgroup"));
    Some(groups.map_or(free, |g| g.min(free)))
}

/// The addresses that `ulimit -v` leaves this process; None without that limit.
/// (`memory` is what the machine has, and doesn't count it.)
#[cfg(target_os = "linux")]
pub fn addresses() -> Option<u64> {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: a structure of its own to write to.
    if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut limit) } != 0 || limit.rlim_cur == libc::RLIM_INFINITY {
        return None;
    }
    let mut buf = [0u8; 256];
    let pages = number(peek(b"/proc/self/statm\0", &mut buf)?)?;
    Some((limit.rlim_cur as u64).saturating_sub(pages * page() as u64))
}

/// Whether this process can have `bytes` more memory and `spare` besides. These
/// systems give any block, and its pages as they are written to: only what is
/// left now counts, against `spare`; with too little, what the allocator keeps of
/// the last picture is given back first.
pub fn room_for(_bytes: usize, spare: usize) -> bool {
    let has = || memory().is_none_or(|left| left >= spare as u64);
    has() || {
        trim();
        has()
    }
}

/// How much of `len` bytes from `at`, memory of our own, takes memory now:
/// a big block is given page by page, as it is written to. (Takes 30 to 60 us
/// for 300 MB.) 0 when the system doesn't say.
pub(super) fn resident(at: usize, len: usize) -> usize {
    /// In memory; and on a Mac (`MINCORE_PAGED_OUT`), pressed together or
    /// swapped out.
    #[cfg(target_os = "linux")]
    const HAS: u8 = 1;
    #[cfg(target_os = "macos")]
    const HAS: u8 = 1 | 0x20;
    let page = page();
    let (mut from, end) = (at / page * page, (at + len).next_multiple_of(page));
    let mut pages = [0u8; 4096];
    let mut found = 0;
    while from < end {
        let n = ((end - from) / page).min(pages.len());
        // SAFETY: only asks, of whole pages, a byte's answer for each.
        if unsafe { libc::mincore(from as *mut c_void, n * page, pages.as_mut_ptr().cast()) } != 0 {
            return 0;
        }
        found += pages[..n].iter().filter(|&&p| p & HAS != 0).count() * page;
        from += n * page;
    }
    found.min(len)
}

/// Pages of our own for `len` bytes, all zero, straight from the system; null
/// when it has none. (The allocator's: takes no other memory.)
pub(super) fn take_pages(len: usize) -> *mut u8 {
    map_pages(null_mut(), len)
}

/// Pages for `len` bytes, at `at` if there is room.
fn map_pages(at: *mut u8, len: usize) -> *mut u8 {
    let Some(len) = len.checked_next_multiple_of(page()) else { return null_mut() };
    // SAFETY: new pages, where nothing else is.
    let p = unsafe { libc::mmap(at.cast(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
    if p == libc::MAP_FAILED {
        null_mut()
    } else {
        p.cast()
    }
}

/// # Safety
/// `at` and `len` are what `take_pages` gave, or `resize_pages` made of it.
pub(super) unsafe fn give_pages(at: *mut u8, len: usize) {
    libc::munmap(at.cast(), len.next_multiple_of(page()));
}

/// Make pages for `old` bytes into pages for `new`, where they are; false,
/// and nothing changed, when something lies behind them.
///
/// # Safety
/// As `give_pages`; what lies past `new` is gone then.
pub(super) unsafe fn resize_pages(at: *mut u8, old: usize, new: usize) -> bool {
    let Some(want) = new.checked_next_multiple_of(page()) else { return false };
    let have = old.next_multiple_of(page());
    if want < have {
        libc::munmap(at.add(want).cast(), have - want);
    } else if want > have {
        let end = at.add(have);
        let more = map_pages(end, want - have);
        if more != end {
            if !more.is_null() {
                give_pages(more, want - have);
            }
            return false;
        }
    }
    true
}

/// Have the system's allocator give back what it keeps of freed blocks:
/// Linux' keeps those up to 32 MB for each thread, as memory that is neither
/// left nor held. (Locks each thread's part in turn, for a moment.)
pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: may be called at any time, by any thread.
    unsafe {
        libc::malloc_trim(0);
    }
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            // (malloc/malloc.h, since macOS 10.7; libc doesn't name it.)
            fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
        }
        // SAFETY: may be called at any time, by any thread. No zone and no
        // goal: of all zones, all there is.
        unsafe { malloc_zone_pressure_relief(null_mut(), 0) };
    }
}

/// `threads` threads are about to work in `memory` bytes: with little of it for
/// each, Linux' allocator is to keep only small freed blocks (see `trim`), not
/// those up to 32 MB. (16 threads told 238 MB held 830, and 120 so. With enough
/// it stays as it is: new memory for each block costs many small pictures time.)
pub fn keep_little(memory: u64, threads: usize) {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let most = memory / (4 * threads.max(1) as u64);
        if most < 32 << 20 {
            // SAFETY: may be called at any time.
            unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, most.max(1 << 20) as i32) };
        }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    let _ = (memory, threads);
}

/// The memory this process holds itself, in bytes, without files' pages
/// (which `memory` counts already).
#[cfg(target_os = "linux")]
pub(super) fn own() -> u64 {
    let mut buf = [0u8; 256];
    let mut pages = peek(b"/proc/self/statm\0", &mut buf).unwrap_or(b"").split(|&b| b == b' ').map(|n| number(n).unwrap_or(0));
    // size, resident, shared
    let (resident, shared) = (pages.nth(1).unwrap_or(0), pages.next().unwrap_or(0));
    resident.saturating_sub(shared) * page() as u64
}

/// What the limits of the control groups `groups` (/proc/self/cgroup) names
/// leave, in bytes: each group's, and of those it lies in. None without a limit.
/// `root` is where the groups are mounted. A container may see its own group
/// there and be told its name outside: then the last, `root` itself, is its.
#[cfg(target_os = "linux")]
fn contained(groups: &[u8], root: &[u8]) -> Option<u64> {
    let mut least = None;
    for line in groups.split(|&b| b == b'\n') {
        // `0::/a/b` in version 2, `7:cpu,memory:/a/b` in version 1.
        let mut parts = line.splitn(3, |&b| b == b':').skip(1);
        let (Some(kinds), Some(path)) = (parts.next(), parts.next()) else { continue };
        let new = kinds.is_empty();
        if !new && !kinds.split(|&b| b == b',').any(|k| k == b"memory") {
            continue;
        }
        let mut path = path.strip_suffix(b"/").unwrap_or(path);
        loop {
            let left = if new { left_in(root, path, &VERSION_2) } else { left_in(root, path, &VERSION_1) };
            least = left.into_iter().chain(least).min();
            let Some(up) = path.iter().rposition(|&b| b == b'/') else { break };
            path = &path[..up];
        }
    }
    least
}

/// Where a control group says what: its folder; two limits (going over the
/// second of version 2 slows a program to a crawl); what is used; and the two
/// parts of it that are files' pages, which make way.
#[cfg(target_os = "linux")]
type Names = [&'static [u8]; 6];
#[cfg(target_os = "linux")]
const VERSION_2: Names = [b"", b"/memory.max", b"/memory.high", b"/memory.current", b"inactive_file", b"active_file"];
#[cfg(target_os = "linux")]
const VERSION_1: Names = [
    b"/memory",
    b"/memory.limit_in_bytes",
    b"/memory.memsw.limit_in_bytes",
    b"/memory.usage_in_bytes",
    b"total_inactive_file",
    b"total_active_file",
];

#[cfg(target_os = "linux")]
fn left_in(root: &[u8], group: &[u8], names: &Names) -> Option<u64> {
    let [folder, max, high, used, idle, active] = *names;
    let mut buf = [0u8; 4096];
    let mut read = |file: &[u8], of: &dyn Fn(&[u8]) -> Option<u64>| {
        let mut name = [0u8; 1024];
        let mut n = 0;
        for part in [root, folder, group, file, b"\0"] {
            name.get_mut(n..n + part.len())?.copy_from_slice(part);
            n += part.len();
        }
        of(peek(&name[..n], &mut buf)?)
    };
    let limit = [read(max, &number), read(high, &number)].into_iter().flatten().min()?;
    let used = read(used, &number)?;
    let files = read(b"/memory.stat", &|s| Some(field(s, idle)?.saturating_add(field(s, active)?))).unwrap_or(0);
    Some(limit.saturating_sub(used.saturating_sub(files)))
}

/// The start of the file `name` (which ends in a NUL), as much as `buf` holds.
#[cfg(target_os = "linux")]
fn peek<'a>(name: &[u8], buf: &'a mut [u8]) -> Option<&'a [u8]> {
    debug_assert!(name.ends_with(b"\0"));
    // SAFETY: a name with its NUL, a buffer with its length; closed once.
    unsafe {
        let file = libc::open(name.as_ptr() as *const libc::c_char, libc::O_RDONLY | libc::O_CLOEXEC);
        if file < 0 {
            return None;
        }
        let mut got = 0;
        while got < buf.len() {
            let n = libc::read(file, buf[got..].as_mut_ptr() as *mut c_void, buf.len() - got);
            if n <= 0 {
                break;
            }
            got += n as usize;
        }
        libc::close(file);
        Some(&buf[..got])
    }
}

/// The number at the start of `text`, after spaces; None for a word ("max").
#[cfg(target_os = "linux")]
fn number(text: &[u8]) -> Option<u64> {
    let text = text.trim_ascii_start();
    let digits = text.iter().take_while(|b| b.is_ascii_digit());
    let mut n = None;
    for d in digits {
        n = Some(n.unwrap_or(0u64).saturating_mul(10).saturating_add((d - b'0') as u64));
    }
    n
}

/// The number on the line of `text` that starts with the word `name`.
#[cfg(target_os = "linux")]
fn field(text: &[u8], name: &[u8]) -> Option<u64> {
    let rest = |line: &'_ [u8]| line.strip_prefix(name).filter(|r| r.first().is_some_and(|b| b.is_ascii_whitespace())).and_then(number);
    text.split(|&b| b == b'\n').find_map(rest)
}

/// The memory a program can still have, in bytes; None when the system doesn't
/// say. Free pages alone are few on a healthy Mac: those not used lately and
/// those a program marked as unneeded make way too. (The free ones include
/// the "speculative" ones, read ahead and never used.)
///
/// A program that asks often gets the same answer again for up to about a
/// second (`rate_limit_host_statistics` in XNU's osfmk/kern/host.c). So what
/// this process has taken or given back since an answer first came is
/// reckoned in. It came late itself when another program had asked before:
/// then this can be out by what we did in that second, which on a Mac means
/// some swapping at worst.
#[cfg(target_os = "macos")]
pub fn memory() -> Option<u64> {
    use std::sync::atomic::{AtomicU32, AtomicU64};
    // Asked for once: every call would count another reference to it.
    static HOST: AtomicU32 = AtomicU32::new(0);
    // The last new answer, in pages, and in the lower half this process' own
    // memory when it came.
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let seen = SEEN.load(Ordering::Relaxed);
    // SAFETY: the structure and its size, as this call takes them.
    let left = unsafe {
        if HOST.load(Ordering::Relaxed) == 0 {
            #[allow(deprecated)] // (libc names another crate for it.)
            HOST.store(libc::mach_host_self(), Ordering::Relaxed);
        }
        let mut now: libc::vm_statistics64 = zeroed();
        let mut len = libc::HOST_VM_INFO64_COUNT;
        let at = &mut now as *mut libc::vm_statistics64 as libc::host_info64_t;
        if libc::host_statistics64(HOST.load(Ordering::Relaxed), libc::HOST_VM_INFO64, at, &mut len) != libc::KERN_SUCCESS {
            return None;
        }
        now.free_count as u64 + now.inactive_count as u64 + now.purgeable_count as u64
    };
    let page = page() as u64;
    let own = own() / page;
    let then = if seen >> 32 == left {
        seen & u32::MAX as u64
    } else {
        // (Unless another thread has put a newer one there meanwhile.)
        let _ = SEEN.compare_exchange(seen, left << 32 | own, Ordering::Relaxed, Ordering::Relaxed);
        own
    };
    let left = (left + then).saturating_sub(own) * page;
    // (Under a test's limit, which this system wouldn't hold us to, no more than that leaves.)
    Some(left.min(super::counted::allowed(own * page)))
}

/// The memory this process holds itself, in bytes, without files' pages.
#[cfg(target_os = "macos")]
pub(super) fn own() -> u64 {
    // SAFETY: the structure this flavour fills in.
    unsafe {
        let mut now: libc::rusage_info_v2 = zeroed();
        let at = &mut now as *mut libc::rusage_info_v2 as *mut libc::rusage_info_t;
        match libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, at) {
            0 => now.ri_phys_footprint,
            _ => 0,
        }
    }
}

/// Set an environment variable that a C library reads.
///
/// # Safety
/// No other thread runs yet.
pub unsafe fn set_env(name: &str, value: &str) {
    std::env::set_var(name, value);
}

fn usage() -> Option<libc::rusage> {
    // SAFETY: the structure this call fills in.
    unsafe {
        let mut now: libc::rusage = zeroed();
        (libc::getrusage(libc::RUSAGE_SELF, &mut now) == 0).then_some(now)
    }
}

/// The most memory this process has held, in bytes.
pub fn peak() -> Option<u64> {
    // Linux' `getrusage` goes on from the program that started this one.
    #[cfg(target_os = "linux")]
    return field(peek(b"/proc/self/status\0", &mut [0u8; 4096])?, b"VmHWM:").map(|kb| kb * 1024);
    #[cfg(target_os = "macos")]
    usage().map(|now| now.ru_maxrss as u64)
}

/// The processor time this process has used on all its threads, in seconds.
pub fn cpu() -> Option<f64> {
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    usage().map(|now| seconds(now.ru_utime) + seconds(now.ru_stime))
}

/// The bytes that this user can still write on the disk `folder` is on; None
/// when the system doesn't say.
#[allow(clippy::unnecessary_cast)] // (The numbers are of other sizes on macOS.)
pub fn disk_left(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    // SAFETY: a structure of numbers only, a NUL-terminated name, and the
    // structure written to by the call.
    let disk = unsafe {
        let mut disk: libc::statvfs = zeroed();
        (libc::statvfs(name.as_ptr(), &mut disk) == 0).then_some(disk)
    }?;
    Some((disk.f_bavail as u64).saturating_mul(disk.f_frsize as u64))
}

/// The system's words for `e`, without the number Rust puts after them.
pub fn words(e: &io::Error) -> String {
    let full = e.to_string();
    full.rsplit_once(" (os error").map_or(full.as_str(), |(words, _)| words).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of a scratch file that the disk doesn't take: memory stands in,
    /// and the pages already written keep what they hold.
    #[test]
    fn a_scratch_page_the_disk_has_no_room_for() {
        guard();
        let (page, len) = (page(), 16 * page());
        let file = nameless(len, None).unwrap();
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: a mapping of our own, used inside its length and given back once.
        unsafe {
            let p = libc::mmap(null_mut(), len, prot, libc::MAP_SHARED, file.as_raw_fd(), 0) as *mut u8;
            assert!(enter(p as *mut c_void, len, true));
            std::ptr::write_bytes(p, 5, 2 * page);
            file.set_len(2 * page as u64).unwrap();
            assert!(!broken(p));
            p.add(7 * page + 3).write_volatile(6);
            assert!(broken(p));
            assert_eq!([0, 2 * page - 1, 7 * page + 2, 7 * page + 3].map(|i| p.add(i).read_volatile()), [5, 5, 0, 6]);
            unmap(p, len);
            assert!(!broken(p));
        }
    }

    /// What such a page held is gone when its rows are let go: the picture
    /// made of it is refused, as one there is no memory for.
    #[test]
    fn a_scratch_file_that_lost_rows_is_no_memory() {
        guard();
        let (row, rows) = (3 * page(), 16);
        let len = row * rows;
        let file = nameless(len, None).unwrap();
        let prot = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: a mapping of our own, for one frame that ends before it.
        unsafe {
            let p = libc::mmap(null_mut(), len, prot, libc::MAP_SHARED, file.as_raw_fd(), 0) as *mut u8;
            assert!(enter(p as *mut c_void, len, true));
            let at = std::ptr::NonNull::new(p).unwrap();
            let mut f = crate::Frame::spill(at, page() as u32, rows as u32, Box::new(())).unwrap();
            f.write_rows(0, &vec![7; 4 * row]).unwrap();
            assert!(f.kept().is_ok());
            file.set_len(4 * row as u64).unwrap(); // (the disk takes no more)
            f.write_rows(4, &vec![7; 12 * row]).unwrap();
            assert!(f.rows().iter().all(|&b| b == 7));
            f.release_rows(0, rows as u32);
            assert!(f.rows()[..4 * row].iter().all(|&b| b == 7));
            #[cfg(target_os = "linux")] // (macOS may let go later.)
            assert!(f.rows()[4 * row..].iter().all(|&b| b == 0), "wrong rows, and nothing said");
            assert_eq!(f.kept().unwrap_err().kind, crate::ErrorKind::Memory);
            drop(f);
            unmap(p, len);
        }
    }

    /// The last page is ours to its end, whatever the file's length.
    #[test]
    fn a_read_just_past_the_end_of_a_file_cut_short() {
        let len = 2 * page() + 100;
        let file = nameless(len, None).unwrap();
        let p = map(&file, len).unwrap();
        file.set_len(0).unwrap();
        // SAFETY: inside the last page of the mapping, given back once.
        unsafe {
            assert_eq!((p.add(len).read_volatile(), p.add(3 * page() - 1).read_volatile()), (0, 0));
            assert!(broken(p));
            unmap(p, len);
        }
    }

    #[test]
    fn a_fault_that_comes_again_and_again_is_not_mended() {
        let file = nameless(4 * page(), None).unwrap();
        let p = map(&file, 4 * page()).unwrap();
        let m = MAPS.iter().find(|m| m.start.load(Ordering::Relaxed) == p as usize).unwrap();
        assert_eq!((0..2 * FAULTS).filter(|_| mend(m, p as usize + 5)).count(), FAULTS);
        // SAFETY: the mapping made above, given back once.
        unsafe { unmap(p, 4 * page()) };
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    /// A scratch file larger than the disk is refused before any of it is
    /// taken. (A terabyte more than there is: a file may be 16 TB on most.)
    #[test]
    fn a_scratch_file_never_fills_the_disk() {
        let folder = std::env::temp_dir();
        let left = || disk_left(&folder).unwrap();
        let (before, done) = (left(), std::sync::atomic::AtomicBool::new(false));
        let least = std::thread::scope(|s| {
            let watch = s.spawn(|| {
                let mut least = left();
                while !done.load(Ordering::Relaxed) {
                    least = least.min(left());
                }
                least
            });
            let refused = nameless_in(&folder, before as usize + (1 << 40));
            done.store(true, Ordering::Relaxed);
            assert!(matches!(&refused, Err(e) if full(e)), "{refused:?}");
            watch.join().unwrap()
        });
        // (Other programs write too.)
        assert!(least > before / 2, "{before} bytes left before, {least} at the least");
    }

    /// What the limits leave, in MB, under a tree of control groups made of
    /// `files` (their numbers in MB), for a process in `groups`.
    fn left(name: &str, groups: &str, files: &[(&str, &str)]) -> Option<u64> {
        let root = std::env::temp_dir().join(format!("dfv_groups_{}_{name}", std::process::id()));
        for (file, text) in files {
            let mb = |word: &str| word.parse::<u64>().map_or(word.to_string(), |n| (n << 20).to_string());
            let text: Vec<String> = text.split(' ').map(mb).collect();
            let file = root.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            // (memory.stat: a line for each name and its number)
            let lines: Vec<String> = text.chunks(2).map(|c| c.join(" ")).collect();
            std::fs::write(file, lines.join("\n") + "\n").unwrap();
        }
        let left = contained(groups.as_bytes(), root.as_os_str().as_bytes());
        let _ = std::fs::remove_dir_all(&root);
        left.map(|n| n >> 20)
    }

    #[test]
    fn limits_of_control_groups_version_2() {
        let mut files = vec![
            ("a/b/memory.max", "max"),
            ("a/b/memory.high", "max"),
            ("a/b/memory.current", "500"),
            ("a/memory.max", "max"),
            ("a/memory.current", "900"),
        ];
        assert_eq!(left("none", "0::/a/b\n", &files), None);
        // A group further up, of which files' pages use a part.
        files[3].1 = "1000";
        files.push(("a/memory.stat", "anon 700 file 200 inactive_anon 1 inactive_file 150 active_file 50 slab 3"));
        assert_eq!(left("up", "0::/a/b\n", &files), Some(300));
        files[1].1 = "600";
        assert_eq!(left("high", "0::/a/b\n", &files), Some(100));
        files[1].1 = "400";
        assert_eq!(left("over", "0::/a/b\n", &files), Some(0));
        // In a container: its own group is what it sees at the top.
        let own = [("memory.max", "2000"), ("memory.current", "500"), ("memory.stat", "inactive_file 100 active_file 0")];
        assert_eq!(left("own", "0::/\n", &own), Some(1600));
        assert_eq!(left("outside", "0::/../../docker/abc\n", &own), Some(1600));
    }

    #[test]
    fn limits_of_control_groups_version_1() {
        let files = [
            ("memory/memory.limit_in_bytes", "2000"),
            ("memory/memory.usage_in_bytes", "1500"),
            ("memory/memory.stat", "inactive_file 7 active_file 8 total_inactive_file 300 total_active_file 200"),
        ];
        let groups = "12:cpu,cpuacct:/docker/abc\n7:hugetlb,memory:/docker/abc\n1:name=systemd:/docker/abc\n";
        assert_eq!(left("v1", groups, &files), Some(1000));
        assert_eq!(left("v1_other", "12:cpu,cpuacct:/docker/abc\n", &files), None);
    }

    #[test]
    fn numbers_and_fields() {
        assert_eq!(number(b"  42 kB"), Some(42));
        assert_eq!((number(b"max\n"), number(b"")), (None, None));
        assert_eq!(number(b"99999999999999999999999"), Some(u64::MAX));
        let text = b"MemFree: 1 kB\nMemAvailableX: 2 kB\nMemAvailable:   3 kB\n";
        assert_eq!((field(text, b"MemAvailable:"), field(text, b"Mem")), (Some(3), None));
    }
}
