//! The engine for programs in C, and for what can call C: `deepfield.h` beside this says
//! what each function does (docs/ENGINE_DESIGN.md, 3.6).

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};

use dfv_jobs::list;
use dfv_jobs::service::{Code, Fault};

mod call;
mod host;
mod place;

use call::{call, with_stack, What};

/// Memory that isn't there: large requests are refused, small ones never (PHASE6_DESIGN 3).
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

/// `dfe_input`.
#[repr(C)]
pub struct CInput {
    path: *const c_char,
    data: *const c_void,
    size: usize,
}

/// The same, looked at.
#[derive(Clone, Copy)]
enum Input<'a> {
    Path(&'a str),
    Bytes(&'a [u8]),
}

/// `dfe_output`.
#[derive(Default)]
pub struct Output {
    data: Vec<u8>,
    width: c_int,
    height: c_int,
    mime: CString,
    message: CString,
}

/// `text` for C, which ends it at a zero.
fn c_text(text: &str) -> CString {
    CString::new(text.replace('\0', " ")).unwrap_or_default()
}

impl Output {
    fn json(text: String) -> Output {
        Output { data: text.into_bytes(), mime: c"application/json".into(), ..Output::default() }
    }

    fn picture(data: Vec<u8>, width: u32, height: u32, mime: &str, note: Option<String>) -> Output {
        let (width, height) = (width as c_int, height as c_int);
        Output { data, width, height, mime: c_text(mime), message: c_text(&note.unwrap_or_default()) }
    }
}

/// `dfe_stop`: 1 once it is asked to stop.
pub struct Stop(AtomicI32);

/// What `work` gives, or why it gives nothing, for the caller. No panic goes on into C.
///
/// # Safety
/// `out` is null, or there is room for a pointer.
unsafe fn answer(out: *mut *mut Output, work: impl FnOnce() -> Result<Output, Fault>) -> c_int {
    if out.is_null() {
        return Code::BadRequest.status().into();
    }
    // SAFETY: as the caller says; so below.
    unsafe { out.write(ptr::null_mut()) };
    let done = catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|why| {
        let why = why.downcast_ref::<String>().map(String::as_str).or_else(|| why.downcast_ref::<&str>().copied());
        Err(Fault::new(Code::Crashed, format!("A fault in the library: {}", why.unwrap_or("unknown"))))
    });
    let (code, output) = match done {
        Ok(output) => (0, output),
        Err(fault) => (fault.code.status().into(), Output { message: c_text(&fault.message), ..Output::default() }),
    };
    unsafe { out.write(Box::into_raw(Box::new(output))) };
    code
}

/// The work of `dfe_info` and those like it.
///
/// # Safety
/// As `deepfield.h` says.
unsafe fn with_input(what: What, input: *const CInput, options: *const c_char, stop: *const Stop, out: *mut *mut Output) -> c_int {
    let bad = |said: String| Fault::new(Code::BadRequest, said);
    let text = |text: *const c_char, name: &str| {
        // SAFETY: not null, and ends with a zero, as the caller says.
        unsafe { CStr::from_ptr(text) }.to_str().map_err(|_| bad(format!("The {name} isn't UTF-8.")))
    };
    let work = || {
        let options = if options.is_null() { "" } else { text(options, "options")? };
        // SAFETY: each is null or what the caller says it is, for as long as this call takes.
        let input = match unsafe { input.as_ref() } {
            Some(i) if i.path.is_null() && !i.data.is_null() && i.size <= isize::MAX as usize => {
                Input::Bytes(unsafe { std::slice::from_raw_parts(i.data.cast(), i.size) })
            }
            Some(i) if !i.path.is_null() && i.data.is_null() => Input::Path(text(i.path, "path")?),
            _ => return Err(bad("The input is a path or data, one of the two.".into())),
        };
        let never = AtomicI32::new(0);
        call(what, input, options, unsafe { stop.as_ref() }.map_or(&never, |stop| &stop.0))
    };
    unsafe { answer(out, work) }
}

#[no_mangle]
pub extern "C" fn dfe_version() -> c_int {
    10000
}

