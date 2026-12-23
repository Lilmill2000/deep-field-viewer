//! OpenJPEG 2.5.4 (JPEG 2000, PHASE5_DESIGN 4.9). Declarations from
//! `openjpeg.h`, and from `third_party/shim/opj_shim.c`, through which it
//! hands over the code blocks undecoded; BSD-2-Clause. Its SIMD is chosen when it is compiled (SSE2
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
    pub fn opj_stream_create(buffer: usize, is_input: c_int) -> *mut c_void;
    /// 0: what a cut or damaged file still holds is decoded.
    pub fn opj_decoder_set_strict_mode(codec: *mut c_void, strict: c_int) -> c_int;
    pub fn opj_set_error_handler(codec: *mut c_void, f: Option<SayFn>, user: *mut c_void) -> c_int;
    pub fn opj_set_warning_handler(codec: *mut c_void, f: Option<SayFn>, user: *mut c_void) -> c_int;
    pub fn opj_set_info_handler(codec: *mut c_void, f: Option<SayFn>, user: *mut c_void) -> c_int;
    pub fn opj_set_decode_area(codec: *mut c_void, image: *mut Image, x0: i32, y0: i32, x1: i32, y1: i32) -> c_int;

    pub fn dfv_opj_layout(out: *mut usize) -> usize;
    pub fn dfv_opj_drop_transforms(codec: *mut c_void);
    pub fn dfv_opj_forget_markers(codec: *mut c_void);
    pub fn dfv_opj_cut_part(codec: *mut c_void, stream: *mut c_void);
    /// `most`: bytes there are for the packets of tile `index`.
    pub fn dfv_opj_count(codec: *mut c_void, index: u32, most: u32, out: *mut Needs);
    /// 1: `out` says which tile it is, 0: there is none left, -1: an error.
    pub fn dfv_opj_next_tile(codec: *mut c_void, stream: *mut c_void, out: *mut TileCounts) -> c_int;
    /// Then its lists, which have to be there for its packets; `anew`: those
    /// of the tiles before it go first. 0: an error.
    pub fn dfv_opj_make_lists(codec: *mut c_void, index: u32, anew: c_int) -> c_int;
    pub fn dfv_opj_read_tile(codec: *mut c_void, limits: *mut Limits, out: *mut TileCounts) -> c_int;
    pub fn dfv_opj_take_tile(
        codec: *mut c_void,
        stream: *mut c_void,
        tile: *const TileCounts,
        comps: *mut TileComponent,
        bands: *mut Band,
        blocks: *mut CodeBlock,
        segments: *mut Segment,
        chunks: *mut Chunk,
        data: *mut *mut u8,
        size: *mut usize,
    ) -> c_int;
    pub fn dfv_opj_free(p: *mut c_void);
    pub fn dfv_opj_ht_create() -> *mut c_void;
    pub fn dfv_opj_ht_destroy(handle: *mut c_void);
    pub fn dfv_opj_ht_decode(
        handle: *mut c_void,
        data: *mut u8,
        len: u32,
        segments: *const Segment,
        count: u32,
        w: u32,
        h: u32,
        bitplanes: u32,
        most: u32,
        style: u32,
    ) -> *const i32;
}

/// Told of an error or a warning, a line of text.
pub type SayFn = unsafe extern "C" fn(text: *const c_char, user: *mut c_void);

/// `dfv_opj_limits`: what the walks over the packets may still do.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// No more once this isn't 0.
    pub stop: *const i32,
    /// Questions whether a code block comes in yet.
    pub blocks: u64,
    /// Runs of a code block's bytes.
    pub segments: u64,
}

/// `dfv_opj_needs`: what a tile asks of OpenJPEG.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Needs {
    /// Of its lists.
    pub bytes: f64,
    /// Each has a packet at least.
    pub precincts: f64,
    /// Of the walk from a packet to the next, at most.
    pub steps: f64,
}

/// `dfv_opj_tile`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TileCounts {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub index: u32,
    /// 0 none, 1 the usual colour transform, 2 one of the file's own.
    pub mct: u32,
    pub comps: u32,
    pub bands: u32,
    pub blocks: u32,
    pub segments: u32,
    pub chunks: u32,
}

/// `dfv_opj_comp`: a component of a tile, on its own grid.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct TileComponent {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub resolutions: u32,
    pub reversible: u32,
    pub block_style: u32,
    pub block_w: u32,
    pub block_h: u32,
    pub roi_shift: i32,
    pub level_shift: i32,
    pub bands: u32,
}

/// `dfv_opj_band`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Band {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    /// 0 LL, 1 HL, 2 LH, 3 HH.
    pub orient: u32,
    /// Exponents of the grid its code blocks lie on.
    pub block_w: u32,
    pub block_h: u32,
    pub bitplanes: i32,
    pub step: f32,
    pub blocks: u32,
}

/// `dfv_opj_block`: a code block that has data.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CodeBlock {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub bitplanes: u32,
    pub segments: u32,
    pub chunks: u32,
}

/// `dfv_opj_segment`: consecutive passes that share one run of bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Segment {
    pub len: u32,
    pub passes: u32,
}

/// `dfv_opj_chunk`: bytes of the tile's data.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Chunk {
    pub at: u32,
    pub len: u32,
}
