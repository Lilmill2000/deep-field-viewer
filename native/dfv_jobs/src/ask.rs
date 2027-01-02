//! What is asked of one picture: `convert`'s options as the command line, the
//! window and the server have them, each read by its own parser.

use std::ffi::OsString;

use dfv_engine::fit::Want;

pub use dfv_engine::meta::Remove;

use crate::service::Limits;

/// JPEG chroma subsampling (`jpeg_parallel.SUBSAMPLING`, jpeg_parallel.py:89).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subsampling {
    S444,
    S422,
    S420,
}

impl Subsampling {
    /// `(hs, vs)`, the chroma blocks' horizontal and vertical factors.
    pub fn factors(self) -> (u32, u32) {
        match self {
            Subsampling::S444 => (1, 1),
            Subsampling::S422 => (2, 1),
            Subsampling::S420 => (2, 2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Colour {
    Auto,
    Srgb,
}

/// The hidden options of §3.2 (each mirrors a monkeypatch of the Python tests).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Testing {
    pub ram: Option<u64>,
    pub bigtiff_from: Option<u64>,
    pub workers: Option<usize>,
    pub no_overlap: bool,
    pub dump_pixels: Option<OsString>,
    /// The WebP encoder gives up (PHASE5_DESIGN 5).
    pub webp_refuse: bool,
}

/// `convert`: the arguments of `export_image` (§3.1's table), and what 1.1.0
/// didn't have (PHASE6_DESIGN 5.2 and 6).
#[derive(Debug, Clone, PartialEq)]
pub struct Convert {
    pub input: OsString,
    pub output: OsString,
    /// A key of `formats::save`.
    pub format: &'static str,
    /// None: the format's default (`spec.quality or 90`).
    pub quality: Option<u32>,
    /// `quality` is the encoder's own number (`Request::own_quality`).
    pub own_quality: bool,
    pub lossless: bool,
    pub subsampling: Subsampling,
    /// None: the box's size, rounded half to even.
    pub size: Option<(u32, u32)>,
    /// In place of `size`: one to be worked out when the picture is open.
    pub fit: Option<Want>,
    /// The crop box (centre x, centre y, width, height) in source pixels;
    /// None: the whole picture.
    pub box_: Option<[f64; 4]>,
    pub angle: f64,
    /// None: the picture's own (`sane_ppi`), else 96.
    pub ppi: Option<f64>,
    pub linear: bool,
    pub colour: Colour,
    /// An sRGB picture carries the sRGB profile (`Request::tag`).
    pub tag: bool,
    /// `--depth 8`: 8 bits a channel, also where picture and format have more.
    pub eight_bits: bool,
    /// The one page to save, counted from 0 as in `How::page`. None: what the
    /// format can hold of them.
    pub page: Option<u32>,
    /// `--raw preview`: a camera RAW's own JPEG (`How::camera_preview`).
    pub raw_preview: bool,
    pub remove: Remove,
    /// What is refused of pages and frames (the server's: a single picture is seen to by
    /// `service`); None: nothing is.
    pub limits: Option<Limits>,
    pub trace: bool,
    pub testing: Testing,
}
