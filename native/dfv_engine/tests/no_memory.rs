//! P6-W5: running out of memory never ends the program. One request for memory
//! after the other is refused inside the opening, the loading and the saving of a
//! picture of every kind, as a system refuses it that has no more; and from one of
//! them on every request. Each time the picture or the file is right, or there are
//! words for it and no `.part`, and never the end of the program.
//!
//! What ends the program would end the test, so all of it runs in child processes;
//! the next one goes on after the request that ended one.
//! (`tests_native/test_low_memory_all.py` has the program itself under real limits.)
//!
//! For more than a test needs:
//! - `DFV_NO_MEMORY_RUNS=300`: so many refusals for each case and way of refusing;
//! - `DFV_NO_MEMORY_ONLY=png`: only the cases with that in their name;
//! - `DFV_NO_MEMORY_FOLDER=X:\\big`: the pictures of a folder, and what is saved from
//!   some of them, instead of the fixtures; the large requests only;
//! - `DFV_NO_MEMORY_RAM=200`: so many MB are told to be free, and what doesn't fit is
//!   made a few rows at a time (`big`);
//! - `DFV_NO_MEMORY_AGAIN=1000`: each refusal so many times, for a wait that comes once in
//!   thousands (P6-H1); with `DFV_NO_MEMORY_REQUEST=116` (or `100..120`) only of these
//!   requests, `DFV_NO_MEMORY_WAY=3` only in that way of `WAYS`, and `DFV_NO_MEMORY_DISTURB=1`
//!   while threads of the process, its codecs' among them, are held up at random (Windows);
//!   `DFV_NO_MEMORY_LIMIT=4000`: the child is never to have more than so many MB (Windows);
//! - `DFV_NO_MEMORY_TRACE=1`: who made the request that ended a child (built with
//!   `CARGO_PROFILE_RELEASE_STRIP=none CARGO_PROFILE_RELEASE_DEBUG=line-tables-only`).
//!
//! What takes too long says by itself where every thread stands (`common/stands.rs`).

use std::alloc::{GlobalAlloc, Layout};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dfv_engine::export::{self, extra, formats, Lost, Refusal, Request};
use dfv_engine::rich::Samples;
use dfv_engine::sys::{alloc::Alloc, spare};
use dfv_engine::{anim, identify, plain_words, Budget, Doing, Error, ErrorKind, Frame, Store};

#[allow(dead_code)]
#[path = "common/by_rows.rs"]
mod by_rows;
#[allow(dead_code)]
#[path = "common/drawings.rs"]
mod drawings;
#[path = "common/pictures.rs"]
mod pictures;
#[path = "common/raws.rs"]
mod raws;
#[path = "common/stands.rs"]
mod stands;
#[path = "common/tiles.rs"]
mod tiles;

/// The program's allocator, on a system that says no when it is told to.
struct Refusing;

#[global_allocator]
static ALLOC: Refusing = Refusing;

const NONE: usize = usize::MAX;
/// The request that is refused, by its number among those of `OVER` bytes and more.
static AT: AtomicUsize = AtomicUsize::new(NONE);
/// And all that come after it.
static ON: AtomicBool = AtomicBool::new(false);
static OVER: AtomicUsize = AtomicUsize::new(0);
static SEEN: AtomicUsize = AtomicUsize::new(0);
static TRACE: AtomicBool = AtomicBool::new(false);

fn refused(size: usize) -> bool {
    let at = AT.load(Relaxed);
    if at == NONE || size < OVER.load(Relaxed) {
        return false;
    }
    let n = SEEN.fetch_add(1, Relaxed);
    if n == at && TRACE.load(Relaxed) {
        AT.store(NONE, Relaxed);
        eprintln!("request {n}, {size} bytes, is refused:\n{}", std::backtrace::Backtrace::force_capture());
        AT.store(at, Relaxed);
    }
    n == at || (n > at && ON.load(Relaxed))
}

/// What a request gets that was refused. With `ON` a large one stays refused, however often it is
/// asked for: the system would say yes the second time.
fn answer(l: Layout) -> *mut u8 {
    let large = match OVER.load(Relaxed) {
        0 => spare::LARGEST,
        over => over.min(spare::LARGEST),
    };
    if l.size() > large && ON.load(Relaxed) {
        return spare::refused(&std::ptr::null_mut);
    }
    spare::instead(l)
}

// SAFETY: `Alloc`'s and `spare`'s own answers, each given back to `Alloc`, which
// knows the blocks of both.
unsafe impl GlobalAlloc for Refusing {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if refused(l.size()) { answer(l) } else { Alloc.alloc(l) }
    }

    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if !refused(l.size()) {
            return Alloc.alloc_zeroed(l);
        }
        let p = answer(l);
        if !p.is_null() {
            p.write_bytes(0, l.size());
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        Alloc.dealloc(p, l)
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        if size <= l.size() || !refused(size) {
            return Alloc.realloc(p, l, size);
        }
        let to = answer(Layout::from_size_align_unchecked(size, l.align()));
        if !to.is_null() {
            to.copy_from_nonoverlapping(p, l.size());
            Alloc.dealloc(p, l);
        }
        to
    }
}

// -- What is tried ------------------------------------------------------------------

struct Case {
    name: String,
    file: PathBuf,
    /// None: it is opened and loaded only.
    save: Option<Request>,
    /// Loaded, and a piece of it saved and kept as the preview of an export does.
    piece: bool,
    /// Its frames are played; or with `save`, all of its frames or pages are saved.
    film: bool,
    /// What the readers are told that there is: with little, a picture is held smaller and
    /// read by rows (`big`).
    ram: u64,
    /// It is to be held smaller, as `ram` is too little for it.
    reduced: bool,
    /// Of the refusals one in so many: it is loaded in seconds, not in a tenth of one.
    fewer: usize,
    /// Which of `WAYS`: the first three, unless said.
    ways: std::ops::Range<usize>,
}

impl Case {
    fn new(name: String, file: PathBuf, save: Option<Request>) -> Case {
        Case { name, file, save, piece: false, film: false, ram: RAM, reduced: false, fewer: 1, ways: 0..3 }
    }
}

