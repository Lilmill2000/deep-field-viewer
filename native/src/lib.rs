//! dfv_core.dll: the parts of Deep Field Viewer that are worth doing natively.
//!
//!   half     half-size copies for the zoom pyramid            (half.rs)
//!   png      parallel PNG writer and slab reader              (png/)
//!            any PNG decoded on many threads                  (png/read/)
//!   jpeg     baseline JPEG strips for a parallel encoder      (jpeg/)
//!   resize   Lanczos resize and bicubic turned crops          (resize.rs, affine.rs)
//!
//! Called from Python through ctypes (native.py), which releases Python's
//! lock for the length of each call. The app runs without this DLL, only
//! slower, so nothing here may take it down: every exported function checks
//! its arguments, catches panics, and answers with one of the codes below.
//! The words that go with a failure are kept per thread (dfv_last_error).
//!
//! Pixels are 8-bit RGB, three bytes each (the JPEG encoder also takes grey,
//! one byte each), reached through a pointer to the first row and the
//! distance in bytes from one row to the next, so a crop of a bigger picture
//! is passed without copying it.

// (Without the C functions much of what they use has no other user.)
#![cfg_attr(not(feature = "exports"), allow(dead_code))]

mod affine;
pub mod api;
mod cpu;
#[cfg(test)]
mod guarded;
mod half;
mod jpeg;
mod png;
mod pool;
mod resize;
#[cfg(test)]
#[path = "../dfv_engine/tests/common/tries.rs"]
mod tries;

use std::cell::RefCell;
use std::ffi::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};

pub const OK: i32 = 0;
/// The caller asked for the work to stop.
pub const CANCELLED: i32 = 1;
/// dfv_png_scan: a PNG, but not one to read slab by slab.
pub const NOT_SLABBED: i32 = 2;
/// dfv_png_decode: every row was decoded, but the file is damaged (a checksum
/// does not match, or its end is missing), so some pixels may be wrong.
pub const WARNED: i32 = 3;
/// dfv_jpeg_strip: the output buffer is too small; nothing in it is of use.
pub const NO_ROOM: i32 = 4;
pub const ERR_IO: i32 = -1;
pub const ERR_ARGS: i32 = -2;
/// A bug in this library (a panic that was caught).
pub const ERR_INTERNAL: i32 = -3;
/// The data handed in is damaged.
pub const ERR_DATA: i32 = -4;
/// Working memory could not be had; nothing is wrong with the arguments or the data.
pub const ERR_MEMORY: i32 = -5;

/// Interface version: the high half changes when a signature or meaning
/// changes, the low half when something is added. native.py checks both.
/// 2.3: dfv_png_write answers -5 when memory is short (2.2 and before ended the process).
pub const VERSION: u32 = (2 << 16) | 3;

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

/// A failure on its way out: the code to return and the words for it.
pub(crate) struct Fail {
    code: i32,
    message: String,
}

impl Fail {
    pub fn new(code: i32, message: impl Into<String>) -> Fail {
        Fail { code, message: message.into() }
    }
    pub fn args(message: impl Into<String>) -> Fail {
        Fail::new(ERR_ARGS, message)
    }
    /// A file couldn't be opened, read or written, which `message` says; or there was no memory for it.
    pub(crate) fn io(e: &std::io::Error, message: impl Into<String>) -> Fail {
        Fail::new(if no_memory(e) { ERR_MEMORY } else { ERR_IO }, message)
    }
}

/// Whether the system refused something because it has no memory left: a file can't be opened
/// or read then, or written, and nothing is wrong with it (P6-N3g). On Windows also the errors
/// that io::ErrorKind has no name for: 14 and 1450, 1455 (the promise of memory) and 1816 (a job's).
#[cold]
#[inline(never)]
pub fn no_memory(e: &std::io::Error) -> bool {
    #[cfg(windows)]
    if matches!(e.raw_os_error(), Some(8 | 14 | 1450 | 1455 | 1816)) {
        return true;
    }
    e.kind() == std::io::ErrorKind::OutOfMemory
}

impl From<pool::Stop> for Fail {
    fn from(stop: pool::Stop) -> Fail {
        match stop {
            pool::Stop::Cancelled => Fail::new(CANCELLED, "cancelled"),
            pool::Stop::Failed(message) => Fail::new(ERR_INTERNAL, message),
            pool::Stop::NoMemory => Fail::new(ERR_MEMORY, "There is not enough free memory for this."),
        }
    }
}

