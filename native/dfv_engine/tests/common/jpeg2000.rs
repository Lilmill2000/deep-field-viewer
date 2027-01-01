//! OpenJPEG as the tests use it: its encoder, for files of every kind, and
//! its own decoder, to hold the engine's against. Declarations of the encoder
//! from `openjpeg.h` 2.5.4 (the engine has no use for them).

#![allow(dead_code)]

use dfv_engine::clib::openjpeg::*;
use std::ffi::{c_char, c_int, c_void};
use std::mem::zeroed;
use std::ptr::null_mut;

/// `opj_poc_t`: changes of the progression, of which the tests make none.
#[repr(C)]
#[derive(Clone, Copy)]
struct Poc([u32; 37]);

/// `opj_cparameters_t`.
#[repr(C)]
struct EncoderParameters {
    tile_size_on: c_int,
    tile_x0: c_int,
    tile_y0: c_int,
    tile_w: c_int,
    tile_h: c_int,
    by_rate: c_int,
    fixed_alloc: c_int,
    by_quality: c_int,
    matrice: *mut c_int,
    comment: *mut c_char,
    /// 1 precincts, 2 SOP markers, 4 EPH markers.
    csty: c_int,
    progression: c_int,
    poc: [Poc; 32],
    numpocs: u32,
    layers: c_int,
    rates: [f32; 100],
    qualities: [f32; 100],
    resolutions: c_int,
    block_w: c_int,
    block_h: c_int,
    style: c_int,
    irreversible: c_int,
    roi_comp: c_int,
    roi_shift: c_int,
    precincts: c_int,
    precinct_w: [c_int; 33],
    precinct_h: [c_int; 33],
    infile: [c_char; 4096],
    outfile: [c_char; 4096],
    index_on: c_int,
    index: [c_char; 4096],
    x0: c_int,
    y0: c_int,
    dx: c_int,
    dy: c_int,
    decod_format: c_int,
    cod_format: c_int,
    jpwl: [c_int; 2 + 16 * 2 + 16 * 3 + 4 + 16 * 2],
    cinema: c_int,
    max_comp_size: c_int,
    cp_rsiz: c_int,
    tp_on: c_char,
    tp_flag: c_char,
    mct: c_char,
    jpip_on: c_int,
    mct_data: *mut c_void,
    max_cs_size: c_int,
    rsiz: u16,
}

/// `opj_image_cmptparm_t`.
#[repr(C)]
struct ComponentParameters {
    dx: u32,
    dy: u32,
    w: u32,
    h: u32,
    x0: u32,
    y0: u32,
    prec: u32,
    bpp: u32,
    sgnd: u32,
}

type WriteFn = unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> usize;

extern "C" {
    fn opj_create_compress(format: c_int) -> *mut c_void;
    fn opj_set_default_encoder_parameters(p: *mut EncoderParameters);
    fn opj_setup_encoder(codec: *mut c_void, p: *mut EncoderParameters, image: *mut Image) -> c_int;
    fn opj_start_compress(codec: *mut c_void, image: *mut Image, stream: *mut c_void) -> c_int;
    fn opj_encode(codec: *mut c_void, stream: *mut c_void) -> c_int;
    fn opj_end_compress(codec: *mut c_void, stream: *mut c_void) -> c_int;
    fn opj_image_create(count: u32, parameters: *mut ComponentParameters, space: c_int) -> *mut Image;
    fn opj_stream_set_write_function(stream: *mut c_void, f: Option<WriteFn>);
}

/// A component: every how many-th column and row it has, its depth and sign,
/// and its samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plane {
    pub dx: u32,
    pub dy: u32,
    pub w: usize,
    pub h: usize,
    pub bits: u32,
    pub signed: bool,
    pub data: Vec<i32>,
}

/// How a file is to be written.
#[derive(Clone, Debug)]
pub struct Spec {
    /// The picture's place on the reference grid.
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub tile: Option<(u32, u32)>,
    pub tile_from: (u32, u32),
    pub reversible: bool,
    pub mct: bool,
    pub resolutions: u32,
    pub block: (u32, u32),
    /// T.800 table A.19.
    pub style: u32,
    /// Of each layer how many times smaller than the pixels.
    pub rates: Vec<f32>,
    /// Or its signal to noise.
    pub qualities: Vec<f32>,
    pub progression: i32,
    pub precincts: Vec<(u32, u32)>,
    pub markers: bool,
    pub roi: Option<(u32, u32)>,
    /// Tile parts by resolution, layer, component or precinct.
    pub parts: Option<u8>,
    /// `OPJ_CLRSPC_*`.
    pub space: i32,
    pub alpha: Option<usize>,
    /// Boxes around the codestream.
    pub boxes: bool,
}

