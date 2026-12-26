//! The big blocks of the program's allocator (`alloc`) on Linux and macOS
//! (PHASE6_DESIGN 3). Windows refuses memory it can't give; these systems
//! promise it and end the program when it is used. So what is promised in big
//! blocks is counted here, and a request there is no room for is answered "no":
//! every `try_reserve` then fails as on Windows. The blocks themselves are
//! the system's own. C libraries take their memory past it: for them the
//! planner counts.
//!
//! It takes no lock and no memory of its own.

use std::alloc::{GlobalAlloc, Layout, System};
use std::ptr::null_mut;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::atomic::{fence, AtomicUsize};

use super::alloc::Alloc;
use super::spare::LARGEST;

/// A request for this much more is checked: it asks the system how much there
/// is (15 to 50 us; writing to 64 MB for the first time takes about 12 ms). Under a limit
/// of `allow`'s every counted block is checked: macOS holds nobody to a limit of its own,
/// and work whose blocks are all smaller than this never met one there.
const CHECKED: usize = 64 << 20;

/// The system's own allocator can grow a block of this alignment or less in
/// place (std's `MIN_ALIGN` for 64-bit processors).
const PLAIN_ALIGN: usize = 16;

/// On a Mac with an Apple chip, blocks from this size on come straight from
/// the system and go straight back. Its allocator keeps what is freed, and the
/// system goes on counting it as this program's: 900 MB of 900, for good, and
/// `trim` gets nothing back (macos-26 runner, 2026-12-21). It costs what new
/// memory costs, 0.1 ms for each MB written to; smaller blocks, which come and
/// go much more often, stay with the allocator. An Intel Mac's counts right
/// and is four times as fast as this; Linux' own does the same as this from
/// 32 MB on at the latest. (`dfv_direct`: to try it on Linux.)
#[allow(unexpected_cfgs)]
const DIRECT: usize = if cfg!(any(all(target_os = "macos", target_arch = "aarch64"), dfv_direct)) { 8 << 20 } else { usize::MAX };

/// Bytes ever promised in counted blocks, and bytes ever given back: two
/// counts, so that `take` sees that something came back while it judged.
static TAKEN: AtomicUsize = AtomicUsize::new(0);
static GIVEN: AtomicUsize = AtomicUsize::new(0);

/// Blocks on their way back, begun and done: such a one still counts as
/// promised, but no longer as written to, until the system has it (3 to 4 ms
/// for 500 MB). `take` waits for them before it answers "no".
static BEGUN: AtomicUsize = AtomicUsize::new(0);
static DONE: AtomicUsize = AtomicUsize::new(0);

/// The most this process may have in all, whatever the system has.
static ALLOWED: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Judge requests as on a PC that has `bytes` for this process and no more (for tests).
pub fn allow(bytes: usize) {
    ALLOWED.store(bytes, Relaxed);
}

/// What `allow` leaves a process that has `own` bytes.
#[cfg(target_os = "macos")]
pub(super) fn allowed(own: u64) -> u64 {
    match ALLOWED.load(Relaxed) {
        usize::MAX => u64::MAX,
        all => (all as u64).saturating_sub(own),
    }
}

/// Bytes handed out in blocks of more than 1 MB.
pub fn held() -> usize {
    let given = GIVEN.load(Acquire);
    TAKEN.load(Relaxed).wrapping_sub(given)
}

/// What a block of `size` adds to the count.
fn counts(size: usize) -> usize {
    if size > LARGEST { size } else { 0 }
}

// -- Where the counted blocks are --------------------------------------------------

/// A counted block, for `written` to find: a block's memory is only taken
/// from the system page by page, as it is written to.
struct Block {
    /// 0: a free place; 1: one being filled in.
    start: AtomicUsize,
    size: AtomicUsize,
}

/// Far more than are held at once; one that finds no place counts as never
/// written to, which can only make an answer stricter.
static BLOCKS: [Block; 512] = [const { Block { start: AtomicUsize::new(0), size: AtomicUsize::new(0) } }; 512];

