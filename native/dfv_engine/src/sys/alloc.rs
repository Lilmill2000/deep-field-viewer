//! The program's allocator on Linux and macOS, where asking for more memory
//! than there is isn't refused by the system. Item S2 fills this in: it will
//! count what is held in big blocks and refuse a request there is no room for
//! (PHASE6_DESIGN 3). Until then it hands everything on to the system.
//! `dfv_app` and `engine_bench` switch it on.

use std::alloc::{GlobalAlloc, Layout, System};

pub struct Alloc;

// SAFETY: every call goes to `System` as it came.
unsafe impl GlobalAlloc for Alloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        System.alloc(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        System.alloc_zeroed(layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        System.realloc(ptr, layout, new_size)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }
}
