//! What the macOS files share: the objects of CoreFoundation and Objective-C,
//! and how they are asked. Plain declarations and no crate: the frameworks are
//! the system's own. Every function here and in the `mac*.rs` files is in
//! macOS 11, the oldest this runs on (`native/ci/mac_window.py` looks it up).

use std::ffi::{c_char, c_void, CStr};
use std::ptr::NonNull;

/// An object of CoreFoundation's or Objective-C's; null is none.
pub type Id = *mut c_void;

/// `CGRect`: x and y grow to the right and, but in flipped layers, upwards.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CgRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFRelease(object: Id);
    fn CFStringCreateWithBytes(allocator: Id, bytes: *const u8, n: isize, encoding: u32, has_mark: u8) -> Id;
    fn CFNumberCreate(allocator: Id, kind: isize, value: *const i32) -> Id;
    fn CFDictionaryCreate(allocator: Id, keys: *const Id, values: *const Id, n: isize, keys_are: *const u8, values_are: *const u8) -> Id;
}

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Id;
    pub fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

/// An object this holds one count of, and gives back when it goes. (It is
/// not `Send`: what may go to another thread says so itself.)
pub struct Owned(NonNull<c_void>);

impl Owned {
    /// What a function with Create, Copy or new in its name gave; None: it
    /// gave nothing.
    ///
    /// # Safety
    /// `object` is null, or one count of it belongs to the caller.
    pub unsafe fn new(object: Id) -> Option<Owned> {
        NonNull::new(object).map(Owned)
    }

    pub fn id(&self) -> Id {
        self.0.as_ptr()
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: our own count, given back once; it takes Objective-C's objects too.
        unsafe { CFRelease(self.id()) }
    }
}

/// Whatever the system hands out "autoreleased" between `new` and the end is
/// freed there: a thread without an event loop has nobody else for it.
pub struct Pool(Id);

impl Pool {
    pub fn new() -> Pool {
        // SAFETY: no arguments; popped on this thread by `drop`.
        Pool(unsafe { objc_autoreleasePoolPush() })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: from `new`; those made later on this thread have gone before.
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

pub fn string(s: &str) -> Option<Owned> {
    const UTF8: u32 = 0x0800_0100;
    // SAFETY: as many bytes as are said, copied; the new string is ours.
    unsafe { Owned::new(CFStringCreateWithBytes(std::ptr::null_mut(), s.as_ptr(), s.len() as isize, UTF8, 0)) }
}

pub fn number(n: i32) -> Option<Owned> {
    const SINT32: isize = 3;
    // SAFETY: one i32, copied; the new number is ours.
    unsafe { Owned::new(CFNumberCreate(std::ptr::null_mut(), SINT32, &n)) }
}

/// A dictionary, which holds a count of its own of each key and value.
///
/// # Safety
/// Each is an object that lives.
pub unsafe fn dictionary(pairs: &[(Id, Id)]) -> Option<Owned> {
    let (keys, values): (Vec<Id>, Vec<Id>) = pairs.iter().copied().unzip();
    let (keys_are, values_are) = (&raw const kCFTypeDictionaryKeyCallBacks, &raw const kCFTypeDictionaryValueCallBacks);
    Owned::new(CFDictionaryCreate(std::ptr::null_mut(), keys.as_ptr(), values.as_ptr(), pairs.len() as isize, keys_are, values_are))
}

/// The class `name`, or null when its framework isn't loaded.
pub fn class(name: &CStr) -> Id {
    // SAFETY: a C string.
    unsafe { objc_getClass(name.as_ptr()) }
}

pub fn selector(name: &CStr) -> Id {
    // SAFETY: a C string.
    unsafe { sel_registerName(name.as_ptr()) }
}

/// `send!(object, c"a:b:" [, argument: its type]... => what comes back)`. Nothing
/// happens when the object is null, and what comes back is 0. No rectangle comes
/// back this way (an Intel Mac has another function for those).
macro_rules! send {
    ($to:expr, $selector:literal $(, $argument:expr => $kind:ty)* ; $back:ty) => {{
        use $crate::viewer::os::mac_sys::{objc_msgSend, selector, Id};
        let f: unsafe extern "C" fn(Id, Id $(, $kind)*) -> $back = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        f($to, selector($selector) $(, $argument)*)
    }};
}
pub(crate) use send;

/// `send!` for what comes back as a BOOL, whether it is YES. (On an Intel Mac a BOOL is a
/// `signed char`, which may hold more than 0 and 1; a `bool` of Rust's may not.)
macro_rules! is {
    ($to:expr, $selector:literal $(, $argument:expr => $kind:ty)*) => {
        $crate::viewer::os::mac_sys::send!($to, $selector $(, $argument => $kind)*; i8) != 0
    };
}
pub(crate) use is;

/// The rectangle a method without arguments gives; one of zeros for none.
///
/// # Safety
/// `to` is null or an object that has such a method.
pub unsafe fn rect_of(to: Id, name: &CStr) -> CgRect {
    let mut r = CgRect::default();
    if to.is_null() {
        return r;
    }
    #[cfg(target_arch = "x86_64")]
    {
        extern "C" {
            fn objc_msgSend_stret(back: *mut CgRect, to: Id, selector: Id);
        }
        objc_msgSend_stret(&mut r, to, selector(name));
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let f: unsafe extern "C" fn(Id, Id) -> CgRect = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        r = f(to, selector(name));
    }
    r
}

/// The bytes of a C string of the system's, without its end; none for null.
///
/// # Safety
/// `s` is null or a C string that lives as long as what comes back is used.
pub unsafe fn bytes<'a>(s: *const c_char) -> &'a [u8] {
    if s.is_null() {
        return &[];
    }
    CStr::from_ptr(s).to_bytes()
}
