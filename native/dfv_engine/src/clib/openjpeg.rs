//! OpenJPEG 2.5.4 (JPEG 2000, PHASE5_DESIGN 4.9). Declarations from
//! `openjpeg.h`; BSD-2-Clause. Its SIMD is chosen when it is compiled (SSE2
//! here), so it has nothing to hold back on a small PC.

use std::ffi::{c_char, c_int, c_uint, c_void};

/// `opj_dparameters_t`; fill it with `opj_set_default_decoder_parameters`.
#[repr(C)]
pub struct DecoderParameters {
    /// Halve the picture this many times while decoding.
    pub cp_reduce: u32,
    /// Quality layers to decode; 0 for all.
    pub cp_layer: u32,
    /// From here to `jpwl_max_tiles`: for its command line, unused.
    pub infile: [c_char; 4096],
    pub outfile: [c_char; 4096],
    pub decod_format: c_int,
    pub cod_format: c_int,
    pub area: [u32; 4],
    pub m_verbose: c_int,
    pub tile_index: u32,
    pub nb_tile_to_decode: u32,
    pub jpwl_correct: c_int,
    pub jpwl_exp_comps: c_int,
    pub jpwl_max_tiles: c_int,
    pub flags: c_uint,
}

/// `opj_image_comp_t`: one channel.
#[repr(C)]
pub struct Component {
    pub dx: u32,
    pub dy: u32,
    pub w: u32,
    pub h: u32,
    pub x0: u32,
    pub y0: u32,
    /// Bits per sample.
    pub prec: u32,
    pub bpp: u32,
    /// 1 when the samples are signed.
    pub sgnd: u32,
    pub resno_decoded: u32,
    pub factor: u32,
    /// `w * h` samples.
    pub data: *mut i32,
    pub alpha: u16,
}

/// `opj_image_t`.
#[repr(C)]
pub struct Image {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub numcomps: u32,
    /// `OPJ_COLOR_SPACE`: -1 unknown, 0 not said, 1 sRGB, 2 grey, 3 YCC.
    pub color_space: c_int,
    pub comps: *mut Component,
    pub icc_profile_buf: *mut u8,
    pub icc_profile_len: u32,
}

/// `OPJ_CODEC_J2K` (a bare codestream) and `OPJ_CODEC_JP2`.
pub const CODEC_J2K: c_int = 0;
pub const CODEC_JP2: c_int = 2;

/// Fills `buffer` from the file; the count, or `usize::MAX` at its end.
pub type ReadFn = unsafe extern "C" fn(buffer: *mut c_void, len: usize, user: *mut c_void) -> usize;
/// Moves on by `len`; the count, or -1 at the end.
pub type SkipFn = unsafe extern "C" fn(len: i64, user: *mut c_void) -> i64;
/// Goes to `pos`; 1 when it could.
pub type SeekFn = unsafe extern "C" fn(pos: i64, user: *mut c_void) -> c_int;

extern "C" {
    pub fn opj_version() -> *const c_char;
    pub fn opj_stream_default_create(is_input: c_int) -> *mut c_void;
    pub fn opj_stream_destroy(stream: *mut c_void);
    pub fn opj_stream_set_read_function(stream: *mut c_void, f: Option<ReadFn>);
    pub fn opj_stream_set_skip_function(stream: *mut c_void, f: Option<SkipFn>);
    pub fn opj_stream_set_seek_function(stream: *mut c_void, f: Option<SeekFn>);
    /// `free` gets `user` when the stream is destroyed.
    pub fn opj_stream_set_user_data(stream: *mut c_void, user: *mut c_void, free: Option<unsafe extern "C" fn(*mut c_void)>);
    pub fn opj_stream_set_user_data_length(stream: *mut c_void, len: u64);
    pub fn opj_create_decompress(format: c_int) -> *mut c_void;
    pub fn opj_destroy_codec(codec: *mut c_void);
    pub fn opj_set_default_decoder_parameters(p: *mut DecoderParameters);
    /// 1 when it went well, as the others here.
    pub fn opj_setup_decoder(codec: *mut c_void, p: *mut DecoderParameters) -> c_int;
    pub fn opj_read_header(stream: *mut c_void, codec: *mut c_void, image: *mut *mut Image) -> c_int;
    pub fn opj_decode(codec: *mut c_void, stream: *mut c_void, image: *mut Image) -> c_int;
    pub fn opj_end_decompress(codec: *mut c_void, stream: *mut c_void) -> c_int;
    pub fn opj_image_destroy(image: *mut Image);
}
