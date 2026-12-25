//! P5-8 (PHASE5_DESIGN 4.9 and 4.10): the rare kinds of `formats.READERS`
//! and the kinds this version drops, against the Python engine.
//!
//! Every fixture `tests/fixtures/make.py` writes for them (`make_rare_p58`)
//! opened and loaded through `Store`, and given exactly Python's pixels and
//! facts, or its error text, unless the list below says otherwise:
//!
//! - `DROPPED`: a variety 4.10 drops (DDS's BC6H, BC7 and BC5S; OpenEXR's
//!   HTJ2K, lossless JPEG 2000 and Zstandard compressions; Photoshop's
//!   indexed and bitmap modes and ZIP-compressed pictures), and every
//!   `drop_` file (JPEG-LS): the dropped-kind
//!   message, final, whatever Python did. (bench/drops.py holds the same list
//!   for the harnesses.)
//! - `HEADLINE`: Python's error with the readers' words left out, where the
//!   decoder that said them is another here (the `exr` crate for OpenEXR;
//!   jxr-native for a JPEG XR cut inside its directory).
//! - `jxr_cut.jxr` and `jxr_half_rgba_cut.jxr`: Damaged here ("incomplete",
//!   with what the directory says it needs), where Python shows what jxrlib
//!   decodes of the first with a warning and refuses the second (4.9's
//!   listed deviation).
//! - `REFUSED`: JPEG XRs whose data is not what it says, which jxrlib shows
//!   as noise without a word (PHASE6_DESIGN 5.3).
//! - `jxr_wpf_pbgra32.jxr`: its colour is multiplied by its transparency,
//!   which jxrlib's names don't tell, so Python shows it darker than it is.
//! - `SKEWED`: the 16- and 32-bit packed layouts Windows' own encoder writes
//!   (BGR555, BGR565, BGR101010), which jxrlib reads skewed from the second
//!   row on: checked against the pattern make.py wrote, which Windows' codec
//!   gives back (GATE1 1.4 item 32).
//! - `apng_cut.apng`: libvips opens it and refuses it at load (both readers
//!   before it refuse it); the native acTL path names itself "PNG via
//!   dfv_core" (GATE1 difference 6) and refuses it with libvips' words.
//! - `exr_unsorted.exr`: the `exr` crate refuses a channel list not in name
//!   order, which OpenEXR reads (GATE1 1.4 item 31).
//!
//! Everything else is exact: every pixel, including the JPEG XR layouts
//! that another than jxrlib decodes (grey, RGB and RGBA at 8 and 16
//! bits and in half and full floats, CMYK, BGR and premultiplied layouts
//! Windows' encoder writes, N-channel ones, lossy pictures) and OpenEXR's
//! compressions through the `exr` crate. (tests/jxr.rs has more of JPEG XR.)
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;

use common::fixture::{self, Want, PLENTY};
use dfv_engine::{messages, ErrorKind, Kind, Store};

const DROPPED: [&str; 9] = [
    "dds_bc6h.dds", "dds_bc7.dds", "dds_bc5s.dds", "exr_comp_htj2k256.exr", "exr_comp_lj2k.exr", "exr_comp_zstd.exr",
    "psd_indexed.psd", "psd_bitmap.psd", "psd_zip.psd",
];

const HEADLINE: [&str; 4] = ["exr_cut.exr", "exr_header_cut.exr", "jxr_dir_cut60.jxr", "jxr_dir_cut100.jxr"];

const REFUSED: [&str; 2] = ["jxr_junk_pixels.jxr", "jxr_nch9a_uint16.jxr"];

const DARKER: &str = "jxr_wpf_pbgra32.jxr";

const CUT: [&str; 2] = ["jxr_cut.jxr", "jxr_half_rgba_cut.jxr"];

const SKEWED: [&str; 3] = ["jxr_wpf_bgr555.jxr", "jxr_wpf_bgr565.jxr", "jxr_wpf_bgr101010.jxr"];

