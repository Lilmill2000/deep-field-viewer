//! libjxl 0.13.0 (JPEG XL, PHASE5_DESIGN 4.4 and 5.3) with highway, brotli
//! and skcms. Declarations from `jxl/*.h`; BSD-3-Clause with a patent grant
//! (highway Apache-2.0 or BSD-3-Clause, brotli MIT, skcms BSD-3-Clause).
//!
//! **libjxl throws C++ exceptions through its C functions when memory runs
//! out** (it has no `catch`), and an exception that reaches a Rust frame ends
//! the program. So whatever can throw is bound to the guarded function of
//! `third_party/shim/jxl_shim.cc` (its name with dfv_ before it), which gives
//! the function's own error instead. A new function goes there first; the few
//! bound as they are cannot throw (`bench/tests/test_deps.py` has the list).
//! After an error a coder is only good for destroying.

use std::ffi::{c_int, c_void};

/// `JxlBasicInfo`.
#[repr(C)]
pub struct BasicInfo {
    pub have_container: c_int,
    pub xsize: u32,
    pub ysize: u32,
    pub bits_per_sample: u32,
    /// 0 for whole numbers.
    pub exponent_bits_per_sample: u32,
    pub intensity_target: f32,
    pub min_nits: f32,
    pub relative_to_max_display: c_int,
    pub linear_below: f32,
    /// 1: the pixels are in the file's own colours (always so when lossless).
    pub uses_original_profile: c_int,
    pub have_preview: c_int,
    pub have_animation: c_int,
    /// EXIF's numbers, 1 to 8.
    pub orientation: c_int,
    pub num_color_channels: u32,
    pub num_extra_channels: u32,
    /// 0 without transparency.
    pub alpha_bits: u32,
    pub alpha_exponent_bits: u32,
    pub alpha_premultiplied: c_int,
    /// Width and height.
    pub preview: [u32; 2],
    /// Ticks per second (numerator, denominator), loops, timecodes.
    pub animation: [u32; 4],
    pub intrinsic_xsize: u32,
    pub intrinsic_ysize: u32,
    pub padding: [u8; 100],
}

/// `JxlPixelFormat`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PixelFormat {
    pub num_channels: u32,
    /// `TYPE_*`.
    pub data_type: c_int,
    /// 0 for this PC's.
    pub endianness: c_int,
    /// Rows start at multiples of this; 0 or 1 for none.
    pub align: usize,
}

pub const TYPE_FLOAT: c_int = 0;
pub const TYPE_UINT8: c_int = 2;
pub const TYPE_UINT16: c_int = 3;

/// `JxlColorEncoding`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ColorEncoding {
    pub color_space: c_int,
    pub white_point: c_int,
    pub white_point_xy: [f64; 2],
    pub primaries: c_int,
    pub primaries_red_xy: [f64; 2],
    pub primaries_green_xy: [f64; 2],
    pub primaries_blue_xy: [f64; 2],
    pub transfer_function: c_int,
    pub gamma: f64,
    pub rendering_intent: c_int,
}

/// `JxlParallelRunner`: calls `init(opaque, threads)` once, and unless that
/// fails (not 0) `run(opaque, value, thread)` for every value in `start..end`,
/// on any threads, no two at once with the same `thread` (below `threads`).
/// 0 when done. Both functions are safe to call from Rust threads (the shim
/// stops their exceptions); a runner must not panic.
pub type RunInit = unsafe extern "C" fn(opaque: *mut c_void, threads: usize) -> c_int;
pub type RunFunction = unsafe extern "C" fn(opaque: *mut c_void, value: u32, thread: usize);
pub type ParallelRunner =
    unsafe extern "C" fn(user: *mut c_void, opaque: *mut c_void, init: RunInit, run: RunFunction, start: u32, end: u32) -> c_int;

/// The caller's runner and its data (`jxl_shim.cc`'s `DfvJxlRunner`).
#[repr(C)]
pub struct Runner {
    pub run: ParallelRunner,
    pub user: *mut c_void,
}

/// `JxlDecoderStatus`: results, and events to subscribe to.
pub const DEC_SUCCESS: c_int = 0;
pub const DEC_ERROR: c_int = 1;
pub const DEC_NEED_MORE_INPUT: c_int = 2;
pub const DEC_NEED_IMAGE_OUT_BUFFER: c_int = 5;
pub const DEC_BASIC_INFO: c_int = 0x40;
pub const DEC_FULL_IMAGE: c_int = 0x1000;
/// `JxlEncoderStatus`.
pub const ENC_SUCCESS: c_int = 0;
pub const ENC_NEED_MORE_OUTPUT: c_int = 2;
/// `JXL_ENC_FRAME_SETTING_EFFORT`, 1 to 10.
pub const FRAME_SETTING_EFFORT: c_int = 0;

