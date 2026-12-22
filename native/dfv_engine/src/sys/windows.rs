//! Windows' side of `sys`: only what is asked for on every system under one
//! name. The rest of Windows' calls stay in the files that need them.

use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;

/// The size of a page of memory.
pub fn page() -> usize {
    4096
}

/// Read into `buf` from byte `at` of `file`: how many bytes came (0 at its end).
pub fn read_at(file: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    match file.seek_read(buf, at) {
        // Reading at or past the end of a file is an error on Windows (38).
        Err(e) if e.raw_os_error() == Some(38) => Ok(0),
        read => read,
    }
}
