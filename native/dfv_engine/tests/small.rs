//! T17: QOI, BMP, TGA and PNM (SPEED_PLAN 1.6), against the Python engine;
//! P5-6: every one of their fixtures as Python reads or refuses it, the
//! headerless DIBs, and GIF.
//!
//! Every fixture `tests/fixtures/make.py` writes for them (`make_small_t17`,
//! `make_small_p56`) opened and loaded through `Store`, and given exactly
//! Python's pixels and facts, or its error text: whichever of Python's
//! readers read it (imagecodecs for QOI, BMP and TGA, then Pillow; Pillow
//! for PNM). Only the JPEG inside a BMP may differ, by 2 levels at most
//! (PHASE5_DESIGN 4.7: the engine's JPEG decoder, not libjpeg-turbo; the
//! CMYK, 12-bit and lossless ones go through libjpeg-turbo itself, P5-7).
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;

use std::collections::HashMap;

use common::fixture::{self, Want, PLENTY};
use dfv_engine::{Budget, ErrorKind, Kind, Store};

/// Python's first reader for each kind, as its `how` says it.
fn first_reader(kind: Kind) -> &'static str {
    match kind {
        Kind::Qoi => "QOI via imagecodecs",
        Kind::Bmp => "BMP via imagecodecs",
        Kind::Tga => "TGA via imagecodecs",
        Kind::Pnm => "PPM via Pillow",
        Kind::JpegXl => "JPEG XL via imagecodecs",
        _ => unreachable!(),
    }
}

/// Read within 2 levels of Python's pixels: the JPEG inside a BMP (the
/// CMYK, 12-bit and lossless ones by libjpeg-turbo, P5-7; the P5-6 review
/// notes in 11).
const NEAR: [&str; 4] =
    ["bmp_embedded_jpeg.bmp", "bmp_embedded_jpeg_cmyk.bmp", "bmp_embedded_jpeg_12bit.bmp", "bmp_embedded_jpeg_lossless.bmp"];

/// Every fixture of the kind as Python has it; `first` must be ones Python's
/// first reader read, `other` ones it did not (Pillow read them, or every
/// reader refused them).
fn every(prefix: &str, kind: Kind, at_least: usize, first: &[&str], other: &[&str]) {
    let list = fixture::named(&[prefix]);
    let by_first: HashMap<String, bool> = list
        .iter()
        .map(|(n, e)| (n.clone(), e.at("error").str().is_none() && e.at("how").str() == Some(first_reader(kind))))
        .collect();
    let read = fixture::check_all(&list, kind, |name| Want::Python { tolerance: if NEAR.contains(&name) { 2 } else { 0 } });
    assert!(read.len() >= at_least, "only {} {prefix} fixtures", read.len());
    for m in first.iter().chain(other) {
        assert!(read.iter().any(|n| n == m), "{m} was not compared");
    }
    for m in first {
        assert!(by_first[*m], "{m}: Python's first reader did not read it");
    }
    for m in other {
        assert!(!by_first[*m], "{m}: Python's first reader read it");
    }
}

#[test]
fn every_qoi_fixture() {
    every(
        "qoi_",
        Kind::Qoi,
        7,
        &["qoi_rgb.qoi", "qoi_rgba.qoi", "qoi_runs.qoi", "qoi_cut.qoi", "qoi_pillow.qoi"],
        &["qoi_colorspace.qoi", "qoi_tiny.qoi"],
    );
}

#[test]
fn every_bmp_fixture() {
    every(
        "bmp_",
        Kind::Bmp,
        22,
        &[
            "bmp_rgb24.bmp", "bmp_grey8.bmp", "bmp_pal8.bmp", "bmp_bw1.bmp", "bmp_rgba32.bmp", "bmp_topdown.bmp",
            "bmp_os2.bmp", "bmp_pal4.bmp", "bmp_rgb555.bmp", "bmp_rgb565.bmp", "bmp_v4_alpha.bmp", "bmp_10bit.bmp",
            "bmp_rle8.bmp", "bmp_rle8_delta.bmp", "bmp_rle4.bmp", "bmp_rle8_cut.bmp", "bmp_embedded_jpeg.bmp",
            "bmp_embedded_png.bmp", "bmp_embedded_jpeg_cmyk.bmp", "bmp_embedded_jpeg_12bit.bmp",
            "bmp_embedded_jpeg_lossless.bmp",
        ],
        &["bmp_pal_index_past.bmp", "bmp_cut.bmp"],
    );
}

