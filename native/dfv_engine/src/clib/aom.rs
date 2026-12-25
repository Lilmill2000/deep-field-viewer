//! libaom 3.15.3, its AV1 encoder only (AVIF export, PHASE5_DESIGN 5.2).
//! Declarations from `aom/aom_codec.h`, `aom_encoder.h`, `aom_image.h` and
//! `aomcx.h`; BSD-2-Clause with the AOM patent licence.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

/// `aom_codec_ctx_t`: an encoder. All zero before `aom_codec_enc_init_ver`.
#[repr(C)]
pub struct Codec {
    pub name: *const c_char,
    pub iface: *const c_void,
    pub err: c_int,
    pub err_detail: *const c_char,
    pub init_flags: c_long,
    pub config: *const c_void,
    pub private: *mut c_void,
}

/// `aom_codec_enc_cfg_t`; fill it with `aom_codec_enc_config_default` first.
#[repr(C)]
pub struct EncoderConfig {
    pub g_usage: c_uint,
    pub g_threads: c_uint,
    /// 0 main (4:2:0), 1 high (4:4:4), 2 professional (4:2:2, 12 bits).
    pub g_profile: c_uint,
    pub g_w: c_uint,
    pub g_h: c_uint,
    /// Frames to encode; 1 writes a still picture's headers.
    pub g_limit: c_uint,
    pub g_forced_max_frame_width: c_uint,
    pub g_forced_max_frame_height: c_uint,
    pub g_bit_depth: c_uint,
    pub g_input_bit_depth: c_uint,
    /// Numerator and denominator.
    pub g_timebase: [c_int; 2],
    pub g_error_resilient: c_uint,
    pub g_pass: c_int,
    pub g_lag_in_frames: c_uint,
    pub rc_dropframe_thresh: c_uint,
    pub rc_resize_mode: c_uint,
    pub rc_resize_denominator: c_uint,
    pub rc_resize_kf_denominator: c_uint,
    pub rc_superres_mode: c_int,
    pub rc_superres_denominator: c_uint,
    pub rc_superres_kf_denominator: c_uint,
    pub rc_superres_qthresh: c_uint,
    pub rc_superres_kf_qthresh: c_uint,
    /// `RC_Q` for a picture of a given quality.
    pub rc_end_usage: c_int,
    pub rc_twopass_stats_in: FixedBuf,
    pub rc_firstpass_mb_stats_in: FixedBuf,
    pub rc_target_bitrate: c_uint,
    pub rc_min_quantizer: c_uint,
    pub rc_max_quantizer: c_uint,
    pub rc_undershoot_pct: c_uint,
    pub rc_overshoot_pct: c_uint,
    pub rc_buf_sz: c_uint,
    pub rc_buf_initial_sz: c_uint,
    pub rc_buf_optimal_sz: c_uint,
    pub rc_2pass_vbr_bias_pct: c_uint,
    pub rc_2pass_vbr_minsection_pct: c_uint,
    pub rc_2pass_vbr_maxsection_pct: c_uint,
    pub fwd_kf_enabled: c_int,
    pub kf_mode: c_int,
    pub kf_min_dist: c_uint,
    pub kf_max_dist: c_uint,
    pub sframe_dist: c_uint,
    pub sframe_mode: c_uint,
    pub large_scale_tile: c_uint,
    pub monochrome: c_uint,
    pub full_still_picture_hdr: c_uint,
    pub save_as_annexb: c_uint,
    pub tile_width_count: c_int,
    pub tile_height_count: c_int,
    pub tile_widths: [c_int; 64],
    pub tile_heights: [c_int; 64],
    pub use_fixed_qp_offsets: c_uint,
    pub fixed_qp_offsets: [c_int; 5],
    /// `cfg_options_t`, for the encoder's own use: only its size matters.
    pub encoder_cfg: [c_uint; ENCODER_CFG],
}

/// How many 32-bit numbers `cfg_options_t` holds.
pub const ENCODER_CFG: usize = 34;

/// `aom_fixed_buf_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FixedBuf {
    pub buf: *mut c_void,
    pub sz: usize,
}