/// Pictures of every kind and for every reader.
const KINDS: &[&str] = &[
    "dfv_big.jpg", "dfv_420.jpg", "dri_turn6.jpg", "jpeg_progressive.jpg", "jpeg_scans_420.jpg", "jpeg_12bit.jpg", "jpeg_arith.jpg",
    "jpeg_cmyk_press.jpg", "jpeg_lossless.jpg", "jpeg_adobe_icc.jpg", "jpeg_turn8.jpg", "png_rgb8.png", "png_rgb16.png", "png_palette4.png",
    "png_adam7.png", "png_dfv_slabs.png", "colour_p3.png", "apng_rgb.apng", "webp_lossy.webp", "webp_lossless.webp",
    "webp_lossy_alpha.webp", "moving_lossy.webp", "avif_420.avif", "avif_grid.avif", "avif_alpha.avif", "avif_turn6.avif", "jxl_lossy.jxl",
    "jxl_lossless_groups.jxl", "jxl_lossless_la16.jxl", "jxl_from_jpeg.jxl", "jp2_rgb.jp2", "jp2_tiles.jp2", "jp2_ht_rgb.j2c",
    "jp2_lossy_rgb.jp2", "jp2_palette.jp2", "jp2_own_lab16.jp2", "jxr_uint8_rgb.jxr", "jxr_float16_rgba.jxr", "jxr_cmyk8.jxr",
    "jxr_uint16_rgba.jxr", "jxr_float32_rgb.jxr", "jxr_uint8_rgb_lossy.jxr", "jxr_nch6_uint16.jxr", "bmp_rgb24.bmp", "bmp_rle8.bmp",
    "bmp_embedded_png.bmp", "bmp_embedded_jpeg.bmp", "gif_photo.gif", "gif_animated.gif", "dds_bc7.dds", "dds_dxt5.dds", "dds_rgb24.dds",
    "exr_comp_piz.exr", "exr_comp_zip.exr", "exr_comp_dwaa.exr", "exr_comp_b44.exr", "exr_half_rgb.exr", "exr_tiled.exr",
    "fits_f32_nan.fits", "fits_rice_i16.fits", "fits_gzip2_quant.fits", "fits_u8_cube.fits", "ico_png.ico", "ico_sizes.ico",
    "cur_24bit.cur", "pam_rgba.pam", "pcx_palette.pcx", "pfm_rgb_le.pfm", "pnm_p3_big.ppm", "pnm_p6.ppm", "psd_rgb8_rle.psd",
    "psd_cmyk8.psd", "psd_lab8.psd", "psd_zip.psd", "psd_psb.psb", "qoi_rgba.qoi", "rgbe_rle.hdr", "tga_rgb_rle.tga",
    "tif_strip_none_p1.tif", "tif_strip_lzw_p2.tif", "tif_strip_deflate_p2.tif", "tif_strip_packbits_p1.tif", "tif_tile_lzw_p2.tif",
    "tif_zstd_strips.tif", "tif_lzma_strips.tif", "tif_jpeg_ycbcr.tif", "tif_jpeg_rgb_plain_tile.tif", "tif_cmyk_press_lzw.tif",
    "tif_planar16_tile_zlib.tif", "tif_palette_lzw.tif", "tif_linear_f32_counts_lzwtile.tif", "tif_bits12_raw.tif", "tif_turn6.tif",
    "tif_ojpeg_rgb.tif", "tif_old_lzw.tif", "tif_bilevel_packbits.tif", "colour_lab.tif", "colour_prophoto.tif", "wic_raw_rgb.dng",
    "wic_raw_rgb16.dng", "old_blp.blp", "old_dcx.dcx", "old_icns.icns", "old_im.im", "jls_rgb.jls", "old_msp.msp", "jls_named.jpg",
    "old_pcd.pcd", "old_ras.ras", "old_sgi.sgi", "old_xbm.xbm", "old_xpm.xpm", "old_sgi.bw", "pages/lab8_16_tiles.tif",
    "pages/lab8_8_alpha.tif", "pages/jp2_rgba16_tiles.tif", "pages/jp2_lossy_one.tif", "pages/jxl_floata_tiles.tif",
    "pages/jxl_lossy_strips.tif", "pages/webp_rgba_tiles.tif", "pages/webp_lossy_rgb_one.tif", "pages/fax4_scan.tif",
    "pages/fax4_tiles.tif", "pages/held_lzma_strips.tif", "pages/held_zstd_float.tif", "pages/full_last_zlib_rgb16.tif",
    "pages/pyramid_subifds.tif", "pages/aperio_ycc.tif", "tif_f64_tile_zlib.tif", "dib_hs124.dib",
    // (Since P6-W5: JPEG-LS of our own, the blocks of DDS, the rarer kinds, HEIC by other roads than Windows' HEVC.)
    "jls_rgb16.jls", "jls_planes.jls", "jls_five.jls", "jls_near3.jls", "jls_dri.jls", "jls_hp3.jls", "jls_grey12.jls", "jls_table.jls",
    "jls_spiff_named.jpg", "dds_all_bc7.dds", "dds_all_bc6h.dds", "dds_all_bc6h_signed.dds", "more/wbmp_wide.wbmp", "more/dpx_10.dpx",
    "more/dpx_log.dpx", "more/dpx_16_rgba.dpx", "more/dpx_12_dense.dpx", "more/iff_24.iff", "more/iff_ham8.iff", "more/iff_mask.iff",
    "more/iff_pbm.lbm", "more/xcf_tiles.xcf", "more/xcf_float.xcf", "more/xcf_u16.xcf", "more/xcf_zlib.xcf", "more/xcf_group.xcf",
    "more/xcf_mask.xcf", "more/dicom_ct.dcm", "more/dicom_deflated.dcm", "more/dicom_rle.dcm", "more/dicom_frames_jpeg.dcm",
    "more/dicom_jpeg.dcm", "more/dicom_j2k.dcm", "more/dicom_lossless.dcm", "more/dicom_palette.dcm", "more/ani.ani", "more/ani_icons.ani",
    "more/pict_32_wide.pict", "more/pict_jpeg.pict", "more/pict_strips.pict", "more/pict_8.pict", "more/eps_i8.eps", "more/eps_lzw.eps",
    "more/eps_table.eps", "heic_plain.heic", "heic_deep.heic", "heic_tiles.heic", "avif_alpha_10.avif", "avif_12_422.avif",
    "avif_grid_alpha.avif", "avif_pq.avif", "jxl_lossless_16.jxl", "jxl_lossless_float_rgba.jxl", "jxl_lossy_float.jxl", "webp_icc.webp",
    "moving_16.png", "moving_alpha.avif", "moving_alpha.jxl",
    // (Since P6-W5c: PDF, HDR, JPEG-LS in DICOM.)
    "pdf/drawing.pdf", "pdf/text_embedded.pdf", "pdf/text_standard.pdf", "pdf/asian.pdf", "pdf/cropped.pdf", "pdf/not_one_border.pdf",
    "pdf/scan_jpeg.pdf", "pdf/scan_ccitt.pdf", "pdf/scan_jbig2.pdf", "pdf/one_flate.pdf", "pdf/one_grey.pdf", "pdf/one_table.pdf",
    "pdf/broken_table.pdf", "../../dfv_engine/tests/named_colours/pq_lossy.jxl", "../../dfv_engine/tests/named_colours/pq_multiplied.jxl",
    "../../dfv_engine/tests/named_colours/p3_multiplied.jxl", "more/dicom_jls.dcm", "more/dicom_jls_rgb16.dcm", "more/dicom_jls_frames.dcm",
    "more/dicom_jls_near_rgb.dcm",
];

/// Pictures with more than 8 bits or with opacity, saved in formats that keep that:
/// the other road through their readers (P6-E5, P6-E6).
const RICH: &[[&str; 2]] = &[
    ["avif_alpha_10.avif", "png"], ["avif_12_420.avif", "tiff"], ["avif_grid_alpha.avif", "webp"], ["avif_pq.avif", "jxl"],
    ["jxl_lossless_16.jxl", "avif"], ["jxl_lossless_float_rgba.jxl", "exr"], ["jxl_lossless_la16.jxl", "tiff"], ["jxl_lossy_alpha.jxl", "png"],
    ["webp_lossless_alpha.webp", "avif"], ["webp_lossy_alpha.webp", "jxl"], ["heic_deep.heic", "png"], ["more/xcf_u16.xcf", "png"],
    ["more/xcf_float.xcf", "exr"], ["more/dpx_12.dpx", "tiff"], ["more/dpx_16_rgba.dpx", "webp"], ["more/dicom_ct.dcm", "jls"],
    ["more/dicom_j2k_signed.dcm", "png"], ["more/pict_32_alpha.pict", "png"], ["more/ani.ani", "png"], ["jls_rgb16.jls", "jp2"],
    ["jls_rgba.jls", "png"], ["dds_all_bc6h.dds", "exr"], ["dds_all_bc7.dds", "webp"],
];