fn want(name: &str) -> Want {
    if DROPPED.contains(&name) || name.starts_with("drop_") {
        Want::Dropped
    } else if HEADLINE.contains(&name) {
        Want::Headline
    } else {
        Want::Python { tolerance: 0 }
    }
}

/// Every fixture named `prefix*`, at least `at_least` of them, as Python has them.
fn every(prefix: &str, kind: Kind, at_least: usize, skip: &[&str]) -> Vec<String> {
    let list: Vec<_> = fixture::named(&[prefix]).into_iter().filter(|(n, _)| !skip.contains(&n.as_str())).collect();
    assert!(list.len() >= at_least, "{prefix}: only {} fixtures", list.len());
    fixture::check_all(&list, kind, want)
}

#[test]
fn every_apng_fixture() {
    // the damaged ones too: imagecodecs, Pillow or libvips, as Python's order has it
    every("apng_", Kind::Apng, 11, &["apng_cut.apng"]);
}

#[test]
fn an_apng_cut_inside_its_picture_is_libvips_refusal() {
    let name = "apng_cut.apng";
    let e = fixture::expect(name);
    assert_eq!((e.at("how").str(), e.at("error_at").str()), (Some("PNG via libvips"), Some("load")), "{name}");
    let store = Store::open(&fixture::dir().join(name), PLENTY).unwrap();
    assert_eq!(store.header().how, "PNG via dfv_core", "GATE1 difference 6");
    let err = store.load_frame().err().unwrap();
    assert_eq!(err.to_string(), e.at("error").str().unwrap());
    assert_eq!(Some(err.kind.python_name()), e.at("error_type").str());
}

#[test]
fn every_jpeg_xr_fixture() {
    let skip: Vec<&str> = CUT.iter().chain(&SKEWED).chain(&REFUSED).chain([&DARKER]).copied().collect();
    every("jxr_", Kind::JpegXr, 35, &skip);
}

/// Python (jxrlib) shows what comes out; Windows' codec, which is asked next
/// on Windows, shows some of it too.
#[test]
fn a_jpeg_xr_of_noise_ends_in_words_or_as_windows_shows_it() {
    for name in REFUSED {
        assert!(fixture::expect(name).at("how").str().is_some(), "{name}: Python shows it");
        match fixture::load(&fixture::dir().join(name), PLENTY) {
            Ok((_, _, outcome)) => assert!(cfg!(windows) && outcome.how == "JPEG XR via Windows codecs", "{name}: {}", outcome.how),
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Unreadable, "{name}: {e:?}");
                assert!(e.final_, "{name}: {e:?}");
                assert!(e.to_string().contains("jxr-native: "), "{name}: {e}");
            }
        }
    }
}

/// On white a pixel is its colour and what the transparency leaves of the white:
/// with the colour multiplied once more, as Python has it, it is darker.
#[test]
fn a_colour_multiplied_by_its_transparency_is_shown_as_it_was_meant() {
    let e = fixture::expect(DARKER);
    let (store, px, _) = fixture::load(&fixture::dir().join(DARKER), PLENTY).unwrap();
    let python = std::fs::read(fixture::dir().join(format!("{DARKER}.rgb"))).unwrap();
    assert_eq!((px.len(), Some(store.header().width as f64)), (python.len(), e.at("width").num()));
    assert!(px.iter().zip(&python).all(|(a, b)| a >= b), "Python multiplies the colour twice");
    assert_ne!(px, python);
}

