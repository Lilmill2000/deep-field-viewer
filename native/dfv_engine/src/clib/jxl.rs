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

/// `JxlFrameHeader`.
#[repr(C)]
pub struct FrameHeader {
    /// In ticks.
    pub duration: u32,
    pub timecode: u32,
    pub name_length: u32,
    pub is_last: c_int,
    /// `JxlLayerInfo`: a crop and a blending there never is, frames coming whole.
    pub layer: [u32; 10],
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
pub const TYPE_FLOAT16: c_int = 5;

/// `JxlBitDepth`: what range of numbers whole samples have.
#[repr(C)]
pub struct BitDepth {
    /// `BIT_DEPTH_*`.
    pub kind: c_int,
    /// For a custom depth only.
    pub bits_per_sample: u32,
    pub exponent_bits_per_sample: u32,
}

/// The numbers fill the sample type (0 to 65535).
pub const BIT_DEPTH_FROM_PIXEL_FORMAT: c_int = 0;
/// The file's own: 0 to 1023 for a 10-bit picture.
pub const BIT_DEPTH_FROM_CODESTREAM: c_int = 1;

/// `JxlExtraChannelInfo`: a channel that is not colour.
#[repr(C)]
pub struct ExtraChannelInfo {
    /// `CHANNEL_*` and others.
    pub kind: c_int,
    pub bits_per_sample: u32,
    pub exponent_bits_per_sample: u32,
    pub dim_shift: u32,
    pub name_length: u32,
    pub alpha_premultiplied: c_int,
    pub spot_color: [f32; 4],
    pub cfa_channel: u32,
}

pub const CHANNEL_ALPHA: c_int = 0;
/// CMYK's black (the colours are cyan, magenta and yellow).
pub const CHANNEL_BLACK: c_int = 4;

/// `JxlMemoryManager`: what the coders' buffers come from (small things take
/// the C++ library's own memory). `alloc` may say no (null). Any thread calls
/// them, several at once.
#[repr(C)]
pub struct MemoryManager {
    pub user: *mut c_void,
    pub alloc: unsafe extern "C" fn(user: *mut c_void, size: usize) -> *mut c_void,
    pub free: unsafe extern "C" fn(user: *mut c_void, address: *mut c_void),
}

/// `JxlColorEncoding`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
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

/// Values of [`ColorEncoding`]'s fields.
pub const SPACE_RGB: c_int = 0;
pub const SPACE_GRAY: c_int = 1;
pub const WHITE_D65: c_int = 1;
pub const PRIMARIES_SRGB: c_int = 1;
pub const TRANSFER_709: c_int = 1;
pub const TRANSFER_LINEAR: c_int = 8;
pub const TRANSFER_SRGB: c_int = 13;
pub const TRANSFER_PQ: c_int = 16;
pub const TRANSFER_DCI: c_int = 17;
pub const TRANSFER_HLG: c_int = 18;
/// By `ColorEncoding::gamma`, a power that light is brought to.
pub const TRANSFER_GAMMA: c_int = 65535;
/// `JxlColorProfileTarget`: the colours of the file, and those of the pixels
/// the decoder gives.
pub const PROFILE_ORIGINAL: c_int = 0;
pub const PROFILE_DATA: c_int = 1;

/// `JxlImageOut*Callback`: `init` once, with how many threads there will be
/// and the longest run of pixels; what it returns (never null when it went
/// well) goes to `run` with one run of one row at a time, from several
/// threads at once, and to `destroy`. None may panic.
pub type OutInit = unsafe extern "C" fn(user: *mut c_void, threads: usize, longest: usize) -> *mut c_void;
pub type OutRun = unsafe extern "C" fn(run: *mut c_void, thread: usize, x: usize, y: usize, count: usize, pixels: *const c_void);
pub type OutDestroy = unsafe extern "C" fn(run: *mut c_void);

/// `JxlChunkedFrameInputSource`: where the encoder fetches the picture, a
/// rectangle at a time: 2048 x 2048 pixels with 8 more on each side, from the
/// top down (a small picture whole). It asks on the thread that called it
/// (0.13.0, enc_frame.cc's `CopyColorChannels`), and holds a rectangle until
/// it releases it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ChunkedInput {
    pub user: *mut c_void,
    pub format: unsafe extern "C" fn(user: *mut c_void, format: *mut PixelFormat),
    /// The first pixel of the rectangle, and in `row_offset` the bytes from
    /// one of its rows to the next. Null: an error.
    pub data_at: unsafe extern "C" fn(user: *mut c_void, x: usize, y: usize, w: usize, h: usize, row_offset: *mut usize) -> *const c_void,
    pub extra_format: unsafe extern "C" fn(user: *mut c_void, index: usize, format: *mut PixelFormat),
    pub extra_data_at:
        unsafe extern "C" fn(user: *mut c_void, index: usize, x: usize, y: usize, w: usize, h: usize, row_offset: *mut usize) -> *const c_void,
    pub release: unsafe extern "C" fn(user: *mut c_void, data: *const c_void),
}