/// Working memory could not be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NoMemory;

/// Make `v` at least `n` long (new entries are `T::default()`), without
/// taking the process down when the memory is not there. Every buffer whose
/// size comes from a file or from the caller's numbers is made with this: a
/// failed allocation in Rust is not a panic but an abort, which `guard`
/// cannot catch.
pub(crate) fn grow<T: Clone + Default>(v: &mut Vec<T>, n: usize) -> Result<(), NoMemory> {
    if v.len() < n {
        reserve(v, n - v.len())?;
        v.resize(n, T::default());
    }
    Ok(())
}

/// Room for exactly `more` entries behind those of `v`, or NoMemory.
pub(crate) fn reserve<T>(v: &mut Vec<T>, more: usize) -> Result<(), NoMemory> {
    could_be::<T>(v.len(), more)?;
    v.try_reserve_exact(more).map_err(|_| NoMemory)
}

/// NoMemory when a buffer of `len + more` entries is more than this PC can
/// have at all. Windows refuses such a buffer by itself. macOS and Linux
/// promise far more than there is and kill the process once it is written
/// to, so there one larger than the PC's whole memory is refused here.
pub(crate) fn could_be<T>(len: usize, more: usize) -> Result<(), NoMemory> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let bytes = len.checked_add(more).and_then(|n| n.checked_mul(size_of::<T>().max(1)));
        // Small ones are not worth the question.
        if bytes.is_none_or(|b| b > 64 << 20 && b > physical_memory()) {
            return Err(NoMemory);
        }
    }
    let _ = (len, more);
    Ok(())
}

/// The bytes of memory in this PC (usize::MAX when the system does not say).
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn physical_memory() -> usize {
    static BYTES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BYTES.get_or_init(|| {
        extern "C" {
            fn sysconf(name: std::ffi::c_int) -> std::ffi::c_long;
        }
        // _SC_PAGESIZE and _SC_PHYS_PAGES of each system's unistd.h.
        #[cfg(target_os = "macos")]
        const NAMES: (std::ffi::c_int, std::ffi::c_int) = (29, 200);
        #[cfg(target_os = "linux")]
        const NAMES: (std::ffi::c_int, std::ffi::c_int) = (30, 85);
        // SAFETY: sysconf takes any number and answers -1 to one it does not know.
        let (page, pages) = unsafe { (sysconf(NAMES.0), sysconf(NAMES.1)) };
        if page <= 0 || pages <= 0 {
            return usize::MAX;
        }
        (page as usize).saturating_mul(pages as usize)
    })
}

/// `n` zeros, or NoMemory. A big buffer comes from the system as it is: what
/// is never written to takes no memory.
pub(crate) fn zeroed<T: Copy + From<u8>>(n: usize) -> Result<Vec<T>, NoMemory> {
    could_be::<T>(0, n)?;
    let layout = std::alloc::Layout::array::<T>(n).map_err(|_| NoMemory)?;
    if layout.size() == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: the layout is not empty; all bits zero is a value of every type
    // that a u8 can be turned into (they are numbers), and the vector takes
    // over an allocation of exactly its own layout.
    unsafe {
        let p = std::alloc::alloc_zeroed(layout) as *mut T;
        if p.is_null() { Err(NoMemory) } else { Ok(Vec::from_raw_parts(p, n, n)) }
    }
}

/// Run the body of an exported function: no panic gets past this.
pub(crate) fn guard(body: impl FnOnce() -> Result<i32, Fail>) -> i32 {
    let (code, message) = match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(code)) => return code,
        Ok(Err(fail)) => (fail.code, fail.message),
        Err(panic) => {
            let what = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            (ERR_INTERNAL, format!("internal error in dfv_core: {what}"))
        }
    };
    // The thread-local can be gone while a thread shuts down; then the code alone has to do.
    let _ = LAST_ERROR.try_with(|e| *e.borrow_mut() = message);
    code
}

/// Check a picture described by pointer, row distance and size, and give its
/// size back as usize. Refused: NULL, sizes of zero or less, rows that
/// overlap (distance smaller than a row) and sizes too big to address.
pub(crate) fn check_image(what: &str, ptr: *const u8, stride: isize, w: i64, h: i64) -> Result<(usize, usize), Fail> {
    check_pixels(what, ptr, stride, w, h, 3)
}

