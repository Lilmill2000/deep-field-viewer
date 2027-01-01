//! Memory held back for the moment there is none left (P6-W5, PHASE6_DESIGN 3).
//!
//! Large requests ask first (`try_reserve`) and are told "no". Thousands of
//! small ones can't be told: a refusal ends the program. So `HELD` bytes are
//! this program's from its start, never touched until they are needed. When
//! the system refuses a small request the allocator (`alloc`) answers it from
//! here, and all work going on (`Work`) is told to stop, as by a cancel: it
//! ends in the words for want of memory, and what it took is free again.
//!
//! It is not given back to the system and asked for anew, as another program,
//! or a C library of ours that can be told "no", would take it at once. It costs
//! a promise of so much memory, but no memory, and no time: the program's file
//! names it as zeros (`.bss`), and no page of it is there until it is used.
//!
//! Here is what may run while there is no memory, on a thread whose stack is
//! nearly full, inside the allocator: no request, no lock of the system's.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::UnsafeCell;
use std::ptr::null_mut;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};

/// What is held back.
pub const HELD: usize = 8 << 20;

/// The largest request that is answered from it. A larger one has to ask first:
/// whatever grows with the picture or its file does. (Tables and buffers of one
/// size are mostly smaller; an EXR's of the PIZ and DWA kinds take 512 KB twice, and
/// the table of a CMYK profile's nodes 1 MB and 8 bytes.)
pub const LARGEST: usize = (1 << 20) + 64;

/// The last `FOR_SMALL` bytes are for requests of up to `SMALL`.
const FOR_SMALL: usize = 2 << 20;
const SMALL: usize = 64 << 10;

/// What `Work`'s flag says when the memory has run out. (A cancel is 1; whoever
/// only asks whether to go on asks for 0.)
pub const NO_MEMORY: i32 = 2;

#[repr(align(4096))]
struct Held(UnsafeCell<[u8; HELD]>);

// SAFETY: `GAPS` says who may touch which bytes of it.
unsafe impl Sync for Held {}

static MEMORY: Held = Held(UnsafeCell::new([0; HELD]));

/// Whether a block is one of `instead`'s. (Two instructions: every block that is
/// given back is asked for.)
#[inline(always)]
pub fn holds(ptr: *const u8) -> bool {
    (ptr as usize).wrapping_sub(MEMORY.0.get() as usize) < HELD
}

/// A lock that never asks the system for anything.
pub(super) struct Spin<T> {
    held: AtomicBool,
    of: UnsafeCell<T>,
}

// SAFETY: one thread at a time gets at `of` (`with`).
unsafe impl<T: Send> Sync for Spin<T> {}

impl<T> Spin<T> {
    pub(super) const fn new(of: T) -> Spin<T> {
        Spin { held: AtomicBool::new(false), of: UnsafeCell::new(of) }
    }

    /// `f` with what it locks; None when another thread had it for `tries` looks, or has it for good:
    /// Windows ends all other threads before what is to be done at the end of the program, wherever
    /// they are, and one of them may have held this. (The last thread then looked for
    /// ever, on a core of its own: seen on 2026-12-29 after an `abort`, P6-N3i.)
    pub(super) fn with<R>(&self, tries: usize, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        for i in 0..tries {
            if self.held.compare_exchange_weak(false, true, Acquire, Relaxed).is_ok() {
                // SAFETY: held by this thread alone until the store below.
                let r = f(unsafe { &mut *self.of.get() });
                self.held.store(false, Release);
                return Some(r);
            }
            // (The thread that has it may have to wait for this one's core.)
            if i % 64 != 63 {
                std::hint::spin_loop();
            } else if super::is_ending() {
                return None;
            } else {
                std::thread::yield_now();
            }
        }
        None
    }
}

// -- The blocks --------------------------------------------------------------------

/// Every block begins and ends at a multiple of this.
const UNIT: usize = 32;

