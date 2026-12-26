//! dav1d 1.5.5, the AV1 decoder (AVIF, PHASE5_DESIGN 4.3). Declarations from
//! `include/dav1d/*.h`; BSD-2-Clause.

use std::ffi::{c_char, c_int, c_uint, c_void};

/// A decoder.
#[repr(C)]
pub struct Context {
    _private: [u8; 0],
}

/// `Dav1dPicAllocator`: who gives the memory a frame is decoded into. With
/// both callbacks None, dav1d's own.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PicAllocator {
    pub cookie: *mut c_void,
    pub alloc_picture: Option<unsafe extern "C" fn(pic: *mut Picture, cookie: *mut c_void) -> c_int>,
    pub release_picture: Option<unsafe extern "C" fn(pic: *mut Picture, cookie: *mut c_void)>,
}

/// `Dav1dLogger`. Unused: the library is built without its messages.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Logger {
    pub cookie: *mut c_void,
    pub callback: Option<unsafe extern "C" fn()>,
}

/// `Dav1dSettings`; fill it with `dav1d_default_settings` first.
#[repr(C)]
pub struct Settings {
    /// 0: as many as the PC has.
    pub n_threads: c_int,
    /// 1 for a single picture: no frames are held back.
    pub max_frame_delay: c_int,
    pub apply_grain: c_int,
    pub operating_point: c_int,
    pub all_layers: c_int,
    /// Largest frame in pixels; 0 has no limit.
    pub frame_size_limit: c_uint,
    pub allocator: PicAllocator,
    pub logger: Logger,
    pub strict_std_compliance: c_int,
    pub output_invisible_frames: c_int,
    pub inloop_filters: c_int,
    pub decode_frame_type: c_int,
    pub reserved: [u8; 16],
}

/// `Dav1dDataProps`.
#[repr(C)]
pub struct DataProps {
    pub timestamp: i64,
    pub duration: i64,
    pub offset: i64,
    pub size: usize,
    /// `Dav1dUserData`: a pointer and its owner.
    pub user_data: [*mut c_void; 2],
}

/// `Dav1dData`: a piece of the stream. All zero is empty.
#[repr(C)]
pub struct Data {
    pub data: *const u8,
    pub sz: usize,
    pub owner: *mut c_void,
    pub m: DataProps,
}

/// `Dav1dPictureParameters`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PictureParameters {
    pub w: c_int,
    pub h: c_int,
    /// `LAYOUT_*`.
    pub layout: c_int,
    /// Bits per sample: 8, 10 or 12.
    pub bpc: c_int,
}

pub const LAYOUT_I400: c_int = 0;
pub const LAYOUT_I420: c_int = 1;
pub const LAYOUT_I422: c_int = 2;
pub const LAYOUT_I444: c_int = 3;

/// `Dav1dPicture`: a decoded frame. All zero is empty.
#[repr(C)]
pub struct Picture {
    pub seq_hdr: *mut c_void,
    pub frame_hdr: *const FrameHeader,
    /// Y, U, V: bytes for 8 bits per sample, 16-bit words above.
    pub data: [*mut c_void; 3],
    /// Bytes from row to row: Y; U and V.
    pub stride: [isize; 2],
    pub p: PictureParameters,
    pub m: DataProps,
    pub content_light: *mut c_void,
    pub mastering_display: *mut c_void,
    pub itut_t35: *mut c_void,
    pub n_itut_t35: usize,
    pub reserved: [usize; 4],
    /// The owners of the headers and of the light, display and T.35 data.
    pub header_refs: [*mut c_void; 5],
    pub reserved_ref: [usize; 4],
    pub owner: *mut c_void,
    pub allocator_data: *mut c_void,
}

/// `Dav1dFrameHeader`, its first fields (checked on a picture in layers:
/// `avif/decode.rs`).
#[repr(C)]
pub struct FrameHeader {
    /// `Dav1dFilmGrainData`, and whether there is any.
    film_grain: [u64; 29],
    pub frame_type: c_int,
    /// As coded, and as shown.
    pub width: [c_int; 2],
    pub height: c_int,
    pub frame_offset: u8,
    pub temporal_id: u8,
    /// Which layer it is, of a picture in layers.
    pub spatial_id: u8,
}