/// Moving pictures, frame by frame (P6-F8, P6-F8b).
const FILMS: &[&str] = &[
    "moving_parts.gif", "moving_mixed.webp", "moving_plain_alpha.webp", "moving_big.apng", "moving_16.apng", "moving_table.apng",
    "moving_first_back.apng", "moving_big.avif", "moving_alpha.avif", "moving_turned.avif", "moving_big.jxl", "moving_alpha.jxl", "moving_parts.jxl",
];

/// Animations and files of pages, saved with all they have (P6-F15).
const SEVERAL: &[[&str; 2]] = &[
    ["moving_parts.gif", "png"], ["moving_parts.gif", "webp"], ["moving_16.apng", "webp"], ["moving_alpha.avif", "gif"], ["moving_mixed.webp", "gif"],
    ["moving_plain_alpha.webp", "png"], ["tif_two_pages.tif", "tiff"], ["tif_two_pages.tif", "pdf"], ["more/dicom_frames_jpeg.dcm", "pdf"],
];

/// Pictures of 4 megapixels, made here, with the memory their readers are told of: what is
/// held back hides in small ones what a reader doesn't ask for (P6-W5c).
const LARGE: &[(&str, u64)] = &[
    ("wide.webp", RAM), ("lossy.webp", RAM), ("lossy.webp", FEW), ("lossless.webp", RAM), ("lossless.webp", FEW), ("alpha.jp2", RAM), ("alpha.jp2", FEW),
    ("lossy.jxr", RAM), ("lossy.jxr", FEW), ("deep.jxr", SOME), ("bare.dng", RAM), ("packed.pdf", RAM), ("photo.pdf", RAM), ("jls.dcm", RAM), ("profile.tif", RAM), ("widest.tif", RAM),
];

/// What is saved in every format: 8 bits, and 16 with alpha.
const SOURCES: [&str; 2] = ["jpeg_420.jpg", "png_rgba16.png"];

fn folder() -> Option<PathBuf> {
    std::env::var_os("DFV_NO_MEMORY_FOLDER").map(PathBuf::from)
}

/// `cases` for the pictures in `folder`.
fn cases_of(folder: &Path) -> Vec<Case> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
    let mut all: Vec<Case> = files.iter().map(|p| Case::new(format!("open {}", name(p)), p.clone(), None)).collect();
    for from in ["photo.jpg", "rgb16.png", "rgba.png", "wide.jpg", "xwide.png", "xtall.png"] {
        if folder.join(from).exists() {
            all.extend(saves(&folder.join(from), from));
        }
    }
    all
}

/// `file` saved in every format.
fn saves(file: &Path, from: &str) -> Vec<Case> {
    let mut all = Vec::new();
    for f in extra::TABLE.iter().filter(|f| extra::ready(f.key)).map(|f| formats::save(f.key).unwrap()) {
        for lossless in [false, true] {
            if lossless && !f.lossless {
                continue;
            }
            let how = if lossless { " lossless" } else { "" };
            let req = Request { threads: 8, ram: Some(RAM), lossless, ..Request::new(f) };
            // (An icon has no preview of a piece.)
            if !matches!(f.key, "ico" | "cur" | "icns") {
                let look = Case::new(format!("look at {from} as {}{how}", f.key), file.to_path_buf(), Some(req.clone()));
                all.push(Case { piece: true, ..look });
            }
            all.push(Case::new(format!("save {from} as {}{how}", f.key), file.to_path_buf(), Some(req)));
        }
    }
    all
}

fn cases() -> Vec<Case> {
    let mut all = folder().map_or_else(cases_here, |f| cases_of(&f));
    for c in &all {
        assert!(c.file.exists(), "{} is missing: make the fixtures", c.file.display());
    }
    let only = std::env::var("DFV_NO_MEMORY_ONLY").unwrap_or_default();
    all.retain(|c| c.name.contains(&only));
    all
}

fn cases_here() -> Vec<Case> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
    let mut all: Vec<Case> = KINDS.iter().map(|k| Case::new(format!("open {k}"), fixtures.join(k), None)).collect();
    let heic = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data/heic10/p3_10bit_grid.heic");
    if heic.exists() {
        all.push(Case::new("open heic10.heic".into(), heic, None));
    }
    for (name, svg) in [("icon", drawings::icon()), ("chart", drawings::chart()), ("map", drawings::map(0.2)), ("filters", drawings::filters())] {
        // (Each child writes them, under a name of its own first.)
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let (file, new) = (folder.join(format!("no_memory_{name}.svg")), folder.join(format!("no_memory_{name}{}", std::process::id())));
        std::fs::create_dir_all(folder).and_then(|_| std::fs::write(&new, svg)).and_then(|_| std::fs::rename(&new, &file)).unwrap();
        all.push(Case::new(format!("open {name}.svg"), file, None));
    }
    all.extend(LARGE.iter().map(|&(name, ram)| {
        let how = if ram < RAM { " by rows" } else { "" };
        // (A RAW develops in a crate that can't always hand a refusal back.)
        let ways = 0..if name.ends_with(".dng") { 4 } else { 3 };
        Case { ram, ways, ..Case::new(format!("open large {name}{how}"), large(name), None) }
    }));
    all.extend(by_rows::MANY.iter().map(|&(name, ram)| {
        Case { ram, reduced: true, fewer: 2, ways: 2..3, ..Case::new(format!("open large {name} by rows"), by_rows::file(name), None) }
    }));
    // (RAWs that are developed whole and in large parts, with large buffers.)
    let ram = 170 << 20;
    for name in ["photo.dng", "packed.dng"] {
        let req = Request { threads: 8, ram: Some(ram), ..Request::new(formats::save("jpeg").unwrap()) };
        all.push(Case { ram, ways: 3..4, ..Case::new(format!("open large {name}"), by_rows::file(name), None) });
        all.push(Case { ram, ways: 3..4, ..Case::new(format!("save large {name} as jpeg"), by_rows::file(name), Some(req)) });
    }
    all.extend(by_rows::ALL.iter().map(|&(name, ram)| {
        let fewer = if name == "tiles_odd.heic" { 6 } else { 3 };
        Case { ram, reduced: true, fewer, ways: 0..4, ..Case::new(format!("open large {name} by rows"), by_rows::file(name), None) }
    }));
    for (name, ram) in by_rows::ALL {
        let key = match *name {
            "tiles_clear.avif" | "one_clear.avif" | "lossless_deep.jxl" => "png",
            "tiles_deep.heic" | "one.avif" | "lossy.jxl" | "packed.dng" => "jpeg",
            _ => continue,
        };
        let req = Request { threads: 8, ram: Some(*ram), ..Request::new(formats::save(key).unwrap()) };
        all.push(Case { ram: *ram, fewer: 3, ways: 0..4, ..Case::new(format!("save large {name} as {key} by rows"), by_rows::file(name), Some(req)) });
    }
    // (A picture with a colour profile of 3 MB, as printers' are, to every writer that is given a file:
    // the profile goes into it, and through a buffer of 1 MB.)
    for f in extra::TABLE.iter().filter(|f| extra::ready(f.key)).map(|f| formats::save(f.key).unwrap()) {
        let req = Request { threads: 8, ram: Some(RAM), ..Request::new(f) };
        all.push(Case { ways: 2..5, fewer: 2, ..Case::new(format!("save large profile.tif as {}", f.key), large("profile.tif"), Some(req)) });
    }
    let req = Request { threads: 8, ram: Some(RAM), subsampling: (2, 2), ..Request::new(formats::save("jpeg").unwrap()) };
    all.push(Case { ways: 0..5, ..Case::new("save large widest.tif as jpeg".into(), large("widest.tif"), Some(req)) });
    for (from, ram, key) in [("lossy.webp", FEW, "png"), ("alpha.jp2", SOME, "jpeg"), ("lossy.jxr", FEW, "tiff"), ("bare.dng", RAM, "jpeg"), ("packed.pdf", RAM, "jpeg")] {
        let req = Request { threads: 8, ram: Some(ram), ..Request::new(formats::save(key).unwrap()) };
        all.push(Case { ram, ..Case::new(format!("save large {from} as {key}"), large(from), Some(req)) });
    }
    all.extend(FILMS.iter().map(|k| Case { film: true, ..Case::new(format!("play {k}"), fixtures.join(k), None) }));
    for from in SOURCES {
        all.extend(saves(&fixtures.join(from), from));
    }
    for [from, key] in RICH {
        let req = Request { threads: 8, ram: Some(RAM), ..Request::new(formats::save(key).unwrap()) };
        all.push(Case::new(format!("save {from} as {key}"), fixtures.join(from), Some(req)));
    }
    for [from, key] in SEVERAL {
        let req = Request { threads: 4, ram: Some(RAM), ..Request::new(formats::save(key).unwrap()) };
        all.push(Case { film: true, ..Case::new(format!("save all of {from} as {key}"), fixtures.join(from), Some(req)) });
    }
    all
}

