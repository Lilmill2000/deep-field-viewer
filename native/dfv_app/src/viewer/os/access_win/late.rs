//! The functions of Windows that only AccessKit calls, found when the first of them
//! is called and not when the program is loaded.
//!
//! AccessKit has them from the `windows` crate, which would put UIAutomationCore.dll,
//! oleaut32.dll and the DLLs those bring into the program's table of imports, and so
//! into every start (PHASE3_DESIGN 1.2 allows user32, gdi32 and dwmapi). The linker
//! takes a function from an import library only if nobody else has it. Here somebody
//! has: each of these has the name and the parameters of the real one, finds that with
//! `lazy::Lib` and hands the call on.
//!
//! They are named for the whole program, so nobody else may call one of these through
//! the crate and hope for more. `tests_native/test_viewer_start.py` looks at the
//! program's imports, and finds the one that is missing here after AccessKit has
//! another version.

use std::ffi::c_void;
use std::ptr::null;

use crate::viewer::lazy::Lib;

static UIA: Lib = Lib::new("uiautomationcore.dll");
static OLEAUT32: Lib = Lib::new("oleaut32.dll");
static COMBASE: Lib = Lib::new("combase.dll");

/// UI Automation can be had. (Windows has it since Vista.)
pub fn there() -> bool {
    UIA.proc(b"UiaLookupId\0").is_some()
}

/// It has been asked for.
#[cfg(test)]
pub fn loaded() -> bool {
    UIA.loaded()
}

type P = *const c_void;
/// E_FAIL
const FAILS: i32 = 0x8000_4005u32 as i32;
/// S_FALSE: there is none.
const NONE: i32 = 1;

/// `= otherwise`: the answer when there is no such function.
macro_rules! late {
    ($($lib:ident fn $f:ident($($a:ident: $t:ty),*) $(-> $r:ty)? = $otherwise:expr;)*) => {$(
        #[allow(non_snake_case)]
        #[no_mangle]
        unsafe extern "system" fn $f($($a: $t),*) $(-> $r)? {
            let Some(f) = $lib.proc(concat!(stringify!($f), "\0").as_bytes()) else { return $otherwise };
            // SAFETY: the function of that name, with its own parameters.
            unsafe {
                let f: unsafe extern "system" fn($($t),*) $(-> $r)? = std::mem::transmute(f);
                f($($a),*)
            }
        }
    )*};
}

late! {
    UIA fn UiaLookupId(kind: i32, guid: P) -> i32 = 0;
    UIA fn UiaReturnRawElementProvider(window: P, wp: usize, lp: isize, element: P) -> isize = 0;
    UIA fn UiaHostProviderFromHwnd(window: P, out: P) -> i32 = FAILS;
    UIA fn UiaRaiseAutomationEvent(element: P, id: i32) -> i32 = FAILS;
    UIA fn UiaRaiseAutomationPropertyChangedEvent(element: P, id: i32, old: P, new: P) -> i32 = FAILS;
    UIA fn UiaGetReservedMixedAttributeValue(out: P) -> i32 = FAILS;
    UIA fn UiaGetReservedNotSupportedValue(out: P) -> i32 = FAILS;
    OLEAUT32 fn SafeArrayCreateVector(kind: u16, low: i32, count: u32) -> P = null();
    OLEAUT32 fn SafeArrayPutElement(array: P, at: P, value: P) -> i32 = FAILS;
    OLEAUT32 fn GetErrorInfo(reserved: u32, out: P) -> i32 = NONE;
    OLEAUT32 fn SetErrorInfo(reserved: u32, info: P) -> i32 = NONE;
    OLEAUT32 fn SysAllocStringLen(text: P, count: u32) -> P = null();
    OLEAUT32 fn SysFreeString(text: P) = ();
    OLEAUT32 fn SysStringLen(text: P) -> u32 = 0;
    OLEAUT32 fn VariantClear(variant: P) -> i32 = 0;
    COMBASE fn CoCreateFreeThreadedMarshaler(outer: P, out: P) -> i32 = FAILS;
}
