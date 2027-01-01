//! DLLs loaded on first use (PHASE3_DESIGN §1.2). The exe links only
//! KERNEL32, msvcrt, ntdll, bcryptprimitives, api-ms-win-core-synch,
//! USER32, GDI32 and dwmapi at start-up; anything else (shell32, ole32,
//! comctl32) is loaded after the first frame with
//! `LoadLibraryExW(name, LOAD_LIBRARY_SEARCH_SYSTEM32)` and `GetProcAddress`,
//! as the engine loads ole32 for Windows' codecs (`small/wic.rs`). A
//! function of such a DLL is never called through the `windows` crate's
//! bindings: that would make it a load-time import (raw-dylib).
//!
//! The other systems have none of these: there `loaded` is always false.

#[cfg(windows)]
use std::ffi::c_void;
use std::sync::OnceLock;

#[cfg(windows)]
use windows::core::{PCSTR, PCWSTR};
#[cfg(windows)]
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

/// A system DLL, loaded the first time one of its functions is asked for.
pub struct Lib {
    /// The file name, NUL-terminated UTF-16 is made from it.
    #[cfg(windows)]
    name: &'static str,
    module: OnceLock<Option<usize>>,
}

pub static SHELL32: Lib = Lib::new("shell32.dll");
pub static OLE32: Lib = Lib::new("ole32.dll");
pub static COMCTL32: Lib = Lib::new("comctl32.dll");

impl Lib {
    pub const fn new(_name: &'static str) -> Lib {
        Lib {
            #[cfg(windows)]
            name: _name,
            module: OnceLock::new(),
        }
    }

    /// The module handle, loading it from System32 on first use.
    #[cfg(windows)]
    fn module(&self) -> Option<usize> {
        *self.module.get_or_init(|| {
            let wide: Vec<u16> = self.name.encode_utf16().chain(Some(0)).collect();
            // SAFETY: a NUL-terminated name; the module stays loaded for the
            // life of the process (never freed).
            unsafe { LoadLibraryExW(PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .ok()
                .map(|m| m.0 as usize)
        })
    }

    /// The address of `name` (NUL-terminated ASCII), or None. Cast it to the
    /// function's own type with `std::mem::transmute` at the call site.
    #[cfg(windows)]
    pub fn proc(&self, name: &'static [u8]) -> Option<*const c_void> {
        assert_eq!(name.last(), Some(&0), "function names end in a NUL");
        let module = self.module()?;
        // SAFETY: a loaded module and a NUL-terminated name.
        let f = unsafe { GetProcAddress(windows::Win32::Foundation::HMODULE(module as *mut c_void), PCSTR(name.as_ptr())) }?;
        Some(f as *const c_void)
    }

    /// Whether the DLL is in the process now (without loading it).
    pub fn loaded(&self) -> bool {
        self.module.get().is_some_and(|m| m.is_some())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn loads_on_first_use_and_finds_functions() {
        let lib = Lib::new("shlwapi.dll");
        assert!(!lib.loaded());
        let f = lib.proc(b"PathIsRelativeW\0").expect("shlwapi has PathIsRelativeW");
        assert!(lib.loaded());
        type PathIsRelativeW = unsafe extern "system" fn(PCWSTR) -> i32;
        // SAFETY: the documented signature of PathIsRelativeW.
        let is_relative: PathIsRelativeW = unsafe { std::mem::transmute(f) };
        let rel: Vec<u16> = "a\\b.png\0".encode_utf16().collect();
        let abs: Vec<u16> = "C:\\a\\b.png\0".encode_utf16().collect();
        unsafe {
            assert_ne!(is_relative(PCWSTR(rel.as_ptr())), 0);
            assert_eq!(is_relative(PCWSTR(abs.as_ptr())), 0);
        }
        assert!(lib.proc(b"NoSuchFunctionAnywhere\0").is_none());
        assert!(Lib::new("no_such_dll_dfv.dll").proc(b"X\0").is_none());
        assert!(SHELL32.proc(b"DragAcceptFiles\0").is_some());
    }
}