#[test]
fn every_tga_fixture() {
    every(
        "tga_",
        Kind::Tga,
        21,
        &[
            "tga_rgb.tga", "tga_rgb_rle.tga", "tga_rgba_rle.tga", "tga_la.tga", "tga_pal_rle.tga", "tga_bottomright.tga",
            "tga_righttoleft.tga", "tga_rgb555.tga", "tga_argb1555.tga", "tga_rgbx32.tga", "tga_clear32.tga",
            "tga_cmap16.tga",
        ],
        &["tga_rle_cut.tga", "tga_cut.tga", "tga_padded.tga", "tga_rle_padded.tga", "tga_rle_across.tga"],
    );
}

#[test]
fn every_pnm_fixture() {
    every(
        "pnm_",
        Kind::Pnm,
        19,
        &[
            "pnm_p6.ppm", "pnm_p5.pgm", "pnm_p4.pbm", "pnm_p5_16.pgm", "pnm_p5_4095.pgm", "pnm_p6_1000.ppm",
            "pnm_p6_100.ppm", "pnm_p1.pbm", "pnm_p1_packed.pbm", "pnm_p2.pgm", "pnm_p2_300.pgm", "pnm_p3_15.ppm",
            "pnm_p3_big.ppm",
        ],
        &["pnm_p6_cut.ppm", "pnm_p3_cut.ppm", "pnm_p3_badtoken.ppm", "pnm_p3_toolarge.ppm", "pnm_maxval0.pgm"],
    );
}

/// The headerless DIB of each header size Pillow takes (formats.identify:
/// "pillow"; Pillow's DIB reader), read as Python reads it.
#[test]
fn every_headerless_dib() {
    let list = fixture::named(&["dib_"]);
    let read = fixture::check_all(&list, Kind::Pillow, |_| Want::Python { tolerance: 0 });
    for size in [12, 40, 52, 56, 64, 108, 124] {
        let name = format!("dib_hs{size}.dib");
        assert!(read.contains(&name), "{name} was not compared");
        assert_eq!(fixture::expect(&name).at("how").str(), Some("DIB via Pillow"), "{name}");
    }
}

#[test]
fn too_big_for_the_memory_is_final() {
    // _check_room and _check_need raise TooBig in Python; no other planner
    // reads these kinds, so it is the answer (PHASE5_DESIGN 6.1 row 6).
    let tight = Budget { ram: 10_000, workers: 2 };
    for name in ["qoi_rgb.qoi", "bmp_rgb24.bmp", "tga_rgb.tga", "pnm_p6.ppm", "gif_photo.gif", "dib_hs40.dib"] {
        let e = Store::open(&fixture::dir().join(name), tight).err().unwrap_or_else(|| panic!("{name} opened"));
        assert!(e.kind == ErrorKind::TooBig && e.final_, "{name}: {e:?}");
    }
    assert!(Store::open(&fixture::dir().join("qoi_rgb.qoi"), PLENTY).is_ok());
}