/// The places for a block at `ptr`, the likeliest first.
fn places(ptr: usize) -> impl Iterator<Item = &'static Block> {
    let first = (ptr >> 12).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (usize::BITS - 9);
    (0..BLOCKS.len()).map(move |i| &BLOCKS[(first + i) % BLOCKS.len()])
}

fn enter(ptr: usize, size: usize) {
    let free = |b: &&Block| b.start.load(Relaxed) == 0 && b.start.compare_exchange(0, 1, Acquire, Relaxed).is_ok();
    if let Some(b) = places(ptr).find(free) {
        b.size.store(size, Relaxed);
        b.start.store(ptr, Release);
    }
}

/// Forget the block at `ptr`: before it goes back, when its place in memory
/// can become another's.
fn leave(ptr: usize) {
    if let Some(b) = places(ptr).find(|b| b.start.load(Relaxed) == ptr) {
        b.start.store(0, Release);
    }
}

/// How much of the counted blocks is in memory. (Pages in the swap file count
/// as never written to: they want their room again.)
fn written() -> usize {
    let one = |b: &Block| {
        let (start, size) = (b.start.load(Acquire), b.size.load(Relaxed));
        if start < 2 {
            return 0;
        }
        let found = super::resident(start, size);
        // Given back meanwhile: what was seen there may be another's.
        fence(Acquire);
        let same = b.start.load(Relaxed) == start && b.size.load(Relaxed) == size;
        if same {
            found
        } else {
            0
        }
    };
    // (Linux shows a page that was only read as there, though it takes none,
    // and some containers show every page so: never more than the process has.)
    BLOCKS.iter().map(one).sum::<usize>().min(super::own() as usize)
}

/// What this process could still fill.
fn left() -> usize {
    let left = super::memory().map_or(usize::MAX, |n| n as usize);
    match ALLOWED.load(Relaxed) {
        usize::MAX => left,
        all => left.min(all.saturating_sub(super::own() as usize)),
    }
}

/// What `take` would say to `more` now, but for what is on its way back.
pub(super) fn could_have(more: usize) -> bool {
    let all = held().saturating_add(more);
    let left = left();
    all <= left || all <= left.saturating_add(written())
}

/// The most that `could_have` says yes to.
pub(super) fn unpromised() -> usize {
    let held = held();
    left().saturating_add(written()).saturating_sub(held)
}

/// Count `more` bytes; false, and nothing counted, when there is no room:
/// what is left must hold all that was promised and not yet written to, and
/// `more`. (Other memory of ours, small blocks or a C library's, is only in
/// what is left.)
fn take(more: usize) -> bool {
    if more < CHECKED && ALLOWED.load(Relaxed) == usize::MAX {
        TAKEN.fetch_add(more, Relaxed);
        return true;
    }
    let (mut trimmed, mut again) = (false, 0);
    for _ in 0..400 {
        // In this order, so that whatever other threads take, write to or
        // give back in between can only make the answer stricter.
        let done = DONE.load(Acquire);
        let given = GIVEN.load(Acquire);
        let fits = |room: usize| {
            let grow = |taken: usize| {
                let held = taken.wrapping_sub(given).checked_add(more)?;
                (held <= room).then(|| taken.wrapping_add(more))
            };
            TAKEN.try_update(Relaxed, Relaxed, grow).is_ok()
        };
        // Mostly there is room for all of it, written to or not.
        if fits(left()) {
            return true;
        }
        let written = written();
        if fits(left().saturating_add(written)) {
            return true;
        }
        // No; but some may be on its way back, lie in the system's allocator,
        // or have come back just now.
        if BEGUN.load(Acquire) != done {
            std::thread::sleep(std::time::Duration::from_micros(200));
        } else if !trimmed {
            super::trim();
            trimmed = true;
        } else if again == 4 || GIVEN.load(Acquire) == given {
            break;
        } else {
            again += 1;
        }
    }
    false
}

fn give(back: usize) {
    GIVEN.fetch_add(back, Release);
}