/// `aom_image_t`; made by `aom_img_alloc` or `aom_img_wrap`.
#[repr(C)]
pub struct Image {
    pub fmt: c_int,
    pub cp: c_int,
    pub tc: c_int,
    pub mc: c_int,
    pub monochrome: c_int,
    pub csp: c_int,
    pub range: c_int,
    pub w: c_uint,
    pub h: c_uint,
    pub bit_depth: c_uint,
    pub d_w: c_uint,
    pub d_h: c_uint,
    pub r_w: c_uint,
    pub r_h: c_uint,
    pub x_chroma_shift: c_uint,
    pub y_chroma_shift: c_uint,
    /// Y, U, V.
    pub planes: [*mut u8; 3],
    pub stride: [c_int; 3],
    pub sz: usize,
    pub bps: c_int,
    pub temporal_id: c_int,
    pub spatial_id: c_int,
    pub user_priv: *mut c_void,
    pub img_data: *mut u8,
    pub img_data_owner: c_int,
    pub self_allocd: c_int,
    pub metadata: *mut c_void,
    pub fb_priv: *mut c_void,
}

/// `aom_codec_cx_pkt_t`, as far as an encoded frame goes (`kind` 0).
#[repr(C)]
pub struct Packet {
    pub kind: c_int,
    pub frame: FixedBuf,
    pub pts: i64,
    pub duration: c_ulong,
    pub flags: c_uint,
    pub partition_id: c_int,
    pub vis_frame_size: usize,
    /// The union's largest member is bigger than a frame.
    _rest: [u64; 14],
}

/// `AOM_CODEC_CX_FRAME_PKT`.
pub const PACKET_FRAME: c_int = 0;
/// `AOM_IMG_FMT_I420` and `AOM_IMG_FMT_I444`; with `HIGH_BIT_DEPTH`, 16-bit samples.
pub const FMT_I420: c_int = 0x102;
pub const FMT_I444: c_int = 0x106;
pub const HIGH_BIT_DEPTH: c_int = 0x800;
/// `AOM_CODEC_USE_HIGHBITDEPTH`: an encoder of more than 8 bits.
pub const USE_HIGH_BIT_DEPTH: c_long = 0x40000;
/// `aom_rc_mode`: constant quality.
pub const RC_Q: c_int = 3;
/// `AOM_USAGE_*`.
pub const USAGE_GOOD_QUALITY: c_uint = 0;
pub const USAGE_ALL_INTRA: c_uint = 2;
/// `aome_enc_control_id`: the speed (0 slowest), and the quality of `RC_Q` (0 to 63).
pub const SET_CPUUSED: c_int = 13;
pub const SET_CQ_LEVEL: c_int = 25;
/// `AV1E_SET_LOSSLESS` and others of `aomcx.h`.
pub const SET_LOSSLESS: c_int = 31;
pub const SET_ROW_MT: c_int = 32;
/// Powers of two.
pub const SET_TILE_COLUMNS: c_int = 33;
pub const SET_TILE_ROWS: c_int = 34;
pub const SET_COLOR_PRIMARIES: c_int = 45;
pub const SET_TRANSFER_CHARACTERISTICS: c_int = 46;
pub const SET_MATRIX_COEFFICIENTS: c_int = 47;
pub const SET_CHROMA_SAMPLE_POSITION: c_int = 48;
/// 1: all of 0 to 255.
pub const SET_COLOR_RANGE: c_int = 52;
pub const SET_ENABLE_INTRABC: c_int = 105;
pub const SET_SKIP_POSTPROC_FILTERING: c_int = 157;
/// 0: the samples of a 10-bit picture aren't looked at before it is encoded.
pub const SET_VALIDATE_HBD_INPUT: c_int = 175;
/// `AOME_SET_TUNING` and two of its values.
pub const SET_TUNING: c_int = 24;
pub const TUNE_SSIM: c_int = 1;
pub const TUNE_IQ: c_int = 10;
/// `AOM_CODEC_ERROR` and `AOM_CODEC_MEM_ERROR`.
pub const ERROR: c_int = 1;
pub const ERROR_MEMORY: c_int = 2;
/// `AOM_ENCODER_ABI_VERSION`: an encoder built from other headers refuses.
pub const ENCODER_ABI: c_int = 29;