/// JPEG XL, read by libjxl of the version Python has (`src/jxl`, P5-4):
/// lossless pictures exactly, the ones the decoder computes within 2 levels
/// (another compiler's rounding: 1 found), and the cut file in Python's
/// words, at load instead of open: the pixels are not decoded before.
#[test]
fn every_jpeg_xl_fixture() {
    let (cut, mut list): (Vec<_>, Vec<_>) = fixture::named(&["jxl_"]).into_iter().partition(|(n, _)| n == "jxl_lossless_cut.jxl");
    // (HDR isn't as Python shows it: P6-F23, named_colours.rs.)
    let all = list.len();
    list.retain(|(n, _)| !["jxl_lossless_pq.jxl", "jxl_lossy_pq.jxl", "jxl_lossy_hlg.jxl"].contains(&n.as_str()));
    assert_eq!(list.len(), all - 3);
    let read = fixture::check_all(&list, Kind::JpegXl, |name| {
        Want::Python { tolerance: if name.starts_with("jxl_lossless_") { 0 } else { 2 } }
    });
    for m in [
        "jxl_lossless_rgb.jxl", "jxl_lossless_grey.jxl", "jxl_lossless_rgba.jxl", "jxl_lossless_box.jxl",
        "jxl_lossless_groups.jxl", "jxl_lossless_16.jxl", "jxl_lossless_linear.jxl", "jxl_lossy.jxl",
        "jxl_lossy_alpha.jxl", "jxl_from_jpeg.jxl",
        // every sample type, depth and colour description
        "jxl_lossless_4.jxl", "jxl_lossless_10.jxl", "jxl_lossless_16_srgb.jxl", "jxl_lossless_la16.jxl",
        "jxl_lossless_half.jxl", "jxl_lossless_float.jxl", "jxl_lossless_float_rgba.jxl", "jxl_lossless_p3.jxl",
        "jxl_lossless_grey_gamma.jxl", "jxl_lossless_planar.jxl", "jxl_lossless_anim.jxl",
        "jxl_lossless_1x1.jxl", "jxl_lossy_grey.jxl", "jxl_lossy_p3_10.jxl", "jxl_lossy_float.jxl", "jxl_lossy_anim.jxl",
        "jxl_from_jpeg_turn3.jxl", "jxl_from_jpeg_turn6.jxl",
        "jxl_from_jpeg_turn7.jxl",
    ] {
        assert!(read.iter().any(|n| n == m), "{m} was not compared");
    }
    let (name, e) = &cut[0];
    let store = Store::open(&fixture::dir().join(name), PLENTY).unwrap();
    let err = store.load_frame().err().expect("the cut file loaded");
    assert!(err.final_, "{err:?}");
    assert_eq!(Some(err.to_string().as_str()), e.at("error").str());
    assert_eq!(Some(err.kind.python_name()), e.at("error_type").str());
}