/// `JxlEncoderOutputProcessor`: where the encoder puts the file. One buffer
/// at a time; nothing before the finalised position is written again.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OutputProcessor {
    pub user: *mut c_void,
    /// A buffer at the place it writes at; `size` comes with what it would
    /// like and leaves with what it gets. Null, and 0: stop.
    pub get_buffer: unsafe extern "C" fn(user: *mut c_void, size: *mut usize) -> *mut c_void,
    pub release_buffer: unsafe extern "C" fn(user: *mut c_void, written: usize),
    pub seek: unsafe extern "C" fn(user: *mut c_void, position: u64),
    pub set_finalized_position: unsafe extern "C" fn(user: *mut c_void, position: u64),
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
pub const DEC_COLOR_ENCODING: c_int = 0x100;
/// A frame that is shown begins.
pub const DEC_FRAME: c_int = 0x400;
pub const DEC_FULL_IMAGE: c_int = 0x1000;
/// `JxlEncoderStatus`.
pub const ENC_SUCCESS: c_int = 0;
pub const ENC_NEED_MORE_OUTPUT: c_int = 2;
/// `JxlEncoderError`, from `JxlEncoderGetError`: no memory.
pub const ENC_ERR_OOM: c_int = 2;
/// `JXL_ENC_FRAME_SETTING_EFFORT`, 1 to 10.
pub const FRAME_SETTING_EFFORT: c_int = 0;
/// `JXL_ENC_FRAME_SETTING_RESAMPLING`. 1: coded in its full size however large the
/// distance; else libjxl halves it from a distance of 10 on. (An extra channel is never
/// coded finer than the colours: `JXL_ENC_FRAME_SETTING_EXTRA_CHANNEL_RESAMPLING` alone does nothing.)
pub const FRAME_SETTING_RESAMPLING: c_int = 2;
/// `JXL_ENC_FRAME_SETTING_MODULAR_PREDICTOR`.
pub const FRAME_SETTING_MODULAR_PREDICTOR: c_int = 27;
/// `JXL_ENC_FRAME_SETTING_OUTPUT_MODE`. 1: what is packed goes to the file at
/// once, and the table of its parts, which comes first, is put in at the end.
pub const FRAME_SETTING_OUTPUT_MODE: c_int = 40;

