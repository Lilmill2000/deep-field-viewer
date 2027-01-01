//! For tests: bytes with memory that nobody may touch right before or after them, so that a
//! loop that reads or writes past its rows ends the test program. (Also the tests of the
//! vendored zune-jpeg.)

/// Bytes at the very end of what may be read and written.
pub struct Guarded {
    map: *mut u8,
    from: usize,
    len: usize,
}

/// As large as a page is anywhere (64 KB on some Arm machines).
const PAGE: usize = 1 << 16;

#[cfg(windows)]
mod os {
    use core::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn VirtualAlloc(at: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
        fn VirtualFree(at: *mut c_void, size: usize, kind: u32) -> i32;
    }
    /// `size` bytes, those from `a` to `b` (whole pages) to be used.
    pub unsafe fn map(size: usize, a: usize, b: usize) -> *mut u8 {
        let map: *mut u8 = VirtualAlloc(core::ptr::null_mut(), size, 0x2000, 1).cast(); // MEM_RESERVE, PAGE_NOACCESS
        assert!(!map.is_null() && !VirtualAlloc(map.add(a).cast(), b - a, 0x1000, 4).is_null()); // MEM_COMMIT, PAGE_READWRITE
        map
    }
    pub unsafe fn unmap(map: *mut u8, _size: usize) {
        VirtualFree(map.cast(), 0, 0x8000); // MEM_RELEASE
    }
}

#[cfg(unix)]
mod os {
    use core::ffi::c_void;

    extern "C" {
        fn mmap(at: *mut c_void, size: usize, protect: i32, flags: i32, file: i32, offset: i64) -> *mut c_void;
        fn mprotect(at: *mut c_void, size: usize, protect: i32) -> i32;
        fn munmap(at: *mut c_void, size: usize) -> i32;
    }
    pub unsafe fn map(size: usize, a: usize, b: usize) -> *mut u8 {
        // PROT_NONE and MAP_PRIVATE, then PROT_READ and PROT_WRITE
        let anonymous = if cfg!(target_os = "macos") { 0x1000 } else { 0x20 };
        let map: *mut u8 = mmap(core::ptr::null_mut(), size, 0, 2 | anonymous, -1, 0).cast();
        assert!(map as isize != -1 && mprotect(map.add(a).cast(), b - a, 3) == 0);
        map
    }
    pub unsafe fn unmap(map: *mut u8, size: usize) {
        munmap(map.cast(), size);
    }
}

impl Guarded {
    /// `len` zeros, the last of them (`end`), or else the first, next to forbidden memory.
    pub fn new(len: usize, end: bool) -> Guarded {
        let room = len.div_ceil(PAGE).max(1) * PAGE;
        // SAFETY: new memory.
        let map = unsafe { os::map(room + 2 * PAGE, PAGE, PAGE + room) };
        Guarded { map, from: PAGE + if end { room - len } else { 0 }, len }
    }

    pub fn of(bytes: &[u8], end: bool) -> Guarded {
        let mut g = Guarded::new(bytes.len(), end);
        g.copy_from_slice(bytes);
        g
    }
}

impl core::ops::Deref for Guarded {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        // SAFETY: `new` mapped them.
        unsafe { core::slice::from_raw_parts(self.map.add(self.from), self.len) }
    }
}

impl core::ops::DerefMut for Guarded {
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above.
        unsafe { core::slice::from_raw_parts_mut(self.map.add(self.from), self.len) }
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        // SAFETY: nothing refers to it any more.
        unsafe { os::unmap(self.map, self.len.div_ceil(PAGE).max(1) * PAGE + 2 * PAGE) }
    }
}