const RAM: u64 = 6 << 30;
/// Too little for 4 megapixels, and just enough for the rows that a JPEG 2000 makes at once.
const FEW: u64 = 24 << 20;
/// Enough for the picture, and not for what reads it whole.
const SOME: u64 = 60 << 20;

/// The picture `name` of `LARGE`, made once for all children.
fn large(name: &str) -> PathBuf {
    const SIDES: (u32, u32) = (2400, 1600);
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(folder).unwrap();
    let at = |name: &str| folder.join(format!("no_memory_large_{name}"));
    let file = at(name);
    if file.exists() {
        return file;
    }
    let new = at(&format!("{}{name}", std::process::id()));
    // (As wide as a camera's photo of 45 megapixels.)
    let (w, h) = match name {
        "wide.webp" => (8256, 480),
        // (A JPEG's widest: a row of its blocks is just under 1 MB.)
        "widest.tif" => (65500, 40),
        _ => SIDES,
    };
    let picture = |alpha, bits| pictures::tiff(&pictures::soft(w, h, alpha, bits), None, &Default::default());
    let saved = |key: &str, lossless, alpha, bits| {
        let from = new.with_extension("tif");
        std::fs::write(&from, picture(alpha, bits)).unwrap();
        let store = Store::open_to_save(&from, Budget { ram: RAM, workers: 8 }, Default::default()).unwrap();
        let req = Request { threads: 8, ram: Some(RAM), lossless, ..Request::new(formats::save(key).unwrap()) };
        export::save(&Arc::new(store), &req, &new, &AtomicI32::new(0)).unwrap();
        std::fs::remove_file(&from).unwrap();
    };
    match name {
        "lossy.webp" => saved("webp", false, true, 8),
        "wide.webp" => saved("webp", false, false, 8),
        "lossless.webp" => saved("webp", true, true, 8),
        "alpha.jp2" => saved("jp2", false, true, 8),
        "lossy.jxr" => saved("jxr", false, false, 8),
        "deep.jxr" => saved("jxr", true, true, 16),
        "photo.pdf" => saved("pdf", false, false, 8),
        "profile.tif" => {
            let mut icc = dfv_engine::colour::adobe_rgb::PROFILE.to_vec();
            // (Its end is nobody's tag: what a reader of profiles passes over.)
            icc.resize(3 << 20, 0);
            icc[..4].copy_from_slice(&(3u32 << 20).to_be_bytes());
            std::fs::write(&new, pictures::tiff(&pictures::soft(w, h, false, 8), Some(&icc), &Default::default())).unwrap();
        }
        "widest.tif" => std::fs::write(&new, picture(false, 8)).unwrap(),
        "bare.dng" => std::fs::write(&new, raws::dng(w, h, 1, false)).unwrap(),
        "packed.pdf" => {
            // (With a line beside it: a page that is drawn.)
            let page = format!("q 500 0 0 333 50 300 cm /P Do Q 0 0 1 rg 50 100 500 9 re f");
            let picture = pictures::soft(w, h, false, 8);
            let Samples::U8(px) = &picture.samples else { unreachable!() };
            std::fs::write(&new, a_page(&page, &format!("/Width {w}/Height {h}/ColorSpace/DeviceRGB/BitsPerComponent 8/Filter/RunLengthDecode"), &as_runs(px))).unwrap();
        }
        "jls.dcm" => {
            saved("jls", true, false, 8);
            let jls = std::fs::read(&new).unwrap();
            std::fs::write(&new, dicom(w, h, &jls)).unwrap();
        }
        _ => unreachable!(),
    }
    std::fs::rename(&new, &file).unwrap();
    file
}

/// `data` packed as runs, none of which is one.
fn as_runs(data: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = data.chunks(128).flat_map(|c| [&[c.len() as u8 - 1], c].concat()).collect();
    out.push(128);
    out
}

/// A PDF of one page that says `page` and has the picture `P`.
fn a_page(page: &str, said: &str, picture: &[u8]) -> Vec<u8> {
    let objects = [
        ("<</Type/Catalog/Pages 2 0 R>>".into(), None),
        ("<</Type/Pages/Kids[3 0 R]/Count 1>>".into(), None),
        ("<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R/Resources<</XObject<</P 5 0 R>>>>>>".into(), None),
        (format!("<</Length {}>>", page.len()), Some(page.as_bytes())),
        (format!("<</Type/XObject/Subtype/Image{said}/Length {}>>", picture.len()), Some(picture)),
    ];
    let (mut out, mut places) = (b"%PDF-1.4\n".to_vec(), String::new());
    for (i, (said, stream)) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out.extend(format!("{} 0 obj\n{said}\n", i + 1).bytes());
        if let Some(stream) = stream {
            out.extend([b"stream\n", *stream, b"\nendstream\n"].concat());
        }
        out.extend(b"endobj\n");
    }
    let table = out.len();
    out.extend(format!("xref\n0 6\n0000000000 65535 f \n{places}trailer\n<</Size 6/Root 1 0 R>>\nstartxref\n{table}\n%%EOF\n").bytes());
    out
}

