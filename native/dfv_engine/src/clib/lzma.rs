//! liblzma 5.8.5 (XZ Utils), its decoders only (LZMA in TIFF, PHASE5_DESIGN
//! 4.8). Declarations from `lzma/*.h`; 0BSD. Nothing in it is chosen at run
//! time that a small PC has to hold back.

use std::ffi::{c_char, c_int, c_void};

/// `LZMA_OK`; `LZMA_STREAM_END`; `LZMA_MEM_ERROR`; `LZMA_MEMLIMIT_ERROR`
/// (`*memlimit` then says what it takes); `LZMA_BUF_ERROR` (the output is
/// full, or the input at its end).
pub const OK: c_int = 0;
pub const STREAM_END: c_int = 1;
pub const MEM_ERROR: c_int = 5;
pub const MEMLIMIT_ERROR: c_int = 6;
pub const BUF_ERROR: c_int = 10;

/// `lzma_stream`, all zero before its first use.
#[repr(C)]
pub struct Stream {
    pub next_in: *const u8,
    pub avail_in: usize,
    pub total_in: u64,
    pub next_out: *mut u8,
    pub avail_out: usize,
    pub total_out: u64,
    pub allocator: *const c_void,
    pub internal: *mut c_void,
    pub reserved_ptr: [*mut c_void; 4],
    pub seek_pos: u64,
    pub reserved_int: [u64; 3],
    pub reserved_enum: [c_int; 2],
}
const _: () = assert!(size_of::<Stream>() == 136);

/// `LZMA_FINISH`: all the input is there.
pub const FINISH: c_int = 3;

extern "C" {
    pub fn lzma_version_string() -> *const c_char;
    pub fn lzma_stream_decoder(stream: *mut Stream, memlimit: u64, flags: u32) -> c_int;
    pub fn lzma_code(stream: *mut Stream, action: c_int) -> c_int;
    pub fn lzma_end(stream: *mut Stream);
    /// What the decoder needs, after `MEMLIMIT_ERROR`.
    pub fn lzma_memusage(stream: *const Stream) -> u64;
    /// Then it goes on where it stopped.
    pub fn lzma_memlimit_set(stream: *mut Stream, memlimit: u64) -> c_int;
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