/// A stretch that is free, written at its own beginning.
struct Gap {
    size: usize,
    /// The next one further up.
    next: *mut Gap,
}

struct Gaps {
    first: *mut Gap,
    begun: bool,
    used: usize,
    most: usize,
}

// SAFETY: the gaps lie in `MEMORY`, and only whoever has the lock reads them.
unsafe impl Send for Gaps {}

static GAPS: Spin<Gaps> = Spin::new(Gaps { first: null_mut(), begun: false, used: 0, most: 0 });

impl Gaps {
    fn take(&mut self, layout: Layout) -> *mut u8 {
        // SAFETY: the gaps are stretches of `MEMORY` that no block holds, in
        // order and apart from each other, each as long as it says and at
        // least `UNIT`, which has room for a `Gap` and its alignment.
        unsafe {
            if !self.begun {
                self.begun = true;
                self.first = MEMORY.0.get().cast();
                *self.first = Gap { size: HELD, next: null_mut() };
            }
            let size = layout.size().max(1).next_multiple_of(UNIT);
            if size > SMALL && self.used + size > HELD - FOR_SMALL {
                return null_mut();
            }
            let mut link = &raw mut self.first;
            while !(*link).is_null() {
                let gap = *link;
                let Gap { size: all, next } = gap.read();
                let before = gap.align_offset(layout.align().max(UNIT)) * size_of::<Gap>();
                if before + size <= all {
                    let block = gap.cast::<u8>().add(before);
                    let mut after = next;
                    if before + size < all {
                        after = block.add(size).cast();
                        *after = Gap { size: all - before - size, next };
                    }
                    if before > 0 {
                        (*gap).size = before;
                        (*gap).next = after;
                    } else {
                        *link = after;
                    }
                    self.used += size;
                    self.most = self.most.max(self.used);
                    return block;
                }
                link = &raw mut (*gap).next;
            }
        }
        null_mut()
    }

    /// # Safety
    /// `ptr` is what `take` gave for `layout`, and nobody's any more.
    unsafe fn give(&mut self, ptr: *mut u8, layout: Layout) {
        let size = layout.size().max(1).next_multiple_of(UNIT);
        self.used -= size;
        let new = ptr.cast::<Gap>();
        // SAFETY: as in `take`; the block becomes a gap in its place among them.
        unsafe {
            let (mut before, mut next) = (null_mut::<Gap>(), self.first);
            while !next.is_null() && next < new {
                before = next;
                next = (*next).next;
            }
            *new = Gap { size, next };
            if !next.is_null() && ptr.add(size) == next.cast() {
                (*new).size += (*next).size;
                (*new).next = (*next).next;
            }
            if before.is_null() {
                self.first = new;
            } else if before.cast::<u8>().add((*before).size) == ptr {
                (*before).size += (*new).size;
                (*before).next = (*new).next;
            } else {
                (*before).next = new;
            }
        }
    }
}

fn block(layout: Layout) -> *mut u8 {
    GAPS.with(usize::MAX, |g| g.take(layout)).unwrap_or(null_mut())
}

/// The answer to a request that the system refused: it is had after all where what was
/// promised to work going on is still held for it (`kept`); else a block of what is held
/// back, with a stop for all work; for a large one `refused`. When all of it is used
/// it waits for the work that was stopped to end: two seconds, and up to eight while
/// other work than its own is still ending. A thread waits so once: whoever was told "no"
/// after that and goes on asking (a C library on its way to its own error does, some three
/// times) is told so again after a tenth of it, until memory is there again (P6-L10).
#[cold]
#[inline(never)]
pub fn instead(layout: Layout) -> *mut u8 {
    if layout.size() > LARGEST {
        // SAFETY: not of size 0.
        return refused(&|| unsafe { super::alloc::plain_again(layout, false) });
    }
    #[cfg(windows)]
    {
        // SAFETY: the same.
        let ptr = super::kept::instead(&|| unsafe { System.alloc(layout) });
        if !ptr.is_null() {
            return ptr;
        }
    }
    TIMES.fetch_add(1, AcqRel);
    SHORT.store(true, Release);
    #[cfg(windows)]
    super::for_std();
    stop_all(usize::MAX);
    // SAFETY: not of size 0, which no system refuses.
    waited_for(|| block(layout), || unsafe { System.alloc(layout) })
}

