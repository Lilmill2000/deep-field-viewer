//! The program's allocator: the system's own, and what to do when that says
//! "no" (PHASE6_DESIGN 3; P6-S2, P6-W5).
//!
//! - A large request that is refused is refused: whoever makes it has asked
//!   with `try_reserve`, and says so in words.
//! - A small one can't be told "no": it would end the program. It is answered
//!   from what is held back for that (`spare`), and all work stops.
//! - Linux and macOS never say "no" by themselves: `counted` does it for them,
//!   for blocks of more than 1 MB.
//!
//! While there is memory it is the system's allocator and one comparison: no
//! lock, no count. `dfv_app` and `engine_bench` switch it on.

use std::alloc::{GlobalAlloc, Layout, System};

#[cfg(unix)]
use super::counted;
#[cfg(unix)]
pub use super::counted::{allow, held};
#[cfg(windows)]
use super::kept;
use super::spare;

pub struct Alloc;

/// Whether `counted` answers for blocks of this size. (Never one of `spare`'s.)
#[cfg(unix)]
#[inline(always)]
fn is_counted(size: usize) -> bool {
    size > spare::LARGEST
}

/// A block from where one of its size comes from; null when it is refused.
///
/// # Safety
/// As `GlobalAlloc::alloc` (zeroed: `alloc_zeroed`).
#[inline(always)]
pub(super) unsafe fn plain(layout: Layout, zeroed: bool) -> *mut u8 {
    #[cfg(unix)]
    if is_counted(layout.size()) {
        return counted::alloc(layout, zeroed);
    }
    let ptr = if zeroed { System.alloc_zeroed(layout) } else { System.alloc(layout) };
    #[cfg(windows)]
    if layout.size() > spare::LARGEST && !ptr.is_null() && !leaves_some() {
        System.dealloc(ptr, layout);
        return std::ptr::null_mut();
    }
    ptr
}

/// `plain` for those who seldom ask: one copy of it.
///
/// # Safety
/// As `plain`.
#[cold]
#[inline(never)]
pub(super) unsafe fn plain_again(layout: Layout, zeroed: bool) -> *mut u8 {
    plain(layout, zeroed)
}

/// Whether there is still something for the small requests, which a large one is
/// not to take from them: Windows' own heap can't bear it (`spare::keeps_away`).
#[cfg(windows)]
fn leaves_some() -> bool {
    dfv_core::api::can_have(2 << 20)
}

/// `Alloc`'s answer to a request that counts while memory is promised (`kept`).
///
/// # Safety
/// As `GlobalAlloc::alloc` (zeroed: `alloc_zeroed`).
#[cfg(windows)]
#[cold]
#[inline(never)]
unsafe fn of_a_promise(layout: Layout, zeroed: bool) -> *mut u8 {
    kept::taken(layout.size());
    let mut ptr = plain_again(layout, zeroed);
    if ptr.is_null() {
        ptr = if zeroed { zeroes_instead(layout) } else { spare::instead(layout) };
    }
    if ptr.is_null() || spare::holds(ptr) {
        kept::given(layout.size());
    }
    ptr
}

/// The same for `realloc`. (Counted as a new block and the old one: for a moment there may be both.)
///
/// # Safety
/// As `GlobalAlloc::realloc`.
#[cfg(windows)]
#[cold]
#[inline(never)]
unsafe fn resized_of_a_promise(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    if spare::holds(ptr) || spare::keeps_away(new_size) {
        return moved(ptr, layout, new_size); // (Its two steps count.)
    }
    kept::taken(new_size);
    let ask: &dyn Fn() -> *mut u8 = &|| if new_size <= spare::LARGEST || new_size <= layout.size() || leaves_some() { System.realloc(ptr, layout, new_size) } else { std::ptr::null_mut() };
    let mut new = ask();
    if new.is_null() && new_size > spare::LARGEST && new_size > layout.size() {
        new = spare::refused(ask);
    }
    if !new.is_null() {
        if layout.size() >= kept::FROM {
            kept::given(layout.size());
        }
        return new;
    }
    kept::given(new_size);
    match new_size {
        n if n <= layout.size() => ptr,
        n if n > spare::LARGEST => new,
        _ => moved(ptr, layout, new_size),
    }
}

// SAFETY: every block is `System`'s, `counted`'s or `spare`'s, asked for and
// given back with the layout the caller names; whose it is, is told by its size
// and its place. A refusal is a null pointer and leaves the old block as it was.
// (Never inlined: put into every place that asks for memory they make the program
// 650 KB larger and reading a PNG on many threads 1% slower.)
unsafe impl GlobalAlloc for Alloc {
    #[inline(never)]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if spare::keeps_away(layout.size()) {
            let ptr = spare::at_once(layout);
            if !ptr.is_null() {
                return ptr;
            }
        }
        #[cfg(windows)]
        if layout.size() >= kept::FROM && kept::any() {
            return of_a_promise(layout, false);
        }
        let ptr = plain(layout, false);
        if ptr.is_null() { spare::instead(layout) } else { ptr }
    }

    #[inline(never)]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if spare::keeps_away(layout.size()) {
            let ptr = spare::at_once(layout);
            if !ptr.is_null() {
                ptr.write_bytes(0, layout.size());
                return ptr;
            }
        }
        #[cfg(windows)]
        if layout.size() >= kept::FROM && kept::any() {
            return of_a_promise(layout, true);
        }
        let ptr = plain(layout, true);
        if ptr.is_null() { zeroes_instead(layout) } else { ptr }
    }

    #[inline(never)]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[cfg(unix)]
        if is_counted(layout.size()) {
            return counted::dealloc(ptr, layout);
        }
        if spare::holds(ptr) {
            return spare::back(ptr, layout);
        }
        System.dealloc(ptr, layout);
        #[cfg(windows)]
        if layout.size() >= kept::FROM && kept::any() {
            kept::given(layout.size());
        }
    }

    #[inline(never)]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[cfg(windows)]
        if new_size >= kept::FROM && kept::any() {
            return resized_of_a_promise(ptr, layout, new_size);
        }
        if !spare::holds(ptr) && !spare::keeps_away(new_size) {
            #[cfg(windows)]
            if new_size > spare::LARGEST && new_size > layout.size() && !leaves_some() {
                return spare::refused(&|| if leaves_some() { System.realloc(ptr, layout, new_size) } else { std::ptr::null_mut() });
            }
            #[cfg(unix)]
            if is_counted(layout.size()) || is_counted(new_size) {
                let again = || counted::realloc(ptr, layout, new_size);
                let new = again();
                return if new.is_null() { spare::refused(&again) } else { new };
            }
            let new = System.realloc(ptr, layout, new_size);
            if !new.is_null() {
                return new;
            }
            if new_size <= layout.size() {
                // (Neither system asks for the size when it takes a block back.)
                return ptr;
            }
        }
        moved(ptr, layout, new_size)
    }
}

/// A block of `spare`'s with zeros in it: another may have used it before.
#[cold]
unsafe fn zeroes_instead(layout: Layout) -> *mut u8 {
    let ptr = spare::instead(layout);
    if !ptr.is_null() {
        ptr.write_bytes(0, layout.size());
    }
    ptr
}

/// `realloc` out of `spare`'s, or into it when the system has no room.
#[cold]
#[inline(never)]
unsafe fn moved(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    let new = Alloc.alloc(Layout::from_size_align_unchecked(new_size, layout.align()));
    if !new.is_null() {
        std::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
        Alloc.dealloc(ptr, layout);
    }
    new
}