impl Spec {
    pub fn new(w: u32, h: u32) -> Spec {
        Spec {
            x0: 0,
            y0: 0,
            x1: w,
            y1: h,
            tile: None,
            tile_from: (0, 0),
            reversible: true,
            mct: false,
            resolutions: 6,
            block: (64, 64),
            style: 0,
            rates: vec![],
            qualities: vec![],
            progression: 0,
            precincts: vec![],
            markers: false,
            roi: None,
            parts: None,
            space: 0,
            alpha: None,
            boxes: false,
        }
    }
}

struct Memory {
    data: Vec<u8>,
    at: usize,
}

unsafe extern "C" fn write(from: *mut c_void, len: usize, user: *mut c_void) -> usize {
    let m = &mut *(user as *mut Memory);
    if m.data.len() < m.at + len {
        m.data.resize(m.at + len, 0);
    }
    std::ptr::copy_nonoverlapping(from as *const u8, m.data.as_mut_ptr().add(m.at), len);
    m.at += len;
    len
}

unsafe extern "C" fn read(to: *mut c_void, len: usize, user: *mut c_void) -> usize {
    let m = &mut *(user as *mut Memory);
    let n = len.min(m.data.len().saturating_sub(m.at));
    if n == 0 {
        return usize::MAX;
    }
    std::ptr::copy_nonoverlapping(m.data.as_ptr().add(m.at), to as *mut u8, n);
    m.at += n;
    n
}

unsafe extern "C" fn skip(by: i64, user: *mut c_void) -> i64 {
    let m = &mut *(user as *mut Memory);
    m.at = (m.at as i64 + by) as usize;
    if m.at > m.data.len() {
        m.data.resize(m.at, 0);
    }
    by
}

unsafe extern "C" fn seek(to: i64, user: *mut c_void) -> c_int {
    let m = &mut *(user as *mut Memory);
    m.at = to as usize;
    (m.at <= m.data.len()) as c_int
}

unsafe extern "C" fn say(text: *const c_char, _user: *mut c_void) {
    if std::env::var_os("DFV_TEST_OPJ").is_some() {
        eprint!("OpenJPEG: {}", std::ffi::CStr::from_ptr(text).to_string_lossy());
    }
}

unsafe fn stream(memory: &mut Memory, reads: bool) -> *mut c_void {
    let len = memory.data.len() as u64;
    let user = (memory as *mut Memory).cast();
    let stream = opj_stream_default_create(reads as c_int);
    opj_stream_set_read_function(stream, Some(read));
    opj_stream_set_write_function(stream, Some(write));
    opj_stream_set_skip_function(stream, Some(skip));
    opj_stream_set_seek_function(stream, Some(seek));
    opj_stream_set_user_data(stream, user, None);
    opj_stream_set_user_data_length(stream, len);
    stream
}