/// A DICOM of the JPEG-LS `jls`, 8-bit RGB.
fn dicom(w: u32, h: u32, jls: &[u8]) -> Vec<u8> {
    let element = |group: u16, number: u16, kind: &[u8; 2], data: &[u8]| {
        let len = (data.len() as u16).next_multiple_of(2);
        let mut e = [&group.to_le_bytes()[..], &number.to_le_bytes(), kind, &len.to_le_bytes(), data].concat();
        e.resize(8 + len as usize, 0);
        e
    };
    let head = element(2, 0x10, b"UI", b"1.2.840.10008.1.2.4.80");
    let mut out = [&[0; 128][..], b"DICM", &element(2, 0, b"UL", &(head.len() as u32).to_le_bytes()), &head].concat();
    for (number, v) in [(2, 3), (6, 0), (0x10, h), (0x11, w), (0x100, 8), (0x101, 8), (0x102, 7), (0x103, 0)] {
        if number == 6 {
            out.extend(element(0x28, 4, b"CS", b"RGB "));
        }
        out.extend(element(0x28, number, b"US", &(v as u16).to_le_bytes()));
    }
    out.extend([0xE0, 0x7F, 0x10, 0, b'O', b'B', 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
    let mut jls = jls.to_vec();
    jls.resize(jls.len().next_multiple_of(2), 0);
    let item = |number: u16, len: usize| [&0xFFFEu16.to_le_bytes()[..], &number.to_le_bytes(), &(len as u32).to_le_bytes()].concat();
    out.extend([item(0xE000, 0), item(0xE000, jls.len()), jls, item(0xE0DD, 0)].concat());
    out
}

/// The pixels, or the file saved and what it says it doesn't have of the picture.
type Made = (Vec<u8>, Vec<Lost>);

/// What was made, or the kind of the error and its words.
fn run(case: &Case, out: &Path) -> Result<Made, String> {
    // (DFV_NO_MEMORY_RAM: so many MB told for all of them, that large ones go by rows.)
    let budget = Budget { ram: (setting("DFV_NO_MEMORY_RAM", (case.ram >> 20) as usize) as u64) << 20, workers: 8 };
    let words = |e: &Error, doing| match e.kind {
        ErrorKind::Memory => String::from("memory"),
        kind => format!("{kind:?}: {}", plain_words(e, doing)),
    };
    if case.film && case.save.is_none() {
        // (The still picture's header has told the kind.)
        let at = AT.swap(NONE, Relaxed);
        let kind = identify(&case.file).unwrap().unwrap();
        AT.store(at, Relaxed);
        let mut film = anim::open(&case.file, kind, budget).map_err(|e| words(&e, Doing::Open))?.ok_or("no film")?;
        let (mut all, never) = (Vec::new(), AtomicI32::new(0));
        while all.len() < 32 << 20 {
            let Some(shown) = film.next(&never).map_err(|e| words(&e, Doing::Read))? else { break };
            // (What is kept is the test's own.)
            let at = AT.swap(NONE, Relaxed);
            all.extend_from_slice(film.canvas());
            all.extend_from_slice(&shown.ms.to_le_bytes());
            AT.store(at, Relaxed);
        }
        AT.store(NONE, Relaxed);
        return Ok((all, Vec::new()));
    }
    if case.file.extension().is_some_and(|e| e == "pdf") {
        // (The document opened last is kept: with another one there, this one is opened anew.)
        let at = AT.swap(NONE, Relaxed);
        let other = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/pdf/rotated.pdf");
        Store::open(&other, budget).unwrap();
        AT.store(at, Relaxed);
    }
    let Some(req) = &case.save else {
        // (As the viewer opens it: held smaller, where there is too little for all of it.)
        let store = Store::open_held(&case.file, budget).map_err(|e| words(&e, Doing::Open))?;
        let (w, h) = store.held_size();
        let mut frame = Frame::new(w, h).map_err(|e| words(&e, Doing::Read))?;
        store.load(&frame).map_err(|e| words(&e, Doing::Read))?;
        AT.store(NONE, Relaxed);
        assert!(case.ram != FEW && !case.reduced || store.header().top > 0, "{} isn't read by rows", case.name);
        return Ok((frame.rows().to_vec(), Vec::new()));
    };
    let refused = |r| match r {
        Refusal::Load(e) => words(&e, Doing::Read),
        Refusal::Words(e) => words(&e, Doing::Save),
        other => format!("{other:?}"),
    };
    if case.piece {
        let store = Store::open(&case.file, budget).map_err(|e| words(&e, Doing::Open))?;
        let (frame, _) = store.load_frame().map_err(|e| words(&e, Doing::Read))?;
        let piece = (store.header().width / 4, store.header().height / 4, store.header().width / 2, store.header().height / 2);
        let looked = export::piece::save(&store, &frame, req, Some(piece), true, out, &AtomicI32::new(0)).map_err(refused)?;
        AT.store(NONE, Relaxed);
        return std::fs::read(out).map(|file| ([&looked.pixels[..], &file].concat(), looked.saved.lost)).map_err(|e| e.to_string());
    }
    let go = AtomicI32::new(0);
    let store = Store::open_to_save(&case.file, budget, Default::default()).map_err(|e| words(&e, Doing::Open))?;
    let saved = if !case.film {
        export::save(&Arc::new(store), req, out, &go)
    } else if let Some(mut frames) = export::anim::moving(&store, req.fmt.key, out, budget).map_err(refused)? {
        export::anim::export_many(export::anim::Source::Frames(&store, &mut *frames), &|_| Ok(req.clone()), out, &go)
    } else {
        let files = [export::pages::Pages { path: case.file.clone(), how: Default::default(), one: false }];
        let list = export::pages::List { files: &files, budget, written: &|_, _, _| (), refused: &|_, _| () };
        export::anim::export_many(export::anim::Source::Pages(list), &|_| Ok(req.clone()), out, &go)
    };
    let saved = saved.map_err(refused)?;
    // (What follows is the test's own.)
    AT.store(NONE, Relaxed);
    std::fs::read(out).map(|file| (file, saved.lost)).map_err(|e| e.to_string())
}

/// What is wrong with a file that was saved without the bits or the opacity of the
/// picture since there was no room for them (`Request::all_or_none`), and says so: it
/// has to be what is saved of the picture as it is shown.
fn wrong_plain(case: &Case, out: &Path, folder: &Path) -> Option<String> {
    let (budget, bmp, plain) = (Budget { ram: RAM, workers: 8 }, folder.with_extension("bmp"), folder.with_extension("plain"));
    let shown = |file: &Path| Store::open(file, budget).and_then(|s| s.load_frame()).map(|mut f| f.0.rows().to_vec());
    let to_bmp = Request { threads: 8, ram: Some(RAM), ..Request::new(formats::save("bmp").unwrap()) };
    let whole = Case { save: Some(to_bmp), ..Case::new(String::new(), case.file.clone(), None) };
    let of_it = Case { file: bmp.clone(), save: case.save.clone(), ..Case::new(String::new(), PathBuf::new(), None) };
    let made = run(&whole, &bmp).and_then(|_| run(&Case { piece: case.piece, ..of_it }, &plain));
    let both = made.and_then(|_| shown(out).and_then(|a| Ok((a, shown(&plain)?))).map_err(|e| format!("{e:?}")));
    let _ = (std::fs::remove_file(&bmp), std::fs::remove_file(&plain));
    match both {
        Ok((a, b)) if a == b => None,
        Ok((a, b)) => Some(another(&a, &b)),
        Err(e) => Some(e),
    }
}

/// Whether two encoders may write its file: on fewer than four processors Windows' own makes a JPEG
/// XR, and the library does where that is refused (`export/extra/jxr.rs`).
fn has_two_encoders(case: &Case) -> bool {
    cfg!(windows) && dfv_core::api::usable_cpus() < 4 && case.save.as_ref().is_some_and(|r| r.fmt.key == "jxr" && !r.lossless)
}

/// What is wrong with a file of the other encoder's: it has to show what `want` does, but for
/// what each of them loses.
fn wrong_by_the_other(out: &Path, want: &[u8], folder: &Path) -> Option<String> {
    let its = folder.with_extension("jxr");
    std::fs::write(&its, want).unwrap();
    let shown = |file: &Path| Store::open(file, Budget { ram: RAM, workers: 8 }).and_then(|s| s.load_frame()).map(|mut f| f.0.rows().to_vec());
    let both = shown(out).and_then(|a| Ok((a, shown(&its)?)));
    let _ = std::fs::remove_file(&its);
    match both {
        Ok((a, b)) => {
            let apart: u64 = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b) as u64).sum();
            let mean = apart as f64 / b.len().max(1) as f64;
            println!("the other encoder's file: {mean:.3} levels apart in the mean");
            (a.len() != b.len() || mean > 1.5).then(|| format!("{mean:.3} levels apart in the mean; {}", another(&a, &b)))
        }
        Err(e) => Some(format!("{e:?}")),
    }
}