/// The threads that waited in vain since memory became short.
static IN_VAIN: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];

/// A number of this thread's, found without memory.
fn thread() -> usize {
    #[cfg(windows)]
    // SAFETY: takes nothing, and gives a number.
    return unsafe { windows::Win32::System::Threading::GetCurrentThreadId() } as usize;
    #[cfg(unix)]
    // SAFETY: the same.
    return unsafe { libc::pthread_self() } as usize;
}

fn waited_for(held: impl Fn() -> *mut u8, asked: impl Fn() -> *mut u8) -> *mut u8 {
    let from = std::time::Instant::now();
    loop {
        let ptr = held();
        if !ptr.is_null() {
            return ptr;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
        let ptr = asked();
        if !ptr.is_null() {
            return ptr;
        }
        let waited = from.elapsed().as_millis();
        if waited < 200 || waits() {
            continue;
        }
        let own = thread();
        let again = IN_VAIN.iter().any(|t| t.load(Acquire) == own);
        let (alone, most) = if again { (200, 800) } else { (2000, 8000) };
        if waited >= most || waited >= alone && stopping() < 2 {
            if !again {
                IN_VAIN.iter().any(|t| t.compare_exchange(0, own, AcqRel, Relaxed).is_ok());
            }
            return null_mut();
        }
    }
}

/// Whether a small request was refused and the work it stopped goes on still.
static SHORT: AtomicBool = AtomicBool::new(false);

/// Requests up to this are answered by the part of Windows' heap that can't bear
/// to be refused itself.
#[cfg(windows)]
const HEAPS: usize = 16 << 10;

/// Whether a request of `size` is not even to reach the system now. Windows' heap
/// takes blocks of one size from a larger one, and lists that; refused memory for
/// the list it reads at address 0x24 and ends the program (Windows 11 26200, in 36
/// of 248 runs with some 1.5 MB left): the fewer who ask meanwhile, the better.
#[inline(always)]
pub(super) fn keeps_away(size: usize) -> bool {
    #[cfg(windows)]
    return SHORT.load(Relaxed) && size <= HEAPS;
    #[cfg(unix)]
    {
        let _ = size;
        false
    }
}

/// A block without asking the system first; null when all is used.
#[cold]
#[inline(never)]
pub(super) fn at_once(layout: Layout) -> *mut u8 {
    block(layout)
}

/// The answer to a large request that was refused: that it is, while nobody asks
/// `Unasked`. Else it may be of theirs: all work is stopped and `again` asked for
/// half a second, as what the others give back comes soon. On a thread that `Waits`
/// it is asked for until it is there.
#[cold]
#[inline(never)]
pub fn refused(again: &dyn Fn() -> *mut u8) -> *mut u8 {
    #[cfg(windows)]
    {
        let ptr = super::kept::instead(again);
        if !ptr.is_null() {
            return ptr;
        }
    }
    TIMES.fetch_add(1, AcqRel);
    let own = own();
    if own.is_some_and(|i| MAY_BE_REFUSED[i].load(Relaxed)) {
        return null_mut();
    }
    let waits = own.is_some();
    let from = std::time::Instant::now();
    for i in 0usize.. {
        // (By the clock: 500 sleeps of 1 ms took 5 to 8 s where all processors were busy, and a DNG
        // is refused more than once. Twenty looks at the least.)
        if !waits && (i >= 20 && from.elapsed().as_millis() >= 500 || UNASKED.load(Acquire) == 0) {
            break;
        }
        let ptr = again();
        if !ptr.is_null() {
            return ptr;
        }
        if i == 0 {
            stop_all(usize::MAX);
        }
        std::thread::sleep(std::time::Duration::from_millis(if i < 500 { 1 } else { 10 }));
    }
    null_mut()
}

/// How many `Unasked` there are.
static UNASKED: AtomicUsize = AtomicUsize::new(0);

/// While it lives a crate is at work that ends the program when a large request
/// is refused. (Whether there is room for all it needs is looked at before.)
pub struct Unasked(());

impl Unasked {
    pub fn begin() -> Unasked {
        UNASKED.fetch_add(1, AcqRel);
        Unasked(())
    }
}

impl Drop for Unasked {
    fn drop(&mut self) {
        UNASKED.fetch_sub(1, AcqRel);
    }
}

/// The stack that a thread which `Waits` has to have.
pub const WAITS_STACK: usize = 32 << 20;

/// Where on the stacks of the threads that `Waits` that is; 0: of none.
static WAITING: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];
/// Whether the thread at that place asks in a way that can be told "no" now.
static MAY_BE_REFUSED: [AtomicBool; 32] = [const { AtomicBool::new(false) }; 32];