/// # Safety
/// As `deepfield.h` says; so for all below.
#[no_mangle]
pub unsafe extern "C" fn dfe_formats(out: *mut *mut Output) -> c_int {
    unsafe { answer(out, || host::ready().and_then(|()| with_stack(|| Ok(Output::json(list::for_programs()))))) }
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_info(input: *const CInput, options: *const c_char, out: *mut *mut Output) -> c_int {
    unsafe { with_input(What::Info, input, options, ptr::null(), out) }
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_thumbnail(input: *const CInput, options: *const c_char, stop: *mut Stop, out: *mut *mut Output) -> c_int {
    unsafe { with_input(What::Thumbnail, input, options, stop, out) }
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_pixels(input: *const CInput, options: *const c_char, stop: *mut Stop, out: *mut *mut Output) -> c_int {
    unsafe { with_input(What::Pixels, input, options, stop, out) }
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_convert(input: *const CInput, options: *const c_char, stop: *mut Stop, out: *mut *mut Output) -> c_int {
    unsafe { with_input(What::Convert, input, options, stop, out) }
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_data(o: *const Output) -> *const c_void {
    unsafe { o.as_ref() }.map_or(ptr::null(), |o| o.data.as_ptr().cast())
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_size(o: *const Output) -> usize {
    unsafe { o.as_ref() }.map_or(0, |o| o.data.len())
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_width(o: *const Output) -> c_int {
    unsafe { o.as_ref() }.map_or(0, |o| o.width)
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_height(o: *const Output) -> c_int {
    unsafe { o.as_ref() }.map_or(0, |o| o.height)
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_type(o: *const Output) -> *const c_char {
    unsafe { o.as_ref() }.map_or(c"".as_ptr(), |o| o.mime.as_ptr())
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_message(o: *const Output) -> *const c_char {
    unsafe { o.as_ref() }.map_or(c"".as_ptr(), |o| o.message.as_ptr())
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_free(o: *mut Output) {
    if !o.is_null() {
        // SAFETY: it came from a box, and the caller gives it back once.
        drop(unsafe { Box::from_raw(o) });
    }
}

#[no_mangle]
pub extern "C" fn dfe_stop_new() -> *mut Stop {
    Box::into_raw(Box::new(Stop(AtomicI32::new(0))))
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_stop_now(stop: *mut Stop) {
    if let Some(stop) = unsafe { stop.as_ref() } {
        stop.0.store(1, Ordering::Release);
    }
}

/// # Safety
#[no_mangle]
pub unsafe extern "C" fn dfe_stop_free(stop: *mut Stop) {
    if !stop.is_null() {
        // SAFETY: it came from a box, and the caller gives it back once.
        drop(unsafe { Box::from_raw(stop) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_PATH: CInput = CInput { path: ptr::null(), data: ptr::null(), size: 0 };

    #[test]
    fn what_is_given_is_taken_back() {
        let mut out = ptr::null_mut();
        // SAFETY: `out` is a place for a pointer, and each thing is given back once.
        unsafe {
            assert_eq!(dfe_formats(&mut out), 0);
            assert!((*out).data.starts_with(b"{\"form\":1,"));
            assert_eq!(CStr::from_ptr(dfe_type(out)), c"application/json");
            assert_eq!((dfe_width(out), dfe_height(out), CStr::from_ptr(dfe_message(out))), (0, 0, c""));
            dfe_free(out);
            dfe_free(ptr::null_mut());
            assert_eq!(dfe_formats(ptr::null_mut()), 400);
            assert_eq!(CStr::from_ptr(dfe_type(ptr::null())), c"");
            assert_eq!(dfe_info(&NO_PATH, ptr::null(), &mut out), 400);
            assert_eq!(CStr::from_ptr(dfe_message(out)), c"The input is a path or data, one of the two.");
            dfe_free(out);
            let stop = dfe_stop_new();
            dfe_stop_now(stop);
            assert!(dfv_jobs::stop::asked(&(*stop).0));
            dfe_stop_free(stop);
        }
    }

    #[test]
    fn a_panic_is_an_answer() {
        let mut out = ptr::null_mut();
        // SAFETY: as above.
        unsafe {
            let works: [fn() -> Result<Output, Fault>; 2] = [|| panic!("no {}\0", 1), || with_stack(|| panic!("no {}\0", 1))];
            for work in works {
                assert_eq!(answer(&mut out, work), 500);
                assert_eq!(CStr::from_ptr(dfe_message(out)), c"A fault in the library: no 1 ");
                dfe_free(out);
            }
        }
    }
}