/// GIF and WebP, which Python reads with libvips (`small/vips.rs`,
/// `small/nsgif.rs` since P5-6: libnsgif's canvas, damaged files and LZW,
/// Pillow after it; WebP natively in `small/webp.rs` since P5-5: its EXIF
/// turn, and Python's words for the cut file). P5-5 review: the VP8
/// decoder's other paths (make.py's `make_webp_p5`: the simple loop filter, sharpness, filter level 0,
/// loop-filter deltas, relative segment values, 2, 4 and 8 token
/// partitions, pictures one macroblock wide or tall), a VP8X still whose
/// alpha flag and VP8L alpha bit disagree, and Pillow's words for a file
/// whose first chunk its WebP reader does not take.
#[test]
fn every_gif_and_webp_fixture() {
    let exact = [
        "gif_photo.gif", "gif_grey.gif", "gif_interlaced.gif", "gif_transparent.gif", "gif_animated.gif",
        // P5-6 (PHASE5_DESIGN 4.6): libvips' canvas, its damaged first frames, Pillow where libvips can't open the file
        "gif_cut.gif", "gif_animated_cut.gif", "gif_small_frame.gif", "gif_small_frame_t.gif", "gif_editor_screen.gif",
        "gif_junk_after.gif", "gif_garbage_before.gif", "gif_noframe.gif", "gif_badcode.gif", "gif_cut_start.gif",
        // P5-6 review: libnsgif fails at load after the gif crate has shown rows; Pillow's whole
        // picture takes their place (`_load_again`), its colours where they differ from libvips'
        "gif_eoi_past_table.gif", "gif_eoi_past_table_interlaced.gif", "gif_eoi_grey_ramp.gif",
        "webp_lossless.webp", "webp_lossless_alpha.webp", "webp_lossy.webp", "webp_lossy_alpha.webp", "webp_lossy_odd.webp",
        "webp_icc.webp", "webp_exif.webp",
        "webp_vp8_tall.webp", "webp_vp8_simple.webp", "webp_vp8_simple_sharp5.webp", "webp_vp8_sharp4.webp",
        "webp_vp8_sharp7.webp", "webp_vp8_level0.webp", "webp_vp8_deltas.webp", "webp_vp8_deltas_neg.webp",
        "webp_vp8_simple_deltas.webp", "webp_vp8_seg_relative.webp", "webp_vp8_parts2.webp", "webp_vp8_parts4.webp",
        "webp_vp8_parts8.webp", "webp_lossy_16x300.webp", "webp_lossy_300x16.webp", "webp_lossy_alpha_16x300.webp",
        "webp_lossy_1x1.webp", "webp_x_vp8l_bit_noflag.webp", "webp_x_vp8l_flag_nobit.webp",
        "webp_lossy_alpha_plain0.webp", "webp_lossy_alpha_plain1.webp", "webp_lossy_alpha_plain2.webp", "webp_lossy_alpha_plain3.webp",
        // every reader fails in Python: the engine gives its words
        "webp_cut.webp", "webp_junk_first.webp", "webp_alph_first.webp",
    ];
    for (prefix, kind) in [("gif_", Kind::Gif), ("webp_", Kind::Webp)] {
        let list = fixture::named(&[prefix]);
        let read = fixture::check_all(&list, kind, |name| {
            assert!(exact.contains(&name), "{name}: not listed");
            // (Its pixels: `around_a_small_first_frame_is_the_page`.)
            Want::Python { tolerance: if ["gif_small_frame.gif", "gif_editor_screen.gif"].contains(&name) { 255 } else { 0 } }
        });
        for m in exact.iter().filter(|m| m.starts_with(prefix)) {
            assert!(read.iter().any(|n| n == m), "{m} was not compared");
        }
    }
    // Opened by libvips (`fail_on=error`), as in Python before `_load_again`;
    // the load's outcome names Pillow (checked with the pixels above).
    for name in ["gif_eoi_past_table.gif", "gif_eoi_past_table_interlaced.gif", "gif_eoi_grey_ramp.gif"] {
        let store = Store::open(&fixture::dir().join(name), PLENTY).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(store.header().how, "GIF via libvips", "{name}: how at open");
        assert_eq!(fixture::expect(name).at("how").str(), Some("GIF via Pillow"), "{name}: Python's how after the load");
    }
}

/// What a GIF's first frame doesn't cover is the page, as in browsers and as
/// when it plays. libvips, and so Python, has it black in a file where no
/// frame has a see-through colour (PHASE6_DESIGN 6.2, GATE1 1.4 item 40). The
/// frame itself is Python's.
#[test]
fn around_a_small_first_frame_is_the_page() {
    for (name, size, [x, y, w, h]) in [
        ("gif_small_frame.gif", (61, 45), [0, 0, 30, 20]),
        ("gif_editor_screen.gif", (35, 27), [5, 7, 30, 20]),
        ("moving_small_first.gif", (61, 45), [5, 7, 20, 14]),
        ("moving_first_outside.gif", (70, 51), [9, 6, 61, 45]),
    ] {
        let (store, px, _) = fixture::load(&fixture::dir().join(name), PLENTY).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((store.header().width, store.header().height), size, "{name}");
        let python = std::fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        for (i, (a, b)) in px.chunks_exact(3).zip(python.chunks_exact(3)).enumerate() {
            let (cx, cy) = (i % size.0 as usize, i / size.0 as usize);
            if (x..x + w).contains(&cx) && (y..y + h).contains(&cy) {
                assert_eq!(a, b, "{name} at {cx}, {cy}");
            } else {
                assert_eq!((a, b), (&dfv_engine::PAGE[..], &[0, 0, 0][..]), "{name} at {cx}, {cy}");
            }
        }
    }
}