// -- A child: one refusal after the other -------------------------------------------

/// The ways of refusing: one request of any size; that and all after it; one of
/// those too large for what is held back; that and all of those after it, as where the
/// memory stays short (else they are asked for again and had, `spare::refused`); that, with
/// those of 1 MB among them.
const WAYS: [(&str, usize, bool); 5] = [
    ("one", 0, false), ("on", 0, true), ("large", spare::LARGEST + 1, false), ("large on", spare::LARGEST + 1, true),
    // What is held back is used up too: a buffer of 1 MB isn't to be had either (P6-L10).
    ("used up", (1 << 20) - 1024, true),
];

/// "case way request": where the child begins.
const CHILD: &str = "DFV_TEST_NO_MEMORY";

/// The numbers that are tried of `all`: the first, the last, and some between.
fn numbers(all: usize, runs: usize) -> impl Iterator<Item = usize> {
    let step = (all / runs.max(1)).max(1);
    (0..all).filter(move |n| *n < runs / 4 || n + (runs / 3).clamp(1, 4) >= all || n % step == 0)
}

/// How two pictures differ.
fn another(px: &[u8], want: &[u8]) -> String {
    let apart = || px.iter().zip(want).map(|(a, b)| a.abs_diff(*b));
    let (n, most) = (apart().filter(|&d| d > 0).count(), apart().max().unwrap_or(0));
    format!("another picture: {} bytes for {}, {n} not the same, by {most} at most, from {:?}", px.len(), want.len(), apart().position(|d| d > 0))
}

/// Whether it says that it has less of the picture than what was `wanted`.
fn less(made: &Made, wanted: &Result<Made, String>) -> bool {
    let told = |m: &Made| m.1.iter().filter(|l| matches!(l, Lost::Bits(_) | Lost::Depth(..) | Lost::Floats(_) | Lost::Transparency)).count();
    wanted.as_ref().is_ok_and(|w| told(made) > told(w) || made.1.contains(&Lost::Bits(16)) && !w.1.contains(&Lost::Bits(16)))
}

fn setting(name: &str, otherwise: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(otherwise)
}

/// The requests `DFV_NO_MEMORY_REQUEST` names, if any.
fn asked_for() -> Option<std::ops::Range<usize>> {
    let said = std::env::var("DFV_NO_MEMORY_REQUEST").ok()?;
    let (from, to) = said.split_once("..").unwrap_or((&said, ""));
    let from = from.parse().unwrap();
    Some(from..to.parse().unwrap_or(from + 1))
}

/// The longest a refusal may take, by what the case takes undisturbed.
/// (The program tries its other ways before it says no: a packed DNG that never gets a large buffer takes four
/// times as long as one that does, on 4 processors as on 16, and on GitHub's Intel Mac 11 s, run 52534732464.)
fn longest(undisturbed: Duration) -> Duration {
    Duration::from_secs(10).max(undisturbed * 6)
}

/// How many of the children that do the parts share a processor: with one for all four each has a
/// quarter of it. (`many.heic` takes 43 s there without a refusal and with nothing beside it.)
fn share() -> u32 {
    PARTS.div_ceil(dfv_engine::budget::usable_cpus().unwrap_or(PARTS)) as u32
}

#[test]
fn child() {
    let Ok(from) = std::env::var(CHILD) else { return };
    let from: Vec<usize> = from.split(' ').map(|n| n.parse().unwrap()).collect();
    let (cases, part) = (cases(), from[3]);
    // (What the test harness has begun is no line.)
    println!();
    let traced = std::env::var_os("DFV_NO_MEMORY_TRACE").is_some();
    TRACE.store(traced, Relaxed);
    let (runs, again) = (setting("DFV_NO_MEMORY_RUNS", 12), setting("DFV_NO_MEMORY_AGAIN", 1));
    let (only, only_way) = (asked_for(), setting("DFV_NO_MEMORY_WAY", NONE));
    #[cfg(windows)]
    let _job = std::env::var_os("DFV_NO_MEMORY_LIMIT").map(|_| {
        let job = job::Job::of_this_process();
        job.set(Some((setting("DFV_NO_MEMORY_LIMIT", 0) as u64) << 20));
        job
    });
    #[cfg(windows)]
    if std::env::var_os("DFV_NO_MEMORY_DISTURB").is_some() {
        stands::disturb(std::process::id() as u64, || AT.load(Relaxed) < NONE - 1);
    }
    stands::watch();
    let folder = std::env::temp_dir().join(format!("dfv-no-memory-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for (i, case) in cases.iter().enumerate().skip(from[0]) {
        if i % PARTS != part {
            continue;
        }
        let ext = case.save.as_ref().map_or("", |r| r.fmt.ext);
        let out = folder.join(format!("a{ext}"));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        println!("begin {}", case.name);
        // (The first time some tables are made that stay.)
        stands::from(Duration::from_secs(30));
        let want = run(case, &out);
        stands::over();
        let (mut plain, mut other): (Option<Made>, Option<Made>) = (None, None);
        // (macOS always has one of its own, which `hevc_decoder` doesn't speak of.)
        if case.file.extension().is_some_and(|e| e == "heic") && want.is_err() && case.name.contains(" large ") && !cfg!(target_os = "macos") && !dfv_engine::small::hevc_decoder::ready() {
            println!("{}: nobody here decodes it: skipped", case.name);
            continue;
        }
        if let (true, Err(e)) = (case.name.contains(" large "), &want) {
            panic!("{}: {e}", case.name);
        }
        assert!(want != Err("memory".into()), "{}: no memory from the start", case.name);
        // (Windows Server has the HEIF extension without HEVC's: with all its memory it doesn't
        // open one of these either, and has other words for it the first time than later.)
        if want.as_ref().is_err_and(|e| e.contains("HEVC Video Extensions")) && case.file.extension().is_some_and(|e| e == "heic") {
            println!("{}: nobody here decodes it: skipped", case.name);
            continue;
        }
        for (w, &(way, over, on)) in WAYS.iter().enumerate() {
            if (i, w) < (from[0], from[1]) || (over == 0 && self::folder().is_some()) || !case.ways.contains(&w) || !(only_way == NONE || only_way == w) {
                continue;
            }
            OVER.store(over, Relaxed);
            ON.store(on, Relaxed);
            let refuse = |n: usize, late: Duration| {
                let _ = std::fs::remove_file(&out);
                SEEN.store(0, Relaxed);
                stands::from(late);
                AT.store(n, Relaxed);
                let start = Instant::now();
                let done = run(case, &out);
                AT.store(NONE, Relaxed);
                stands::over();
                (done, SEEN.load(Relaxed), start.elapsed())
            };
            let (_, all, undisturbed) = refuse(NONE - 1, Duration::from_secs(30));
            let (mut well, mut words) = (0, 0);
            // (Told where it stands while it still does, some time before it is too long.)
            let late = longest(undisturbed) / 2;
            let numbers: Vec<_> = match &only {
                Some(only) => only.clone().filter(|&n| n < all).collect(),
                None => numbers(all, runs / case.fewer).collect(),
            };
            for n in numbers.into_iter().flat_map(|n| std::iter::repeat_n(n, again)) {
                if (i, w, n) < (from[0], from[1], from[2]) {
                    continue;
                }
                println!("at {i} {w} {n}");
                let (done, _, took) = refuse(n, late);
                let left: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name()).collect();
                let wrong = match &done {
                    Err(e) if e == "memory" || done == want => None,
                    Err(e) => Some(e.clone()),
                    Ok(px) if plain.as_ref() == Some(px) => None,
                    Ok(px) if less(px, &want) && plain.is_none() => {
                        plain = Some(px.clone());
                        wrong_plain(case, &out, &folder)
                    }
                    Ok(px) if other.as_ref() == Some(px) => None,
                    Ok(px) if done != want && has_two_encoders(case) && other.is_none() && want.is_ok() => {
                        other = Some(px.clone());
                        wrong_by_the_other(&out, &want.as_ref().unwrap().0, &folder)
                    }
                    Ok(px) if done != want => Some(another(&px.0, want.as_ref().map_or(&[], |w| &w.0))),
                    Ok(_) => None,
                }
                .or((left.len() > done.is_ok() as usize * case.save.is_some() as usize).then(|| format!("{left:?} was left")))
                // (A large picture's JPEG XL takes that long by itself on a busy PC. And a machine
                // may stop for some seconds: on GitHub's Intel Mac two children at once, in run
                // 52450556719. What waits for something that never comes does it again.)
                .or_else(|| {
                    let long = |took: Duration| took > longest(undisturbed);
                    if !long(took) {
                        return None;
                    }
                    let again: Vec<_> = (0..5).map(|_| refuse(n, late).2).collect();
                    println!("done {}, {way} {n} of {all}: took {took:?}, else {undisturbed:?}, then {again:?}", case.name);
                    again.iter().any(|&t| long(t)).then(|| format!("took {took:?}, else {undisturbed:?}, then {again:?}"))
                });
                if let Some(wrong) = wrong {
                    println!("wrong {}, {way} {n} of {all}: {}", case.name, wrong.replace('\n', " / "));
                }
                if done.is_ok() { well += 1 } else { words += 1 }
                if traced && from[4] != 0 {
                    std::process::exit(0);
                }
            }
            let most = spare::used().1;
            println!("done {}, {way}: {all} requests in {} ms; {well} well and {words} in words; at most {} KB of what is held back", case.name, undisturbed.as_millis(), most >> 10);
        }
    }
    let _ = std::fs::remove_dir_all(&folder);
    println!("child ok");
}