#[test]
fn a_jpeg_xr_cut_short_is_damaged() {
    // jxr_half_rgba_cut: its alpha plane starts at 12,184 and holds 12,609 bytes
    for (name, need) in [("jxr_cut.jxr", None), ("jxr_half_rgba_cut.jxr", Some(12_184 + 12_609))] {
        let e = fixture::expect(name);
        match need {
            // Python: jxrlib's part of the picture, warned as incomplete.
            None => assert!(e.at("warning").str().is_some_and(|w| w.starts_with("This file is incomplete")), "{name}"),
            // Python: jxrlib refuses it (PKFormatConverter_Copy), and Windows' codec too.
            Some(_) => assert_eq!(e.at("error_type").str(), Some("Unreadable"), "{name}"),
        }
        let path = fixture::dir().join(name);
        let len = std::fs::metadata(&path).unwrap().len();
        let err = Store::open(&path, PLENTY).err().unwrap();
        assert_eq!(err.kind, ErrorKind::Damaged, "{err}");
        assert!(err.final_, "{err:?}");
        let holds = messages::incomplete("JPEG XR", len, 0);
        let holds = &holds[..holds.find(" of the ").unwrap() + 8];
        assert!(err.reason.starts_with(holds), "{name}: {err}");
        if let Some(need) = need {
            // what the directory says: the alpha plane's offset plus its byte count, never len + 1
            assert_eq!(err.reason, messages::incomplete("JPEG XR", len, need), "{name}");
        }
    }
}

#[test]
fn a_jpeg_xr_cut_inside_its_directory_is_pythons_unreadable() {
    for name in ["jxr_dir_cut60.jxr", "jxr_dir_cut100.jxr"] {
        let e = fixture::expect(name);
        let err = Store::open(&fixture::dir().join(name), PLENTY).err().unwrap();
        assert_eq!(Some(err.kind.python_name()), e.at("error_type").str(), "{name}");
        assert!(!err.reason.contains("incomplete"), "{name}: {err}");
        let said = err.to_string();
        assert!(said.contains("\n  jxr-native: PKCodecFactory_CreateDecoderFromBytes returned WMP_errUnsupportedFormat"), "{name}: {said}");
    }
}

#[test]
fn the_packed_layouts_jxrlib_skews_are_what_was_written() {
    for name in SKEWED {
        let e = fixture::expect(name);
        let (store, px, outcome) = fixture::load(&fixture::dir().join(name), PLENTY).unwrap_or_else(|err| panic!("{name}: {err}"));
        let h = store.header();
        let (w, ht) = (h.width as usize, h.height as usize);
        assert_eq!((w as f64, ht as f64), (e.at("width").num().unwrap(), e.at("height").num().unwrap()), "{name}");
        assert!(outcome.how.starts_with("JPEG XR via "), "{name}: {}", outcome.how);
        assert_eq!(outcome.warning.as_deref(), e.at("warning").str(), "{name}");
        // make.py's wpf_pattern: every sample says where it is
        let at = |x: usize, y: usize| -> [u8; 3] {
            match name {
                "jxr_wpf_bgr555.jxr" => [((y % 32) << 3) as u8, (((x + y) % 32) << 3) as u8, ((x % 32) << 3) as u8],
                "jxr_wpf_bgr565.jxr" => [((y % 32) << 3) as u8, (((2 * x + y) % 64) << 2) as u8, ((x % 32) << 3) as u8],
                _ => [((y * 40 % 1024) >> 2) as u8, (((x + y) * 13 % 1024) >> 2) as u8, ((x * 27 % 1024) >> 2) as u8],
            }
        };
        for y in 0..ht {
            for x in 0..w {
                let got = &px[(y * w + x) * 3..][..3];
                assert_eq!(got, at(x, y), "{name}: pixel ({x}, {y})");
            }
        }
        // jxrlib's first row is right; from the second on it is skewed
        let want = std::fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        assert_eq!(&px[..w * 3], &want[..w * 3], "{name}: row 0");
        assert_ne!(&px[w * 3..], &want[w * 3..], "{name}: jxrlib reads these right now: drop the exception");
    }
}

#[test]
fn every_dds_fixture() {
    every("dds_", Kind::Dds, 42, &[]);
}

#[test]
fn every_openexr_fixture() {
    // the header values OpenEXR reads past and the crate refuses, put right (exr_type_odd and the rest)
    every("exr_", Kind::Exr, 35, &["exr_unsorted.exr"]);
}