/// `Dav1dSequenceHeader`, as far as a reader asks: what the stream says of its
/// pictures before any is decoded. (`rest` is room for what dav1d writes too.)
#[repr(C)]
pub struct SequenceHeader {
    pub profile: u8,
    /// The largest frame; a still picture's own size.
    pub max_width: c_int,
    pub max_height: c_int,
    /// `LAYOUT_*`.
    pub layout: c_int,
    /// H.273's codes; 2: not said.
    pub primaries: c_int,
    pub transfer: c_int,
    pub matrix: c_int,
    /// Where 4:2:0 chroma lies: 0 not said, 1 level with the left luma sample
    /// of its pair and midway between the rows, 2 on the first of its four.
    pub chroma_position: c_int,
    /// 0, 1 or 2: 8, 10 or 12 bits.
    pub high_depth: u8,
    pub full_range: u8,
    rest: [u8; 774],
}

impl SequenceHeader {
    /// `film_grain_present` (421 bytes in; checked on a picture that has it:
    /// `avif/decode.rs`).
    pub fn grain(&self) -> bool {
        self.rest[387] != 0
    }
}

/// `DAV1D_ERR(EAGAIN)`: more input is wanted (or, from `dav1d_send_data`, a
/// picture has to be taken first).
pub const EAGAIN: c_int = if cfg!(target_vendor = "apple") { -35 } else { -11 };

/// `DAV1D_ERR(ENOMEM)`.
pub const ENOMEM: c_int = -12;

extern "C" {
    pub fn dav1d_version() -> *const c_char;
    pub fn dav1d_default_settings(s: *mut Settings);
    /// 0 when it went well, else a negative errno, as the others here.
    pub fn dav1d_open(c_out: *mut *mut Context, s: *const Settings) -> c_int;
    pub fn dav1d_close(c_out: *mut *mut Context);
    /// Forgets the stream so far and what of it is still to come.
    pub fn dav1d_flush(c: *mut Context);
    /// Room for `sz` bytes in `data`, whose place it returns; null without memory.
    pub fn dav1d_data_create(data: *mut Data, sz: usize) -> *mut u8;
    /// `data` on the caller's own bytes; `free` is called when dav1d needs
    /// them no more, at the latest from `dav1d_close`.
    pub fn dav1d_data_wrap(
        data: *mut Data,
        buf: *const u8,
        sz: usize,
        free: Option<unsafe extern "C" fn(buf: *const u8, cookie: *mut c_void)>,
        cookie: *mut c_void,
    ) -> c_int;
    pub fn dav1d_data_unref(data: *mut Data);
    pub fn dav1d_send_data(c: *mut Context, input: *mut Data) -> c_int;
    pub fn dav1d_get_picture(c: *mut Context, out: *mut Picture) -> c_int;
    pub fn dav1d_picture_unref(p: *mut Picture);
    /// The sequence header among the first `sz` bytes of a stream.
    pub fn dav1d_parse_sequence_header(out: *mut SequenceHeader, buf: *const u8, sz: usize) -> c_int;
    fn dav1d_set_cpu_flags_mask(mask: c_uint);
    /// `third_party/shim/dav1d_shim.c`: the picture that is being decoded is given up.
    pub fn dfv_dav1d_stop(c: *mut Context);
}

/// As `clib::hold_simd`: for decoders opened afterwards. Its flags are SSE2 1,
/// SSSE3 2, SSE4.1 4, AVX2 8, AVX-512 16 (`src/x86/cpu.h`).
pub fn hold_simd(level: i32) {
    let mask = match level {
        1 => 0x1,
        2 => 0x7,
        3 => 0xf,
        _ => c_uint::MAX,
    };
    // SAFETY: sets one number.
    unsafe { dav1d_set_cpu_flags_mask(mask) }
}