// -- Stacks (Windows) ----------------------------------------------------------------

#[cfg(windows)]
#[path = "common/job.rs"]
mod job;

/// Uses `n` pages of the stack.
#[cfg(windows)]
#[inline(never)]
fn deep(n: usize) -> usize {
    let page = std::hint::black_box([n as u8; 4000]);
    if n == 0 { 0 } else { 1 + deep(n - 1) + std::hint::black_box(page[n % 4000]) as usize / 256 }
}

/// "grow": a stack of 1 MB grows by 600 KB while the process may have no more
/// memory, twice, and all work is told. "full": one that is really used up.
#[cfg(windows)]
#[test]
fn stack_child() {
    use std::sync::atomic::Ordering::{Acquire, Release};
    let Ok(what) = std::env::var("DFV_TEST_NO_STACK") else { return };
    dfv_engine::sys::guard();
    if what == "full" {
        let end = std::thread::Builder::new().stack_size(256 << 10).spawn(|| deep(1000)).unwrap().join();
        println!("it went on: {end:?}");
        return;
    }
    let job = job::Job::of_this_process();
    for turn in 0..2 {
        let flag = AtomicI32::new(0);
        // 1: the thread runs; 2: it may go on. (A channel asks for memory when it first waits.)
        let at = std::sync::Arc::new(AtomicI32::new(0));
        let its = at.clone();
        let thread = std::thread::Builder::new().stack_size(1 << 20).spawn(move || {
            its.store(1, Release);
            while its.load(Acquire) != 2 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            deep(150)
        });
        while thread.is_ok() && at.load(Acquire) != 1 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let work = spare::Work::on(&flag);
        let mut rest = Vec::with_capacity(100_000);
        job.set(Some(job::committed()));
        // What the heap still has.
        let page = Layout::from_size_align(4096, 16).unwrap();
        loop {
            // SAFETY: a plain request; given back below.
            let p = unsafe { std::alloc::System.alloc(page) };
            if p.is_null() || rest.len() == rest.capacity() {
                break;
            }
            rest.push(p);
        }
        assert!(!work.starved());
        at.store(2, Release);
        assert_eq!(thread.unwrap().join().unwrap(), 150);
        assert!(work.starved(), "turn {turn}: the work wasn't told");
        job.set(None);
        // SAFETY: `System`'s, of this size.
        rest.into_iter().for_each(|p| unsafe { std::alloc::System.dealloc(p, page) });
    }
    println!("\nstack ok");
}

/// A stack whose next pages can't be had is no end of the program (it was
/// "stack overflow" for want of memory); one that is used up still is.
#[cfg(windows)]
#[test]
fn a_stack_grows_when_there_is_no_memory_left() {
    let run = |what: &str| {
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "stack_child", "--nocapture", "--test-threads=1"]).env("DFV_TEST_NO_STACK", what).output().unwrap()
    };
    let out = run("grow");
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("stack ok"), "{}: {said}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
    let out = run("full");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(0xC000_00FDu32 as i32) && said.contains("overflowed its stack"), "{}: {said}", out.status);
}

// -- Memory taken away while a RAW is developed (Windows, P6-H2) ----------------------

/// The picture of `DFV_TEST_FALLING` again and again, the limit on this process falling each
/// time to what it has at a later moment, and up to 3 MB more.
#[cfg(windows)]
#[test]
fn falling_child() {
    use std::sync::atomic::Ordering::{Acquire, Release};
    const STEPS: u64 = 32;
    let Ok(file) = std::env::var("DFV_TEST_FALLING") else { return };
    assert!(dfv_engine::sys::guard());
    let job = job::Job::of_this_process();
    let load = || {
        let store = Store::open(Path::new(&file), Budget { ram: RAM, workers: 8 })?;
        store.load_frame().map(|mut f| f.0.rows().to_vec())
    };
    let want = load().unwrap();
    let before = job::committed();
    assert!(load().unwrap() == want);
    let most = job::peak() - before;
    let (mut well, mut words) = (0, 0);
    for step in 0..STEPS {
        println!("\nstep {step}");
        let ended = AtomicBool::new(false);
        let got = std::thread::scope(|s| {
            s.spawn(|| {
                let at = job::committed() + most * step / STEPS;
                while !ended.load(Acquire) {
                    let has = job::committed();
                    if has >= at {
                        return job.set(Some(has + ((step % 4) << 20)));
                    }
                    std::hint::spin_loop();
                }
            });
            let got = load();
            ended.store(true, Release);
            got
        });
        job.set(None);
        match got {
            Ok(px) => {
                assert!(px == want, "another picture");
                well += 1;
            }
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Memory, "{e:?}");
                words += 1;
            }
        }
    }
    println!("falling ok: {well} well, {words} in words");
    // (Once its development has begun it has what it needs.)
    assert!(well >= STEPS / 8, "{well} well, {words} in words");
}

