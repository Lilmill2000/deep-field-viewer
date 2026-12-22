//! Linux and macOS: item S2 fills this in (PHASE6_DESIGN 3 names the call
//! behind each one). Until then each answers as a system that can't do it,
//! which the engine lives with: files are read instead of mapped, and the
//! memory is not known.

use std::fs::File;
use std::io;

/// `len` bytes of `file`, mapped to be read; None when it can't be mapped
/// (it is then read). To be given back with `unmap`.
pub fn map(file: &File, len: usize) -> Option<*const u8> {
    let _ = (file, len);
    None
}

/// Give back a mapping of `map` or `scratch`.
///
/// # Safety
/// `ptr` and `len` are those of one mapping, which nothing uses any more.
pub unsafe fn unmap(ptr: *const u8, len: usize) {
    let _ = (ptr, len);
}

/// Let go of the memory under whole pages of a file's mapping: they are read
/// from the file again if asked for.
///
/// # Safety
/// The range lies inside one mapping of `map`.
pub unsafe fn drop_pages(ptr: *const u8, len: usize) {
    let _ = (ptr, len);
}

/// The size of a page of memory (16 KiB on Apple's processors).
pub fn page() -> usize {
    4096
}

/// Read into `buf` from byte `at` of `file`: how many bytes came (0 at its end).
pub fn read_at(file: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, at)
}

/// `len` zeroed bytes in a file without a name on the disk, mapped to be read
/// and written, so that they needn't stay in memory. To be given back with `unmap`.
pub fn scratch(len: usize) -> io::Result<*mut u8> {
    let _ = len;
    Err(io::ErrorKind::Unsupported.into())
}

/// The memory a program can still have, in bytes, never more than a container
/// allows; None when the system doesn't say.
pub fn memory() -> Option<u64> {
    None
}

/// Set an environment variable that a C library reads.
///
/// # Safety
/// No other thread runs yet.
pub unsafe fn set_env(name: &str, value: &str) {
    std::env::set_var(name, value);
}

/// The most memory this process has held, in bytes.
pub fn peak() -> Option<u64> {
    None
}

/// The processor time this process has used on all its threads, in seconds.
pub fn cpu() -> Option<f64> {
    None
}

/// Called once, first thing in `main`: from then on a mapped file that another
/// program cuts short gives a damaged picture, not the end of this program.
pub fn guard() {}