/// A thread, for as long as it has this, that nobody ever waits for without looking
/// whether to stop, and that holds no lock which others want: when it is refused memory it
/// stops all work, as `instead`, and then waits for as long as it takes. It is never what
/// ends the program (P6-W5c: hayro's, whose requests can't all be asked for beforehand).
/// The last net only: what fills the memory may be its own, and then it waits for ever and
/// keeps that. So its lists that grow ask in a way that can be refused (`may_be_refused`).
pub struct Waits(usize);

impl Waits {
    /// To be called near the top of a stack of `WAITS_STACK`. (Of the 33rd at once it isn't known.)
    pub fn begin() -> Waits {
        // (From a little above: a call right beside this one may be less deep than `here` was
        // from here, and on ARM is. It was then told "no" as any other thread.)
        let here = here() + 4096;
        let free = |of: &AtomicUsize| of.compare_exchange(0, here, AcqRel, Relaxed).is_ok();
        WAITING.iter().any(free);
        Waits(here)
    }
}

impl Drop for Waits {
    fn drop(&mut self) {
        WAITING.iter().any(|of| of.compare_exchange(self.0, 0, AcqRel, Relaxed).is_ok());
    }
}

/// Where the stack is now.
#[inline(never)]
fn here() -> usize {
    let at = 0u8;
    std::hint::black_box(&raw const at) as usize
}

/// Whether this thread `Waits`: no thread's own memory is asked, as that may be made by this
/// very request.
fn waits() -> bool {
    own().is_some()
}

/// Its place in `WAITING`.
fn own() -> Option<usize> {
    let here = here();
    // (Not down to its last bytes: `begin` was called some way from the top.)
    WAITING.iter().position(|of| of.load(Acquire).checked_sub(here).is_some_and(|below| below < WAITS_STACK - (64 << 10)))
}

/// Told true by a thread that `Waits` before a large request that can be refused
/// (`try_reserve`), false after it: that one is answered at once, and stops nobody.
pub fn may_be_refused(yes: bool) {
    if let Some(own) = own() {
        MAY_BE_REFUSED[own].store(yes, Relaxed);
    }
}

/// Take back a block of `instead`'s.
///
/// # Safety
/// `holds(ptr)`; it was given for `layout`, and nothing uses it any more.
#[cold]
#[inline(never)]
pub unsafe fn back(ptr: *mut u8, layout: Layout) {
    // SAFETY: the caller's promise.
    let left = GAPS.with(usize::MAX, |g| unsafe {
        g.give(ptr, layout);
        g.used
    });
    if left == Some(0) && SHORT.load(Relaxed) {
        FLAGS.with(usize::MAX, |f| f.over());
    }
}

/// Bytes in use now, and the most there ever were.
pub fn used() -> (usize, usize) {
    GAPS.with(usize::MAX, |g| (g.used, g.most)).unwrap_or_default()
}