extern "C" {
    pub fn aom_codec_version_str() -> *const c_char;
    pub fn aom_codec_av1_cx() -> *const c_void;
    /// 0 (`AOM_CODEC_OK`) when it went well, as the others here.
    pub fn aom_codec_enc_config_default(iface: *const c_void, cfg: *mut EncoderConfig, usage: c_uint) -> c_int;
    pub fn aom_codec_enc_init_ver(ctx: *mut Codec, iface: *const c_void, cfg: *const EncoderConfig, flags: c_long, ver: c_int) -> c_int;
    /// What `id` takes varies; every setting used here takes one int.
    pub fn aom_codec_control(ctx: *mut Codec, id: c_int, ...) -> c_int;
    /// A null `img` ends the stream.
    pub fn aom_codec_encode(ctx: *mut Codec, img: *const Image, pts: i64, duration: c_ulong, flags: c_long) -> c_int;
    /// The next packet, null when there is none; valid until the next call.
    pub fn aom_codec_get_cx_data(ctx: *mut Codec, iter: *mut *const c_void) -> *const Packet;
    pub fn aom_codec_destroy(ctx: *mut Codec) -> c_int;
    pub fn aom_img_alloc(img: *mut Image, fmt: c_int, d_w: c_uint, d_h: c_uint, align: c_uint) -> *mut Image;
    pub fn aom_img_free(img: *mut Image);
    pub fn aom_codec_err_to_string(err: c_int) -> *const c_char;
    /// Before any encoder: how its workers run. 0 when it won't.
    pub fn aom_set_worker_interface(interface: *const WorkerInterface) -> c_int;
}

/// `AVxWorker` (`aom_util/aom_thread.h`).
#[repr(C)]
pub struct Worker {
    pub own: *mut c_void,
    /// 0 without a thread, 1 waiting, 2 at work.
    pub status: c_int,
    pub name: *const c_char,
    /// 0 when it failed.
    pub hook: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub data: [*mut c_void; 2],
    pub error: c_int,
}

/// `AVxWorkerInterface`.
#[repr(C)]
pub struct WorkerInterface {
    pub init: unsafe extern "C" fn(*mut Worker),
    pub reset: unsafe extern "C" fn(*mut Worker) -> c_int,
    pub sync: unsafe extern "C" fn(*mut Worker) -> c_int,
    pub launch: unsafe extern "C" fn(*mut Worker),
    pub execute: unsafe extern "C" fn(*mut Worker),
    pub end: unsafe extern "C" fn(*mut Worker),
}

pub type Spread = unsafe extern "C" fn(unsafe extern "C" fn(*mut c_void, c_int), *mut c_void, c_int);
pub type Take = unsafe extern "C" fn(*const *mut u8, *const c_int, c_int, c_int, c_int, c_int) -> c_int;

// `third_party/shim/aom_shim.c`, which says what each does, and `mem.c`.
extern "C" {
    pub fn dfv_aom_hooks(spread: Spread, take: Take, counts: unsafe extern "C" fn(*mut i64) -> c_int, row: extern "C" fn(c_int, c_int));
    pub fn dfv_aom_count(y: *const u8, stride: isize, width: c_int, row: c_int, lossless: c_int, counts: *mut i64);
    pub fn dfv_aom_set_room(room: Option<extern "C" fn(usize) -> bool>);
    pub fn dfv_aom_set_keeper(keeps: Option<extern "C" fn(*mut c_void) -> bool>);
    pub fn dfv_aom_let_go(p: *mut c_void);
    pub fn dfv_aom_short_of() -> c_uint;
}

/// Whether the engine itself set the variable: a value the user gave is not
/// removed when the hold is lifted.
static HELD: AtomicBool = AtomicBool::new(false);

/// As `clib::hold_simd`, but only before the process's first encoder: libaom
/// chooses its code once, asking the C runtime for `AOM_SIMD_CAPS_MASK`
/// (`aom_ports/x86.h`). Its bits are MMX 1, SSE 2, SSE2 4, SSE3 8, SSSE3 0x10, SSE4.1 0x20, AVX 0x40,
/// AVX2 0x80, SSE4.2 0x100, AVX-512 0x200.
pub fn hold_simd(level: i32) {
    let mask = match level {
        1 => c"0x7",
        2 => c"0x13f",
        3 => c"0x1ff",
        _ if HELD.swap(false, Ordering::SeqCst) => c"",
        _ => return,
    };
    if !mask.is_empty() {
        HELD.store(true, Ordering::SeqCst);
    }
    super::set_c_env(c"AOM_SIMD_CAPS_MASK", mask);
}
