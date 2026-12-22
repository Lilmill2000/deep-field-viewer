//! liblzma 5.8.5 (XZ Utils), its decoders only (LZMA in TIFF, PHASE5_DESIGN
//! 4.8). Declarations from `lzma/*.h`; 0BSD. Nothing in it is chosen at run
//! time that a small PC has to hold back.

use std::ffi::{c_char, c_int, c_void};

/// `LZMA_OK` and `LZMA_BUF_ERROR` (the output is full or the input ends early).
pub const OK: c_int = 0;
pub const BUF_ERROR: c_int = 10;

extern "C" {
    pub fn lzma_version_string() -> *const c_char;
    /// Decodes one whole .xz stream; `*memlimit` in bytes, `u64::MAX` for
    /// none. The positions say how far it got when it returns `OK`.
    pub fn lzma_stream_buffer_decode(
        memlimit: *mut u64,
        flags: u32,
        allocator: *const c_void,
        input: *const u8,
        in_pos: *mut usize,
        in_size: usize,
        out: *mut u8,
        out_pos: *mut usize,
        out_size: usize,
    ) -> c_int;
}