// -- The work ----------------------------------------------------------------------

/// The flags of the work going on, and how many `Work`s have each. (Far more
/// than there are at once; one that finds no place isn't told.)
struct Flags([(usize, usize); 64]);

impl Flags {
    /// How many `Work`s were stopped for want of memory and go on still.
    fn stopping(&self) -> usize {
        // SAFETY: live flags: a `Work` takes its own out before it goes.
        let stopped = |flag: usize| unsafe { &*(flag as *const AtomicI32) }.load(Acquire) == NO_MEMORY;
        self.0.iter().filter(|e| e.1 > 0 && stopped(e.0)).map(|e| e.1).sum()
    }

    /// The small requests go to the system again, unless some of the work that was
    /// stopped goes on: then its heap may still find nothing (`keeps_away`).
    fn over(&self) {
        if self.stopping() == 0 {
            SHORT.store(false, Release);
            IN_VAIN.iter().for_each(|t| t.store(0, Release));
        }
    }
}

fn stopping() -> usize {
    FLAGS.with(usize::MAX, |f| f.stopping()).unwrap_or(0)
}

static FLAGS: Spin<Flags> = Spin::new(Flags([(0, 0); 64]));

/// How many requests the system has refused.
static TIMES: AtomicUsize = AtomicUsize::new(0);

/// Tell all work that the memory has run out. (`tries`: see `Spin::with`. A
/// thread that is stopped in the middle of anything may have the lock itself.)
pub(super) fn stop_all(tries: usize) {
    FLAGS.with(tries, |f| {
        for &(flag, count) in &f.0 {
            if count > 0 {
                // SAFETY: a live flag: its `Work` takes it out before it goes.
                let flag = unsafe { &*(flag as *const AtomicI32) };
                let _ = flag.compare_exchange(0, NO_MEMORY, AcqRel, Relaxed);
            }
        }
    });
}

/// How many requests the system has refused, large ones and the pool's for its
/// first thread too, and those that `kept` made good: whoever saw another number
/// before knows that memory was short since.
#[inline(never)]
pub fn times() -> usize {
    let times = TIMES.load(Acquire).wrapping_add(dfv_core::api::no_threads());
    #[cfg(windows)]
    let times = times.wrapping_add(super::kept::refused());
    times
}

/// Whether there is next to nothing left: 32 MB can't be had now. A C library or
/// a codec of the system's that was refused doesn't always say so.
pub fn short() -> bool {
    let much = Layout::new::<[u64; 4 << 20]>();
    // (Many threads may ask at once, and what one takes for a moment others lack: so
    // a number that leaves no doubt is enough.)
    if super::left().is_some_and(|left| left > 8 * much.size() as u64) {
        return false;
    }
    // SAFETY: not of size 0; never written to, and given back as it was asked for.
    unsafe {
        let ptr = System.alloc(much);
        if !ptr.is_null() {
            System.dealloc(ptr, much);
        }
        ptr.is_null()
    }
}

/// Work that ends when its flag isn't 0, for as long as it goes on: when the
/// memory runs out its flag becomes `NO_MEMORY`. Several may share a flag; it is
/// 0 again when the last of them has ended.
pub struct Work<'a>(&'a AtomicI32);

impl<'a> Work<'a> {
    pub fn on(flag: &'a AtomicI32) -> Work<'a> {
        #[cfg(windows)]
        super::refill();
        let at = &raw const *flag as usize;
        FLAGS.with(usize::MAX, |f| {
            if SHORT.load(Relaxed) {
                f.over();
            }
            let own = f.0.iter().position(|e| e.0 == at && e.1 > 0).or_else(|| f.0.iter().position(|e| e.1 == 0));
            if let Some(i) = own {
                f.0[i] = (at, f.0[i].1 + 1);
            }
        });
        Work(flag)
    }

    /// Whether it was stopped for want of memory.
    pub fn starved(&self) -> bool {
        self.0.load(Acquire) == NO_MEMORY
    }
}

impl Drop for Work<'_> {
    fn drop(&mut self) {
        let at = &raw const *self.0 as usize;
        FLAGS.with(usize::MAX, |f| {
            if let Some(e) = f.0.iter_mut().find(|e| e.0 == at && e.1 > 0) {
                e.1 -= 1;
                if e.1 == 0 && self.0.compare_exchange(NO_MEMORY, 0, AcqRel, Relaxed).is_ok() {
                    f.over();
                }
            }
        });
    }
}

