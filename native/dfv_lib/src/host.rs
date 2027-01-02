//! What is asked of the program that the library is loaded into, once: that it has the
//! memory to begin, that the library stays, and that no child made by `fork` uses it.

use std::sync::OnceLock;

use dfv_jobs::service::{Code, Fault};

/// Before any work.
pub fn ready() -> Result<(), Fault> {
    static BEGUN: OnceLock<(bool, u32)> = OnceLock::new();
    let &(room, process) = BEGUN.get_or_init(|| {
        stay();
        // (A panic is told to the caller, not written to the program's stderr.)
        #[cfg(not(test))]
        std::panic::set_hook(Box::new(|_| {}));
        (dfv_engine::sys::guard(), std::process::id())
    });
    if process != std::process::id() {
        // (The pool's threads are the parent's: a call would wait for them for ever.)
        let said = "This process was made by fork() after its parent had used the library: it can't be used here.";
        return Err(Fault::new(Code::NotAvailable, said));
    }
    if !room {
        return Err(Fault::new(Code::NoMemory, dfv_engine::messages::NO_MEMORY_START));
    }
    Ok(())
}

/// The library is never unloaded: its threads, and what it has told the system to call,
/// would be left without their code.
#[cfg(windows)]
fn stay() {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(flags: u32, name: *const c_void, module: *mut *mut c_void) -> i32;
    }
    const PIN: u32 = 1;
    const FROM_ADDRESS: u32 = 4;
    let mut module = std::ptr::null_mut();
    // SAFETY: an address in this library, and a place for its handle.
    unsafe { GetModuleHandleExW(PIN | FROM_ADDRESS, stay as *const () as *const c_void, &mut module) };
}

/// As above.
#[cfg(target_os = "macos")]
fn stay() {
    // SAFETY: an address in this library, and a structure to fill; the name found is the
    // system's own and ends with a zero.
    unsafe {
        let mut of: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(stay as *const () as *const libc::c_void, &mut of) != 0 && !of.dli_fname.is_null() {
            libc::dlopen(of.dli_fname, libc::RTLD_LAZY | libc::RTLD_NOLOAD | libc::RTLD_NODELETE);
        }
    }
}

/// (The library's file says so itself: build.rs.)
#[cfg(target_os = "linux")]
fn stay() {}