extern "C" {
    /// major * 1000000 + minor * 1000 + patch, as the encoder's.
    pub fn JxlDecoderVersion() -> u32;
    /// Null for the library's own memory.
    #[link_name = "dfv_JxlDecoderCreate"]
    pub fn JxlDecoderCreate(memory: *const c_void) -> *mut c_void;
    pub fn JxlDecoderDestroy(dec: *mut c_void);
    /// Null for the calling thread alone. `runner` must live until the decoder is destroyed.
    #[link_name = "dfv_JxlDecoderSetParallelRunner"]
    pub fn JxlDecoderSetParallelRunner(dec: *mut c_void, runner: *const Runner) -> c_int;
    #[link_name = "dfv_JxlDecoderSubscribeEvents"]
    pub fn JxlDecoderSubscribeEvents(dec: *mut c_void, events: c_int) -> c_int;
    /// `data` stays the caller's and must live until released.
    #[link_name = "dfv_JxlDecoderSetInput"]
    pub fn JxlDecoderSetInput(dec: *mut c_void, data: *const u8, size: usize) -> c_int;
    pub fn JxlDecoderCloseInput(dec: *mut c_void);
    /// The next event subscribed to, or what is needed.
    #[link_name = "dfv_JxlDecoderProcessInput"]
    pub fn JxlDecoderProcessInput(dec: *mut c_void) -> c_int;
    #[link_name = "dfv_JxlDecoderGetBasicInfo"]
    pub fn JxlDecoderGetBasicInfo(dec: *const c_void, info: *mut BasicInfo) -> c_int;
    #[link_name = "dfv_JxlDecoderSetImageOutBuffer"]
    pub fn JxlDecoderSetImageOutBuffer(dec: *mut c_void, format: *const PixelFormat, buffer: *mut c_void, size: usize) -> c_int;

    pub fn JxlEncoderVersion() -> u32;
    #[link_name = "dfv_JxlEncoderCreate"]
    pub fn JxlEncoderCreate(memory: *const c_void) -> *mut c_void;
    pub fn JxlEncoderDestroy(enc: *mut c_void);
    /// As the decoder's.
    #[link_name = "dfv_JxlEncoderSetParallelRunner"]
    pub fn JxlEncoderSetParallelRunner(enc: *mut c_void, runner: *const Runner) -> c_int;
    pub fn JxlEncoderInitBasicInfo(info: *mut BasicInfo);
    #[link_name = "dfv_JxlEncoderSetBasicInfo"]
    pub fn JxlEncoderSetBasicInfo(enc: *mut c_void, info: *const BasicInfo) -> c_int;
    pub fn JxlColorEncodingSetToSRGB(color: *mut ColorEncoding, is_gray: c_int);
    #[link_name = "dfv_JxlEncoderSetColorEncoding"]
    pub fn JxlEncoderSetColorEncoding(enc: *mut c_void, color: *const ColorEncoding) -> c_int;
    /// The settings belong to the encoder.
    #[link_name = "dfv_JxlEncoderFrameSettingsCreate"]
    pub fn JxlEncoderFrameSettingsCreate(enc: *mut c_void, source: *const c_void) -> *mut c_void;
    #[link_name = "dfv_JxlEncoderFrameSettingsSetOption"]
    pub fn JxlEncoderFrameSettingsSetOption(settings: *mut c_void, option: c_int, value: i64) -> c_int;
    #[link_name = "dfv_JxlEncoderSetFrameLossless"]
    pub fn JxlEncoderSetFrameLossless(settings: *mut c_void, lossless: c_int) -> c_int;
    /// 1.0 looks the same as the original; larger is smaller and worse.
    #[link_name = "dfv_JxlEncoderSetFrameDistance"]
    pub fn JxlEncoderSetFrameDistance(settings: *mut c_void, distance: f32) -> c_int;
    #[link_name = "dfv_JxlEncoderAddImageFrame"]
    pub fn JxlEncoderAddImageFrame(settings: *const c_void, format: *const PixelFormat, buffer: *const c_void, size: usize) -> c_int;
    pub fn JxlEncoderCloseInput(enc: *mut c_void);
    /// Writes at `*next_out`, moving it on.
    #[link_name = "dfv_JxlEncoderProcessOutput"]
    pub fn JxlEncoderProcessOutput(enc: *mut c_void, next_out: *mut *mut u8, avail_out: *mut usize) -> c_int;

    /// How many C++ exceptions the shim has turned into errors in this process.
    pub fn dfv_jxl_caught() -> u32;
    fn dfv_hwy_hold(level: c_int);
}

/// As `clib::hold_simd`, through highway (`third_party/shim/hwy_shim.cc`):
/// all of libjxl's faster code goes by it (`build_deps.py` leaves out the one
/// part that asked the CPU itself). Not while libjxl is at work on any
/// thread: highway would choose anew in mid-picture, and what it reads is
/// written here without synchronisation.
pub fn hold_simd(level: i32) {
    // SAFETY: a plain write of highway's own state, sound because no other
    // thread uses libjxl now (the condition above): `DFV_SIM_CPU` is applied
    // once, before the first decode; otherwise only tests call this.
    unsafe { dfv_hwy_hold(level) }
}