/// The crates that develop a RAW ask for tens of megabytes as if nobody could refuse them:
/// what they are promised is held for them from the start (`sys::kept`). A photo.CR2 ended the
/// program in 15 to 30 of 600 runs whose limit fell at some moment.
#[cfg(windows)]
#[test]
fn a_raw_outlives_memory_taken_away() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(folder).unwrap();
    // (In one piece, as Canon's; its stream is copied, and unpacked by all threads.)
    let made = folder.join("no_memory_falling.dng");
    std::fs::write(&made, raws::packed_dng(5184, 3456, (5184, 3456))).unwrap();
    for file in [Some(made), raws::sample("photo.CR2"), raws::sample("nikon_z_6.nef")].into_iter().flatten() {
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "falling_child", "--nocapture", "--test-threads=1"]).env("DFV_TEST_FALLING", &file);
        let Some(out) = job::limited(&mut run, "a RAW and a falling limit") else { continue };
        let said = String::from_utf8_lossy(&out.stdout);
        let ok = said.lines().find(|l| l.starts_with("falling ok"));
        println!("{}: {}", file.display(), ok.unwrap_or("ENDED"));
        assert!(out.status.success() && ok.is_some(), "{}, {}: {said}\n{}", file.display(), out.status, String::from_utf8_lossy(&out.stderr));
    }
}

// -- The test: children, side by side ------------------------------------------------

const PARTS: usize = 4;

/// What children said that did a part of the cases: how many refusals, and all
/// that was wrong.
fn part(part: usize) -> (usize, Vec<String>) {
    let start = |from: [usize; 3], once: bool| {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child", "--nocapture", "--test-threads=1"])
            .env(CHILD, format!("{} {} {} {part} {}", from[0], from[1], from[2], once as usize))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (mut runs, mut wrong, mut from) = (0, Vec::new(), [0; 3]);
    let traced = std::env::var_os("DFV_NO_MEMORY_TRACE").is_some();
    let mut once = false;
    loop {
        let mut child = start(from, once);
        let (told, lines) = std::sync::mpsc::channel();
        let (out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let reader = std::thread::spawn(move || BufReader::new(out).lines().map_while(Result::ok).for_each(|l| drop(told.send(l))));
        let errors = std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = err.read_to_end(&mut text);
            String::from_utf8_lossy(&text).into_owned()
        });
        let (mut at, mut ended, mut hung, mut running) = (None, false, false, String::new());
        // (`many.heic` has 110 megapixels in 9,000 tiles, and ImageIO on GitHub's Macs no decoder
        // of the machine's: on Intel it took over 60 s without a refusal, twice in run 51968295572.)
        let silent = Duration::from_secs(if cfg!(target_os = "macos") { 300 } else { 60 }) * share();
        loop {
            match lines.recv_timeout(silent) {
                Ok(l) => {
                    if let Some(n) = l.strip_prefix("at ") {
                        let n: Vec<usize> = n.split(' ').map(|n| n.parse().unwrap()).collect();
                        at = Some([n[0], n[1], n[2]]);
                        runs += 1;
                    } else if let Some(w) = l.strip_prefix("wrong ") {
                        println!("WRONG {w}");
                        wrong.push(w.to_string());
                    } else if l.starts_with("done ") || l.ends_with(": skipped") {
                        let told = if cfg!(target_os = "macos") && l.contains("many.heic") { "told: " } else { "" };
                        println!("{told}{l}");
                    } else if l.starts_with("stands") {
                        #[cfg(target_os = "macos")]
                        if l == stands::HERE {
                            print!("{}", stands::sampled(child.id()));
                        }
                        println!("{running}, at {at:?}: {l}");
                    } else if let Some(name) = l.strip_prefix("begin ") {
                        running = name.to_string();
                    }
                    ended |= l == "child ok";
                }
                Err(RecvTimeoutError::Timeout) => {
                    hung = true;
                    let _ = child.kill();
                    break;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        let status = child.wait().unwrap();
        reader.join().unwrap();
        let said = errors.join().unwrap();
        if once && at.is_some() {
            println!("{said}");
            once = false;
            from = at.map(|[c, w, n]| [c, w, n + 1]).unwrap();
            continue;
        }
        if ended && status.success() {
            return (runs, wrong);
        }
        let Some([c, w, n]) = at else {
            wrong.push(format!("part {part} from {from:?} ended ({status}) before a refusal, in {running}: {said}"));
            return (runs, wrong);
        };
        let why = if hung { "HANGS" } else { "ENDS THE PROGRAM" };
        let last: Vec<&str> = said.lines().rev().take(3).collect();
        let line = format!("{}, {} {n}: {why} ({status}) in {running}: {}", cases()[c].name, WAYS[w].0, last.join(" / "));
        println!("{line}");
        wrong.push(line);
        once = traced;
        from = [c, w, n + !traced as usize];
    }
}

/// What waits too long is told, thread by thread (`common/stands.rs`).
#[test]
fn a_wait_names_its_place() {
    let mut run = Command::new(std::env::current_exe().unwrap());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut run, 0x0800_0000); // CREATE_NO_WINDOW
    run.args(["--exact", "waits_too_long", "--ignored", "--nocapture"]).stdout(Stdio::piped());
    let mut child = run.spawn().unwrap();
    let mut said = String::new();
    for l in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok).filter(|l| l.starts_with("stands")) {
        #[cfg(target_os = "macos")]
        if l == stands::HERE {
            said += &stands::sampled(child.id());
        }
        said += &(l + "\n");
    }
    assert!(child.wait().unwrap().success());
    println!("{said}");
    let told = |all: &[&str]| said.lines().any(|l| all.iter().all(|w| l.contains(w)));
    assert!(told(&["stands: late by "]));
    #[cfg(windows)]
    assert!(told(&["ntdll.dll!", " program+"]) && told(&["stands, names:", "=one that waits"]));
    #[cfg(target_os = "linux")]
    assert!(told(&["one that waits", "syscall "]));
    #[cfg(target_os = "macos")]
    assert!(told(&["one that waits"]));
}

#[test]
#[ignore = "only waits: a_wait_names_its_place runs it"]
fn waits_too_long() {
    println!();
    stands::watch();
    stands::from(Duration::from_millis(200));
    let waits = || std::thread::sleep(Duration::from_secs(if cfg!(target_os = "macos") { 8 } else { 2 }));
    std::thread::Builder::new().name("one that waits".into()).spawn(waits).unwrap().join().unwrap();
    stands::over();
}

#[test]
fn any_request_for_memory_may_be_refused() {
    for (name, _) in LARGE {
        // (As this version writes them.)
        let _ = std::fs::remove_file(Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("no_memory_large_{name}")));
    }
    by_rows::make();
    let _ = cases();
    let parts: Vec<_> = (0..PARTS).map(|p| std::thread::spawn(move || part(p))).collect();
    let (mut runs, mut wrong) = (0, Vec::new());
    for p in parts {
        let (r, w) = p.join().unwrap();
        runs += r;
        wrong.extend(w);
    }
    let _ = std::io::stdout().flush();
    println!("{runs} refusals, {} wrong", wrong.len());
    assert!(wrong.is_empty(), "{} of {runs} refusals:\n{}", wrong.len(), wrong.join("\n"));
}