#[cfg(all(test, windows))]
mod ending {
    use super::*;

    /// What the program ends with if all went as it should: the last thread has asked.
    pub const ASKED: i32 = 77;
    static ASKS: AtomicBool = AtomicBool::new(false);

    /// Windows calls it as the program ends, when there is no other thread any more.
    #[used]
    #[unsafe(link_section = ".CRT$XLD")]
    static LAST: unsafe extern "system" fn(*mut u8, u32, *mut u8) = last;

    unsafe extern "system" fn last(_: *mut u8, why: u32, _: *mut u8) {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        if why == 0 && ASKS.load(Acquire) {
            let refused = block(Layout::new::<u64>()).is_null();
            // SAFETY: a plain call.
            let _ = unsafe { TerminateProcess(GetCurrentProcess(), if refused { ASKED as u32 } else { 1 }) };
        }
    }

    #[test]
    #[ignore = "ends the program: tests::the_last_thread_waits_for_none_that_has_gone runs it"]
    fn ends_with_a_lock_held() {
        // SAFETY: a static that nobody writes to. (Read, so that the linker keeps it.)
        unsafe { (&raw const LAST).read_volatile() };
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            GAPS.with(1, |_| {
                tell.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_secs(3600));
            })
        });
        told.recv().unwrap();
        ASKS.store(true, Release);
        std::process::exit(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests here use the one there is.
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A program that ends while one of its threads has a lock of `spare`'s ends all the same,
    /// though what is done last asks for it. (It looked for it for ever, at full speed.)
    #[cfg(windows)]
    #[test]
    fn the_last_thread_waits_for_none_that_has_gone() {
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "--ignored", "sys::spare::ending::ends_with_a_lock_held"]).creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = child.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
        let from = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() && from.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let ended = child.try_wait().unwrap();
        if ended.is_none() {
            child.kill().unwrap();
        }
        assert_eq!(ended.expect("it goes on for ever").code(), Some(ending::ASKED));
    }

    /// The others stop all work there is, also that of the tests beside them.
    #[test]
    fn in_a_process_of_their_own() {
        let mut run = std::process::Command::new(std::env::current_exe().unwrap());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut run, 0x0800_0000); // CREATE_NO_WINDOW
        let out = run.args(["--ignored", "sys::spare::tests::"]).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains(" 6 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    #[ignore = "stops all work: in_a_process_of_their_own runs it"]
    fn blocks_are_apart_and_all_of_it_comes_back() {
        let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let mut rng = 1u64;
        let mut random = |below: usize| {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (rng >> 33) as usize % below
        };
        let mut held: Vec<(*mut u8, Layout, u8)> = Vec::new();
        let mut refused = 0;
        for step in 0..60_000 {
            if held.is_empty() || random(100) < if step / 10_000 % 2 == 0 { 60 } else { 40 } {
                let size = if random(4) == 0 { random(LARGEST) + 1 } else { random(300) + 1 };
                let layout = Layout::from_size_align(size, 1 << random(9)).unwrap();
                let p = block(layout);
                if p.is_null() {
                    refused += 1;
                    continue;
                }
                assert!(holds(p) && holds(p.wrapping_add(size - 1)) && p.align_offset(layout.align()) == 0);
                unsafe { p.write_bytes(step as u8, size) };
                held.push((p, layout, step as u8));
            } else {
                let (p, layout, with) = held.swap_remove(random(held.len()));
                assert!(unsafe { std::slice::from_raw_parts(p, layout.size()) }.iter().all(|&b| b == with), "another's bytes");
                unsafe { back(p, layout) };
            }
        }
        // (That it is all used up is part of what is tried.)
        assert!(refused > 0 && used().1 > (HELD - FOR_SMALL) / 10 * 9, "{refused} refused, {:?} used", used());
        let small = Layout::from_size_align(SMALL, 1).unwrap();
        while used().0 <= HELD - SMALL {
            let p = block(small);
            if p.is_null() {
                break;
            }
            unsafe { p.write_bytes(7, SMALL) };
            held.push((p, small, 7));
        }
        assert!(used().0 > HELD - FOR_SMALL, "{:?}: the last of it is not for the small ones", used());
        for (p, layout, _) in held {
            unsafe { back(p, layout) };
        }
        assert_eq!(used().0, 0);
        // One piece again: nothing but the whole is left.
        GAPS.with(usize::MAX, |g| unsafe { assert!((*g.first).size == HELD && (*g.first).next.is_null()) }).unwrap();
        let (tries, before) = (std::cell::Cell::new(0), times());
        let again = || {
            tries.set(tries.get() + 1);
            if tries.get() == 3 { std::ptr::dangling_mut() } else { null_mut() }
        };
        let unasked = Unasked::begin();
        assert!(!super::refused(&again).is_null() && tries.get() == 3 && times() > before);
        drop(unasked);
        assert!(!holds(&raw const refused as *const u8));
    }

    /// A library was refused memory and said so, and its reader called the file damaged.
    #[test]
    #[ignore = "stops all work: in_a_process_of_their_own runs it"]
    fn no_damaged_file_where_a_library_lacked_memory() {
        use crate::{Error, ErrorKind};
        let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let ends = |e: fn() -> Error| {
            let work = || {
                crate::room::leave_out();
                Err::<(), _>(e())
            };
            crate::work::unless_no_memory("no memory", work).unwrap_err().kind
        };
        assert_eq!(ends(|| Error::unreadable("damaged", Vec::<String>::new())), ErrorKind::Memory);
        assert_eq!(ends(|| Error::new(ErrorKind::FileNotFound, "gone")), ErrorKind::FileNotFound);
        assert_eq!(ends(Error::cancelled), ErrorKind::Cancelled);
    }

    #[test]
    #[ignore = "stops all work: in_a_process_of_their_own runs it"]
    fn a_thread_that_waits_is_never_told_no() {
        let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let asked = |waits: bool| {
            let tries = std::cell::Cell::new(0);
            let again = || {
                tries.set(tries.get() + 1);
                if tries.get() == 520 { std::ptr::dangling_mut() } else { null_mut() }
            };
            let _waits = waits.then(Waits::begin);
            // (Deep down its stack too.)
            let deep = std::hint::black_box([0u8; 1 << 20]);
            (!super::refused(&again).is_null(), tries.get(), deep[7]).0
        };
        std::thread::Builder::new().stack_size(WAITS_STACK).spawn(move || assert!(!asked(false) && asked(true) && !asked(false))).unwrap().join().unwrap();
        // The others beside it are told as before.
        let (tell, told) = std::sync::mpsc::channel();
        let (end, ended) = std::sync::mpsc::channel::<()>();
        let one = std::thread::Builder::new().stack_size(WAITS_STACK).spawn(move || {
            let _waits = Waits::begin();
            tell.send(waits()).unwrap();
            let _ = ended.recv();
        });
        assert!(told.recv().unwrap() && !waits());
        assert!(!std::thread::spawn(waits).join().unwrap());
        drop(end);
        one.unwrap().join().unwrap();
        assert!(WAITING.iter().all(|of| of.load(Acquire) == 0));
    }

    #[test]
    #[ignore = "stops all work: in_a_process_of_their_own runs it"]
    fn a_thread_waits_in_vain_once() {
        let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let ms = || {
            let from = std::time::Instant::now();
            assert!(waited_for(null_mut, null_mut).is_null());
            from.elapsed().as_millis()
        };
        let first = ms();
        let next = [ms(), ms(), ms()];
        assert!(first >= 2000 && next.iter().sum::<u128>() < 1500, "{first}, then {next:?}");
        // Another one (the window's, say) has its own two seconds.
        let other = std::thread::spawn(move || (waited_for(null_mut, null_mut).is_null(), first)).join().unwrap();
        assert!(other.0 && IN_VAIN.iter().filter(|t| t.load(Acquire) != 0).count() == 2);
        // What comes meanwhile is had; and once the memory is there again all is as before.
        assert!(!waited_for(null_mut, std::ptr::dangling_mut).is_null());
        FLAGS.with(usize::MAX, |f| f.over());
        assert!(ms() >= 2000);
        FLAGS.with(usize::MAX, |f| f.over());
    }

    #[test]
    #[ignore = "stops all work: in_a_process_of_their_own runs it"]
    fn all_work_is_told_and_no_other() {
        let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        let flags: Vec<AtomicI32> = [0, 0, 1, 0].map(AtomicI32::new).into();
        let is = |want: [i32; 4]| flags.iter().map(|f| f.load(Relaxed)).eq(want);
        let first = Work::on(&flags[0]);
        let (shared, other, cancelled) = (Work::on(&flags[1]), Work::on(&flags[1]), Work::on(&flags[2]));
        let before = times();
        let layout = Layout::new::<u64>();
        let p = instead(layout);
        assert!(times() > before && is([2, 2, 1, 0]), "{flags:?}");
        assert!(first.starved() && shared.starved() && !cancelled.starved());
        // The last one that shares it puts it back; a cancel stays one.
        drop(shared);
        assert!(is([2, 2, 1, 0]));
        // New work, and work that ends, keep the small requests from the system for as
        // long as any goes on that was stopped.
        drop(Work::on(&flags[3]));
        assert!(SHORT.load(Relaxed) && stopping() == 2);
        drop(other);
        assert!(SHORT.load(Relaxed) && stopping() == 1);
        drop(first);
        assert!(!SHORT.load(Relaxed) && stopping() == 0);
        drop(cancelled);
        assert!(is([0, 0, 1, 0]));
        unsafe { back(p, layout) };
        let q = instead(layout);
        assert!(is([0, 0, 1, 0]));
        unsafe { back(q, layout) };
        // Far more work than there is room to remember.
        let many: Vec<AtomicI32> = (0..200).map(|_| AtomicI32::new(0)).collect();
        let works: Vec<Work> = many.iter().map(Work::on).collect();
        stop_all(usize::MAX);
        assert_eq!(works.iter().filter(|w| w.starved()).count(), 64);
        drop(works);
        assert!(many.iter().take(64).all(|f| f.load(Relaxed) == 0));
    }

    #[test]
    #[ignore = "stops all work: in_a_process_of_their_own runs it"]
    fn from_many_threads() {
        let _alone = ALONE.lock().unwrap_or_else(|p| p.into_inner());
        std::thread::scope(|s| {
            for t in 0..8u8 {
                s.spawn(move || {
                    let flag = AtomicI32::new(0);
                    for i in 0..2_000usize {
                        let work = Work::on(&flag);
                        let layout = Layout::from_size_align((i * 37) % 5000 + 1, 16).unwrap();
                        let p = instead(layout);
                        assert!(!p.is_null() && work.starved());
                        unsafe {
                            p.write_bytes(t, layout.size());
                            assert!(std::slice::from_raw_parts(p, layout.size()).iter().all(|&b| b == t));
                            back(p, layout);
                        }
                    }
                });
            }
        });
        assert_eq!(used().0, 0);
    }
}