/// Before `leave`; and, when the block's memory is back and the count is
/// right again, `done`. Nothing in between may ask for memory.
fn begin() {
    BEGUN.fetch_add(1, Release);
}

fn done() {
    DONE.fetch_add(1, Release);
}

/// A counted block: `get` asks the system for it.
#[cold]
#[inline(never)]
fn big(size: usize, get: impl FnOnce() -> *mut u8) -> *mut u8 {
    if !take(size) {
        return null_mut();
    }
    let ptr = get();
    if ptr.is_null() {
        give(size);
    } else {
        enter(ptr as usize, size);
    }
    ptr
}

/// Whether a block is of the direct kind: told from what it was asked with,
/// which every later call names again. (No page is smaller than 4 KB.)
#[inline]
fn direct(layout: &Layout) -> bool {
    layout.size() >= DIRECT && layout.align() <= 4096
}

/// A counted block, from where its kind comes from.
unsafe fn get(layout: Layout, zeroed: bool) -> *mut u8 {
    if direct(&layout) {
        super::take_pages(layout.size())
    } else if zeroed {
        System.alloc_zeroed(layout)
    } else {
        System.alloc(layout)
    }
}

unsafe fn put(ptr: *mut u8, layout: Layout) {
    if direct(&layout) {
        super::give_pages(ptr, layout.size());
    } else {
        System.dealloc(ptr, layout);
    }
}

// The four of `GlobalAlloc`, for the blocks that are counted: those too large
// for what is held back (`spare`), 1 MB. Smaller ones don't come here.

/// # Safety
/// As `GlobalAlloc::alloc` (zeroed: `alloc_zeroed`).
pub(super) unsafe fn alloc(layout: Layout, zeroed: bool) -> *mut u8 {
    big(layout.size(), || get(layout, zeroed))
}

/// # Safety
/// As `GlobalAlloc::dealloc`.
#[inline(never)]
pub(super) unsafe fn dealloc(ptr: *mut u8, layout: Layout) {
    begin();
    leave(ptr as usize);
    put(ptr, layout);
    give(layout.size());
    done();
}

/// A direct block made longer or shorter where it is; false, and nothing
/// changed, when something lies behind it. (Its growth is counted already.)
unsafe fn in_place(ptr: *mut u8, old: usize, new: usize) -> bool {
    begin();
    leave(ptr as usize);
    let fits = super::resize_pages(ptr, old, new);
    let size = if fits { new } else { old };
    enter(ptr as usize, size);
    give(old.max(new) - size);
    done();
    fits
}

/// `GlobalAlloc::realloc` from or to a counted block.
///
/// # Safety
/// As there; a block that isn't counted is the system's.
#[cold]
#[inline(never)]
pub(super) unsafe fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    let wanted = Layout::from_size_align_unchecked(new_size, layout.align());
    if direct(&layout) && direct(&wanted) {
        // (No room for its growth: none for a second block either.)
        if new_size > layout.size() && !take(new_size - layout.size()) {
            return null_mut();
        }
        if in_place(ptr, layout.size(), new_size) {
            return ptr;
        }
    }
    if layout.align() > PLAIN_ALIGN || direct(&layout) || direct(&wanted) {
        // It moves through a second block: that one counts too.
        let new = if new_size > LARGEST { super::alloc::plain(wanted, false) } else { Alloc.alloc(wanted) };
        if !new.is_null() {
            std::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
            Alloc.dealloc(ptr, layout);
        }
        return new;
    }
    let (old, new) = (counts(layout.size()), counts(new_size));
    if new > old && !take(new - old) {
        return null_mut();
    }
    begin();
    if old > 0 {
        leave(ptr as usize);
    }
    let moved = System.realloc(ptr, layout, new_size);
    // What there is now: the new block, or the old one as it was.
    let (at, size) = if moved.is_null() { (ptr, old) } else { (moved, new) };
    if size > 0 {
        enter(at as usize, size);
    }
    give(old.max(new) - size);
    done();
    moved
}