#[test]
fn the_exr_crate_refuses_what_openexr_reads_past() {
    // GATE1 1.4 item 31: OpenEXR reads a channel list not in name order; the crate refuses it
    let name = "exr_unsorted.exr";
    let e = fixture::expect(name);
    assert_eq!(e.at("how").str(), Some("OpenEXR via imagecodecs"), "Python reads it");
    let err = Store::open(&fixture::dir().join(name), PLENTY).err().unwrap();
    assert_eq!(err.kind, ErrorKind::Unreadable, "{err}");
    assert!(err.final_, "{err:?}");
    assert_eq!(
        err.to_string(),
        format!(
            "{}{}  imagecodecs: invalid: channel names are not sorted alphabetically",
            messages::unreadable_kind(Some("OpenEXR")),
            messages::READERS_SAID
        )
    );
}

#[test]
fn every_radiance_hdr_fixture() {
    every("rgbe_", Kind::Rgbe, 9, &[]);
}

#[test]
fn every_photoshop_fixture() {
    every("psd_", Kind::Psd, 30, &[]);
}

#[test]
fn every_pfm_and_pam_fixture() {
    every("pfm_", Kind::Pfm, 6, &[]);
    every("pam_", Kind::Pam, 8, &[]);
}

#[test]
fn every_icon_and_cursor_fixture() {
    every("ico_", Kind::Ico, 10, &[]);
    every("cur_", Kind::Cur, 2, &[]);
}

#[test]
fn every_pcx_fixture() {
    every("pcx_", Kind::Pcx, 16, &[]);
}

#[test]
fn a_picture_over_the_memory_is_pythons_too_big() {
    // A DXT1 header of 60,000 px a side and a few blocks: `_codec_header`'s
    // room check comes before the data's length is looked at. (Not a
    // make.py fixture: Python's words name the memory the PC has free.)
    let dir = std::env::temp_dir().join(format!("dfv-rare-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("huge.dds");
    let mut dds = b"DDS ".to_vec();
    for v in [124u32, 0x1007, 60_000, 60_000, 0, 0, 0] {
        dds.extend(v.to_le_bytes());
    }
    dds.extend([0u8; 44]);
    for v in [32u32, 4] {
        dds.extend(v.to_le_bytes());
    }
    dds.extend(b"DXT1");
    dds.extend([0u8; 20 + 16 + 4]);
    dds.extend([0x55u8; 512]);
    std::fs::write(&path, &dds).unwrap();
    let err = Store::open(&path, dfv_engine::Budget { ram: 16 << 30, workers: 8 }).err().unwrap();
    assert_eq!(err.kind, ErrorKind::TooBig, "{err:?}");
    assert!(err.reason.starts_with("This DDS picture is 60,000 x 60,000 px and needs about "), "{err}");
    assert!(err.reason.contains(" GB of memory to open, but only 9.6 GB can be spared"), "{err}");
    assert!(err.final_);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_dropped_kind_is_identified_and_told_so() {
    let list = fixture::named(&["drop_"]);
    assert!(list.len() >= 2, "{}", list.len());
    for (name, e) in &list {
        // (One that has its reader by now is that reader's tests' to check.)
        let kind = dfv_engine::identify(&fixture::dir().join(name)).unwrap();
        if kind.and_then(dfv_engine::kinds::of).is_some_and(|r| r.ready()) {
            continue;
        }
        let err = Store::open(&fixture::dir().join(name), PLENTY).err().unwrap_or_else(|| panic!("{name} opened"));
        assert!(err.reason.contains(messages::DROPPED_WORDS) && err.final_, "{name}: {err}");
        // The engine's kind is Python's, or for Pillow's kinds the one Pillow names.
        let ours = kind;
        match e.at("kind").str() {
            Some("pillow") => assert!(ours.is_some_and(|k| k.dropped()), "{name}: {ours:?}"),
            Some(k) => assert_eq!(ours.map(|o| o.as_str()), Some(k), "{name}"),
            None => panic!("{name}: Python did not identify it"),
        }
        let how = e.get("how").and_then(|h| h.str()).unwrap_or("-");
        if let Some(k) = ours.and_then(|k| k.display_name()) {
            assert_eq!(err.reason, messages::dropped_kind(k, k), "{name} ({how})");
        }
    }
}