/// The file; None when OpenJPEG won't write it so.
pub fn encode(spec: &Spec, planes: &[Plane]) -> Option<Vec<u8>> {
    // SAFETY: the calls in openjpeg.h's order, with its own structs.
    unsafe {
        let mut p: Box<EncoderParameters> = Box::new(zeroed());
        opj_set_default_encoder_parameters(&mut *p);
        assert_eq!((p.resolutions, p.block_w, p.block_h, p.dx, p.dy), (6, 64, 64, 1, 1), "opj_cparameters_t");
        if let Some((w, h)) = spec.tile {
            (p.tile_size_on, p.tile_w, p.tile_h) = (1, w as c_int, h as c_int);
        }
        (p.tile_x0, p.tile_y0) = (spec.tile_from.0 as c_int, spec.tile_from.1 as c_int);
        (p.x0, p.y0) = (spec.x0 as c_int, spec.y0 as c_int);
        p.irreversible = !spec.reversible as c_int;
        p.mct = spec.mct as c_char;
        p.resolutions = spec.resolutions as c_int;
        (p.block_w, p.block_h) = (spec.block.0 as c_int, spec.block.1 as c_int);
        p.style = spec.style as c_int;
        p.progression = spec.progression;
        if !spec.qualities.is_empty() {
            p.by_quality = 1;
            p.layers = spec.qualities.len() as c_int;
            p.qualities[..spec.qualities.len()].copy_from_slice(&spec.qualities);
        } else {
            p.by_rate = 1;
            p.layers = spec.rates.len().max(1) as c_int;
            p.rates[..spec.rates.len()].copy_from_slice(&spec.rates);
        }
        p.precincts = spec.precincts.len() as c_int;
        for (i, &(w, h)) in spec.precincts.iter().enumerate() {
            (p.precinct_w[i], p.precinct_h[i]) = (w as c_int, h as c_int);
        }
        p.csty = !spec.precincts.is_empty() as c_int | if spec.markers { 6 } else { 0 };
        if let Some((comp, shift)) = spec.roi {
            (p.roi_comp, p.roi_shift) = (comp as c_int, shift as c_int);
        }
        if let Some(by) = spec.parts {
            (p.tp_on, p.tp_flag) = (1, by as c_char);
        }
        let mut comps: Vec<ComponentParameters> = planes
            .iter()
            .map(|c| ComponentParameters {
                dx: c.dx,
                dy: c.dy,
                w: c.w as u32,
                h: c.h as u32,
                x0: spec.x0,
                y0: spec.y0,
                prec: c.bits,
                bpp: 0,
                sgnd: c.signed as u32,
            })
            .collect();
        let image = opj_image_create(comps.len() as u32, comps.as_mut_ptr(), spec.space);
        assert!(!image.is_null());
        ((*image).x0, (*image).y0, (*image).x1, (*image).y1) = (spec.x0, spec.y0, spec.x1, spec.y1);
        for (i, c) in planes.iter().enumerate() {
            let to = &mut *(*image).comps.add(i);
            assert_eq!(c.data.len(), c.w * c.h);
            std::ptr::copy_nonoverlapping(c.data.as_ptr(), to.data, c.data.len());
            to.alpha = (spec.alpha == Some(i)) as u16;
        }
        let mut memory = Memory { data: vec![], at: 0 };
        let stream = stream(&mut memory, false);
        let codec = opj_create_compress(if spec.boxes { CODEC_JP2 } else { CODEC_J2K });
        opj_set_error_handler(codec, Some(say), null_mut());
        let ok = opj_setup_encoder(codec, &mut *p, image) == 1
            && opj_start_compress(codec, image, stream) == 1
            && opj_encode(codec, stream) == 1
            && opj_end_compress(codec, stream) == 1;
        opj_stream_destroy(stream);
        opj_destroy_codec(codec);
        opj_image_destroy(image);
        ok.then_some(memory.data)
    }
}

/// OpenJPEG's own decoding of a bare codestream or, with `boxes`, of a .jp2
/// (its palette and channel definitions put to use).
pub fn decode(file: &[u8], boxes: bool) -> Option<Vec<Plane>> {
    // SAFETY: as above.
    unsafe {
        let mut memory = Memory { data: file.to_vec(), at: 0 };
        let stream = stream(&mut memory, true);
        let codec = opj_create_decompress(if boxes { CODEC_JP2 } else { CODEC_J2K });
        opj_set_error_handler(codec, Some(say), null_mut());
        let mut p: Box<DecoderParameters> = Box::new(zeroed());
        opj_set_default_decoder_parameters(&mut *p);
        opj_setup_decoder(codec, &mut *p);
        let mut image = null_mut();
        let ok = opj_read_header(stream, codec, &mut image) == 1 && opj_decode(codec, stream, image) == 1;
        let planes = ok.then(|| {
            (0..(*image).numcomps as usize)
                .map(|i| {
                    let c = &*(*image).comps.add(i);
                    let (w, h) = (c.w as usize, c.h as usize);
                    let data = std::slice::from_raw_parts(c.data, w * h).to_vec();
                    Plane { dx: c.dx, dy: c.dy, w, h, bits: c.prec, signed: c.sgnd != 0, data }
                })
                .collect()
        });
        if !image.is_null() {
            opj_image_destroy(image);
        }
        opj_destroy_codec(codec);
        opj_stream_destroy(stream);
        planes
    }
}
