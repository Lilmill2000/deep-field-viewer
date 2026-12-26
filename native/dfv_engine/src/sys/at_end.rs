//! What each thread has to do at its end, on Linux (P6-L9).
//!
//! The first use of a `thread_local!` that has something to drop is told to the C
//! library, so that it is dropped when the thread ends. glibc writes that down in
//! 32 bytes it asks for then, and ends the program when it gets none ("failed to
//! register TLS destructor: out of memory"): in 25 of 240 runs of 16 threads that began
//! while memory was short. Nobody can be told "no" there, so it is one of the small
//! requests that `spare` answers.
//!
//! Rust, and the C++ in this program's own file, look for `NAME` and find the one
//! below; what the system's libraries call is glibc's as before (theirs may be
//! unloaded, which glibc then waits with).

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Once;

use super::spare;

const NAME: &CStr = c"__cxa_thread_atexit_impl";

// (In this file only: else the system's libraries would find it before glibc's.)
std::arch::global_asm!(".hidden __cxa_thread_atexit_impl");

type Drops = unsafe extern "C" fn(*mut c_void);

struct Entry {
    drops: Drops,
    of: *mut c_void,
    before: *mut Entry,
}

const NONE: u32 = u32::MAX;
/// Where each thread has the last one written down.
static KEY: AtomicU32 = AtomicU32::new(NONE);

/// Called before Rust's own start (`before_rust`), while there is memory: the key is one
/// of the first 32, for which a thread needs none.
pub(super) fn begin() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let mut key = 0;
        // SAFETY: a number to write to, and a function of the kind asked for.
        if unsafe { libc::pthread_key_create(&mut key, Some(end)) } != 0 {
            return;
        }
        KEY.store(key, Ordering::Release);
        // The main thread's keys are never asked for at the end of the program: glibc is
        // told of it once, and does it where it did.
        // SAFETY: plain questions; what is found under this name has this form.
        unsafe {
            let glibcs = libc::dlsym(libc::RTLD_NEXT, NAME.as_ptr() as *const c_char);
            if libc::syscall(libc::SYS_gettid) == libc::getpid() as libc::c_long && !glibcs.is_null() {
                let register: unsafe extern "C" fn(Drops, *mut c_void, *mut c_void) -> c_int = std::mem::transmute(glibcs);
                register(end, null_mut(), (&raw const KEY) as *mut c_void);
            }
        }
    });
}

/// `drops(of)` when this thread ends, the last one told first.
///
/// # Safety
/// As glibc's: `drops` may be called with `of` at the end of this thread.
#[unsafe(no_mangle)]
unsafe extern "C" fn __cxa_thread_atexit_impl(drops: Drops, of: *mut c_void, _file: *mut c_void) -> c_int {
    begin();
    let key = KEY.load(Ordering::Acquire);
    const LAYOUT: Layout = Layout::new::<Entry>();
    // SAFETY: a block for an `Entry`, which only this thread knows; the key is there.
    unsafe {
        let mut entry = System.alloc(LAYOUT) as *mut Entry;
        if entry.is_null() {
            // (One of 32 bytes: no work has to stop for it yet.)
            entry = spare::at_once(LAYOUT).cast();
        }
        if entry.is_null() {
            entry = spare::instead(LAYOUT).cast();
        }
        if entry.is_null() || key == NONE {
            std::alloc::handle_alloc_error(LAYOUT);
        }
        entry.write(Entry { drops, of, before: libc::pthread_getspecific(key).cast() });
        if libc::pthread_setspecific(key, entry.cast()) != 0 {
            std::alloc::handle_alloc_error(LAYOUT);
        }
    }
    0
}

/// The thread ends: all that was written down, and what is written down meanwhile.
unsafe extern "C" fn end(last: *mut c_void) {
    let key = KEY.load(Ordering::Acquire);
    // SAFETY: the entries are this thread's own, each taken out before it is used. (A key
    // is already empty when its function is called with what it held.)
    unsafe {
        if !last.is_null() {
            libc::pthread_setspecific(key, last);
        }
        loop {
            let entry = libc::pthread_getspecific(key) as *mut Entry;
            if entry.is_null() {
                return;
            }
            let Entry { drops, of, before } = entry.read();
            libc::pthread_setspecific(key, before.cast());
            super::alloc::Alloc.dealloc(entry.cast(), Layout::new::<Entry>());
            drops(of);
        }
    }
}