/// As check_image, for pixels of `bands` bytes each.
pub(crate) fn check_pixels(what: &str, ptr: *const u8, stride: isize, w: i64, h: i64, bands: i64) -> Result<(usize, usize), Fail> {
    if ptr.is_null() {
        return Err(Fail::args(format!("{what}: the pixel pointer is NULL")));
    }
    if w <= 0 || h <= 0 || w > i32::MAX as i64 || h > i32::MAX as i64 {
        return Err(Fail::args(format!("{what}: a size of {w} x {h} pixels cannot be used")));
    }
    let row = w * bands;
    if (stride as i64) < row {
        return Err(Fail::args(format!("{what}: rows are {stride} bytes apart but {row} bytes long")));
    }
    // The last byte must be addressable: (h - 1) * stride + row may not overflow.
    let reach = (h - 1).checked_mul(stride as i64).and_then(|v| v.checked_add(row));
    if reach.is_none_or(|v| v > isize::MAX as i64) {
        return Err(Fail::args(format!("{what}: {w} x {h} pixels do not fit in memory")));
    }
    Ok((w as usize, h as usize))
}

/// Version of this interface (see VERSION). A DLL without this function is
/// older than version 2.
#[cfg_attr(feature = "exports", no_mangle)]
pub extern "C" fn dfv_version() -> u32 {
    VERSION
}

/// Copy the calling thread's last error message (UTF-8, NUL-terminated,
/// cut to fit) into `buf`; returns the message's full length in bytes.
///
/// # Safety
/// `buf` must be NULL or writable for `cap` bytes.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_last_error(buf: *mut c_char, cap: usize) -> usize {
    catch_unwind(|| {
        LAST_ERROR
            .try_with(|e| {
                let e = e.borrow();
                if !buf.is_null() && cap > 0 {
                    let n = e.len().min(cap - 1);
                    std::ptr::copy_nonoverlapping(e.as_ptr(), buf as *mut u8, n);
                    *buf.add(n) = 0;
                }
                e.len()
            })
            .unwrap_or(0)
    })
    .unwrap_or(0)
}

/// The instruction set in use: 1 = plain x86-64 (SSE2), 2 = SSE4.1, 3 = AVX2.
#[cfg_attr(feature = "exports", no_mangle)]
pub extern "C" fn dfv_cpu_level() -> i32 {
    catch_unwind(|| cpu::level() as i32).unwrap_or(1)
}

/// Hold the library to `level` or less (1, 2 or 3 as above; anything else
/// lifts the limit). For tests and for ruling a fast path out; it applies to
/// calls that start afterwards. Returns the level now in use.
#[cfg_attr(feature = "exports", no_mangle)]
pub extern "C" fn dfv_set_cpu_limit(level: i32) -> i32 {
    catch_unwind(|| {
        cpu::set_limit(cpu::Level::from_i32(level).unwrap_or(cpu::Level::Avx2));
        cpu::level() as i32
    })
    .unwrap_or(1)
}

/// How many threads the shared pool has (it is started by this call if need be).
#[cfg_attr(feature = "exports", no_mangle)]
pub extern "C" fn dfv_threads() -> i32 {
    catch_unwind(|| pool::pool().current_num_threads() as i32).unwrap_or(0)
}