extern "C" {
    /// major * 1000000 + minor * 1000 + patch, as the encoder's.
    pub fn JxlDecoderVersion() -> u32;
    /// Null for the library's own memory; else it is copied.
    #[link_name = "dfv_JxlDecoderCreate"]
    pub fn JxlDecoderCreate(memory: *const MemoryManager) -> *mut c_void;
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
    /// At DEC_FRAME. (Cannot throw: it copies numbers.)
    pub fn JxlDecoderGetFrameHeader(dec: *const c_void, header: *mut FrameHeader) -> c_int;
    #[link_name = "dfv_JxlDecoderSetImageOutBuffer"]
    pub fn JxlDecoderSetImageOutBuffer(dec: *mut c_void, format: *const PixelFormat, buffer: *mut c_void, size: usize) -> c_int;
    /// Instead of a buffer: every pixel comes once, in runs of one row.
    #[link_name = "dfv_JxlDecoderSetMultithreadedImageOutCallback"]
    pub fn JxlDecoderSetMultithreadedImageOutCallback(
        dec: *mut c_void,
        format: *const PixelFormat,
        init: OutInit,
        run: OutRun,
        destroy: OutDestroy,
        user: *mut c_void,
    ) -> c_int;
    /// After the buffer or the callback is set.
    #[link_name = "dfv_JxlDecoderSetImageOutBitDepth"]
    pub fn JxlDecoderSetImageOutBitDepth(dec: *mut c_void, depth: *const BitDepth) -> c_int;
    /// Before the first event: colours multiplied by their alpha are divided by it.
    #[link_name = "dfv_JxlDecoderSetUnpremultiplyAlpha"]
    pub fn JxlDecoderSetUnpremultiplyAlpha(dec: *mut c_void, unpremultiply: c_int) -> c_int;
    /// As well: the picture comes as it is stored, not upright.
    #[link_name = "dfv_JxlDecoderSetKeepOrientation"]
    pub fn JxlDecoderSetKeepOrientation(dec: *mut c_void, keep: c_int) -> c_int;
    #[link_name = "dfv_JxlDecoderGetExtraChannelInfo"]
    pub fn JxlDecoderGetExtraChannelInfo(dec: *const c_void, index: usize, info: *mut ExtraChannelInfo) -> c_int;
    /// An error when the file has a raw ICC profile instead.
    #[link_name = "dfv_JxlDecoderGetColorAsEncodedProfile"]
    pub fn JxlDecoderGetColorAsEncodedProfile(dec: *const c_void, target: c_int, color: *mut ColorEncoding) -> c_int;
    #[link_name = "dfv_JxlDecoderGetICCProfileSize"]
    pub fn JxlDecoderGetICCProfileSize(dec: *const c_void, target: c_int, size: *mut usize) -> c_int;
    #[link_name = "dfv_JxlDecoderGetColorAsICCProfile"]
    pub fn JxlDecoderGetColorAsICCProfile(dec: *const c_void, target: c_int, icc: *mut u8, size: usize) -> c_int;
    /// At DEC_COLOR_ENCODING: the colours a picture stored as XYB is given in.
    #[link_name = "dfv_JxlDecoderSetPreferredColorProfile"]
    pub fn JxlDecoderSetPreferredColorProfile(dec: *mut c_void, color: *const ColorEncoding) -> c_int;
    /// DFV's own (build_deps.py): the picture a row of its groups at a time. At
    /// DEC_NEED_IMAGE_OUT_BUFFER, with the callback set. DEC_SUCCESS: every row of groups
    /// can be had now, `unit` rows of pixels each, by
    #[link_name = "dfv_JxlDecoderDfvBegin"]
    pub fn JxlDecoderDfvBegin(dec: *mut c_void, unit: *mut usize) -> c_int;
    /// this, in any order, again and again. The callback gets the rows from `border` above
    /// its first to `border` above its end; those above, only right after the row before.
    #[link_name = "dfv_JxlDecoderDfvRow"]
    pub fn JxlDecoderDfvRow(dec: *mut c_void, row: usize, border: *mut usize) -> c_int;

    pub fn JxlEncoderVersion() -> u32;
    /// As the decoder's.
    #[link_name = "dfv_JxlEncoderCreate"]
    pub fn JxlEncoderCreate(memory: *const MemoryManager) -> *mut c_void;
    pub fn JxlEncoderDestroy(enc: *mut c_void);
    /// Why the last call failed (`ENC_ERR_OOM` or others).
    pub fn JxlEncoderGetError(enc: *mut c_void) -> c_int;
    /// cjxl's quality as a distance. (For the tests: `export/jxl.rs` reckons it itself.)
    pub fn JxlEncoderDistanceFromQuality(quality: f32) -> f32;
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
    /// Before a frame: the file goes there, not through `JxlEncoderProcessOutput`.
    #[link_name = "dfv_JxlEncoderSetOutputProcessor"]
    pub fn JxlEncoderSetOutputProcessor(enc: *mut c_void, output: OutputProcessor) -> c_int;
    /// With an output processor this encodes and writes the frame, and the
    /// file's end when it is the `last`.
    #[link_name = "dfv_JxlEncoderAddChunkedFrame"]
    pub fn JxlEncoderAddChunkedFrame(settings: *const c_void, last: c_int, input: ChunkedInput) -> c_int;
    /// Writes at `*next_out`, moving it on.
    #[link_name = "dfv_JxlEncoderProcessOutput"]
    pub fn JxlEncoderProcessOutput(enc: *mut c_void, next_out: *mut *mut u8, avail_out: *mut usize) -> c_int;

    /// Whom the shim's `operator new` asks before it takes `size` more bytes.
    pub fn dfv_jxl_set_room(room: extern "C" fn(size: usize) -> bool);
    /// Takes what a throw needs on this thread (some stack, the C++ runtime's
    /// record of it), so that one without memory can still be caught.
    pub fn dfv_jxl_ready();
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