/// Half-size copy of an 8-bit RGB image: each output pixel is the rounded
/// mean of a 2x2 block, `(a + b + c + d + 2) >> 2`. Runs on the calling
/// thread (the app halves many bands at once from its own threads).
///
/// Returns 0, or -2 for arguments that cannot be right; nothing is written then.
///
/// # Safety
/// `src` must hold `2 * out_h` rows of `2 * out_w` pixels, `src_stride` bytes
/// apart; `dst` must have room for `out_h` rows of `out_w` pixels,
/// `dst_stride` bytes apart. The two must not overlap.
#[cfg_attr(feature = "exports", no_mangle)]
pub unsafe extern "C" fn dfv_half_rgb8(
    src: *const u8,
    src_stride: isize,
    dst: *mut u8,
    dst_stride: isize,
    out_w: i32,
    out_h: i32,
) -> i32 {
    guard(|| {
        let (w, h) = check_image("half: output", dst, dst_stride, out_w as i64, out_h as i64)?;
        check_image("half: source", src, src_stride, 2 * out_w as i64, 2 * out_h as i64)?;
        half::half_rgb8(cpu::level(), src, src_stride, dst, dst_stride, w, h);
        Ok(OK)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_refuses_impossible_arguments() {
        let src = [0u8; 12 * 2];
        let mut dst = [7u8; 6];
        let (s, d) = (src.as_ptr(), dst.as_mut_ptr());
        unsafe {
            assert_eq!(dfv_half_rgb8(s, 12, d, 6, 2, 1), OK);
            assert_eq!(dfv_half_rgb8(std::ptr::null(), 12, d, 6, 2, 1), ERR_ARGS);
            assert_eq!(dfv_half_rgb8(s, 12, std::ptr::null_mut(), 6, 2, 1), ERR_ARGS);
            assert_eq!(dfv_half_rgb8(s, 12, d, 6, 0, 1), ERR_ARGS);
            assert_eq!(dfv_half_rgb8(s, 12, d, 6, 2, -1), ERR_ARGS);
            assert_eq!(dfv_half_rgb8(s, 11, d, 6, 2, 1), ERR_ARGS); // source rows overlap
            assert_eq!(dfv_half_rgb8(s, 12, d, 5, 2, 1), ERR_ARGS); // output rows overlap
            assert_eq!(dfv_half_rgb8(s, -12, d, 6, 2, 1), ERR_ARGS);
            assert_eq!(dfv_half_rgb8(s, isize::MAX / 2, d, 6, 2, i32::MAX), ERR_ARGS); // too big to address
            assert_eq!(dfv_half_rgb8(s, 12, d, 6, i32::MAX, 1), ERR_ARGS); // twice the width overflows
        }
        let mut buf = [0 as c_char; 200];
        let n = unsafe { dfv_last_error(buf.as_mut_ptr(), buf.len()) };
        assert!(n > 10 && n < 200, "an error message was kept");
        assert_eq!(unsafe { dfv_last_error(std::ptr::null_mut(), 0) }, n);
        assert_eq!(dfv_version() >> 16, 2);
    }

    #[test]
    fn memory_that_is_not_there_is_an_error_not_an_abort() {
        assert_eq!(zeroed::<u16>(1000), Ok(vec![0u16; 1000]));
        assert_eq!(zeroed::<u8>(0), Ok(vec![]));
        // More than any PC has (and more than an allocation may be at all). (`black_box`: memory that
        // nobody looks at need not be asked for, and with `lto = "fat"` it isn't.)
        let length = |v: Vec<u8>| std::hint::black_box(v).len();
        assert_eq!(zeroed::<u8>(usize::MAX / 2).map(length), Err(NoMemory));
        assert_eq!(zeroed::<u8>(1usize << 46).map(length), Err(NoMemory));
        let mut v = vec![7u16; 10];
        assert_eq!(grow(&mut v, (isize::MAX as usize) / 2), Err(NoMemory));
        assert_eq!(v, vec![7u16; 10], "a buffer that could not grow is left as it was");
        assert_eq!(grow(&mut v, 4), Ok(()));
        assert_eq!(v.len(), 10);
        assert_eq!(grow(&mut v, 12), Ok(()));
        assert_eq!(&v[9..], &[7, 0, 0]);
    }

    /// A wrong sysconf number would answer something else entirely.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_memory_of_this_pc_is_believable() {
        let bytes = physical_memory();
        println!("{:.1} GB of memory", bytes as f64 / (1u64 << 30) as f64);
        assert!(((512 << 20)..(1usize << 46)).contains(&bytes), "{bytes}");
    }

    #[test]
    fn a_panic_becomes_an_error_code() {
        let code = guard(|| {
            if dfv_version() != 0 {
                panic!("deliberate");
            }
            Ok(OK)
        });
        assert_eq!(code, ERR_INTERNAL);
        let mut buf = [0 as c_char; 200];
        unsafe { dfv_last_error(buf.as_mut_ptr(), buf.len()) };
        let text = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
        assert!(text.contains("deliberate"), "{text}");
    }

    #[test]
    fn the_cpu_limit_holds_and_lifts() {
        let _alone = cpu::LIMIT_LOCK.write().unwrap_or_else(|e| e.into_inner());
        let best = cpu::detected() as i32;
        assert_eq!(dfv_set_cpu_limit(1), 1);
        assert_eq!(dfv_cpu_level(), 1);
        assert_eq!(dfv_set_cpu_limit(0), best);
        assert_eq!(dfv_cpu_level(), best);
    }
}
