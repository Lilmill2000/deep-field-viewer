//! T17 (SPEED_PLAN 1.7): Windows' codecs (`small/wic.rs`) against the Python
//! engine.
//!
//! - Every `wic_` fixture `tests/fixtures/make.py` writes (`make_wic_t17`),
//!   opened and loaded through `Store`: camera RAW (TIFFs a camera's name or
//!   tags keep from being plain TIFFs, which Windows' TIFF codec reads) and
//!   JPEG XR (P5-8: every layout, `rare/jxr.rs`) must give exactly Python's
//!   pixels and facts; what Python does not read
//!   must be needs_fallback, except a HEIC Windows can't read, which gets Python's
//!   words (`_unreadable("heif")`, PHASE5_DESIGN 4.2 and 6.1 row 12), and a
//!   picture over the memory, Python's TooBig (6.1 row 6).
//! - `wicraw/`: the step under `_read_wic` alone. For every file Windows
//!   reads, `wic::decode` must hand back exactly what `imagecodecs.wic_decode`
//!   does (shape, type, samples, container and layout names), or refuse a
//!   layout it does not follow; a file Windows refuses must fail here too.
//! - Nothing of COM, nor advapi32.dll (the Store check), is linked at
//!   start-up (loaded on first use).
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first. The corpus photos (photo.CR2, photo.heic) are compared with
//! `bench\engine_compare.py`; photo.heic's boxes are checked in `heic.rs`.
#![cfg(windows)]

mod common;

use std::fs;

use common::fixture::{self, Want};
use common::{sha256, Json, Parser};
use dfv_engine::small::wic;
use dfv_engine::{messages, Budget, ErrorKind, Kind, Store};

fn every(prefix: &str, kind: Kind, must: &[&str], later: &[&str]) {
    let list = fixture::named(&[prefix]);
    assert_eq!(list.len(), must.len() + later.len(), "{prefix}: {:?}", list.iter().map(|l| &l.0).collect::<Vec<_>>());
    for (name, e) in &list {
        if must.contains(&name.as_str()) {
            assert!(e.at("how").str().is_some_and(|h| h.ends_with("via Windows codecs")), "{name}: {:?}", e.at("how"));
        } else {
            assert!(later.contains(&name.as_str()), "{name} is in neither list");
        }
    }
    let read = fixture::check_all(&list, kind, |name| if must.contains(&name) { Want::Python { tolerance: 0 } } else { Want::Later });
    assert_eq!(read.len(), list.len());
}

#[test]
fn every_camera_raw_fixture() {
    every(
        "wic_raw_",
        Kind::Raw,
        &[
            "wic_raw_rgb.dng", "wic_raw_rgb.cr2", "wic_raw_grey.dng", "wic_raw_rgba.dng", "wic_raw_assoc.dng",
            "wic_raw_rgb16.dng", "wic_raw_grey16.dng", "wic_raw_bilevel.dng", "wic_raw_palette.dng",
            "wic_raw_subifd.nef", "wic_raw_odd.arw", "wic_raw_cut.dng",
            // All black, or nearly: Python takes the RGBA Windows makes of the inks for inks (`wic_pixels`).
            "wic_raw_cmyk.dng", "wic_raw_cmyka.dng",
        ],
        &[],
    );
}

#[test]
fn every_jpeg_xr_fixture() {
    // P5-8: every layout through Windows' codec (`rare/jxr.rs`), with
    // Python's pixels whichever of its decoders read it (Windows' for 8-bit
    // RGB, jxrlib for the rest); a file cut short is Damaged where Python
    // shows jxrlib's part of it (PHASE5_DESIGN 4.9's listed deviation).
    // The other layouts are in tests/rare.rs.
    let (cut, list): (Vec<_>, Vec<_>) = fixture::named(&["wic_jxr_"]).into_iter().partition(|(n, _)| n == "wic_jxr_cut.jxr");
    let by_windows: Vec<&str> =
        list.iter().filter(|(_, e)| e.at("how").str().is_some_and(|h| h.ends_with("via Windows codecs"))).map(|(n, _)| n.as_str()).collect();
    assert_eq!(by_windows, ["wic_jxr_odd.jxr", "wic_jxr_rgb.jxr", "wic_jxr_rgb_lossless.jxr"]);
    let read = fixture::check_all(&list, Kind::JpegXr, |_| Want::Python { tolerance: 0 });
    assert_eq!(read.len(), 5, "{read:?}");
    assert_eq!(cut.len(), 1);
    let err = Store::open(&fixture::dir().join(&cut[0].0), fixture::PLENTY).err().unwrap();
    assert_eq!(err.kind, ErrorKind::Damaged, "{err:?}");
    assert!(!err.needs_fallback && err.final_, "{err:?}");
}

#[test]
fn files_windows_cannot_read_are_left_for_later() {
    let list = fixture::named(&["wic_rawq_"]);
    assert_eq!(list.len(), 1);
    let (name, e) = &list[0];
    assert_eq!(e.at("kind").str(), Some(Kind::RawMaybe.as_str()), "{name}");
    assert!(e.at("error").str().is_some(), "{name}: Python read it");
    fixture::check_all(&list, Kind::RawMaybe, |_| Want::Later);
}

/// A HEIC Windows can't read: Python's words, with the Store check, and
/// Windows' own reason after them; no other reader (PHASE5_DESIGN 4.2 step
/// 3). Python's text also has libvips' line, which the engine cannot give
/// (libvips is not shipped, PHASE5_DESIGN 3.2; GATE1 1.4 #26).
#[test]
fn a_heic_windows_cannot_read_gets_pythons_words() {
    let list = fixture::named(&["wic_heic_"]);
    assert_eq!(list.len(), 1);
    let (name, e) = &list[0];
    assert_eq!(e.at("kind").str(), Some(Kind::Heif.as_str()), "{name}");
    assert_eq!(e.at("error_at").str(), Some("open"), "{name}");
    assert_eq!(e.at("error_type").str(), Some("Unreadable"), "{name}");
    let text = e.at("error").str().unwrap();
    let (reason, said) = text.split_once(messages::READERS_SAID).expect("Python's readers said something");
    let said: Vec<&str> = said.lines().map(str::trim).collect();
    let err = Store::open(&fixture::dir().join(name), fixture::PLENTY).err().expect("refused");
    assert_eq!(err.kind, ErrorKind::Unreadable, "{err:?}");
    assert!(!err.needs_fallback && !err.final_, "{err:?}");
    let have = wic::HEIF_PACKAGES.map(|(package, _)| wic::store_package(package));
    if have != [Some(true); 2] {
        assert_eq!(err.reason, messages::heic_unreadable(&have, &wic::HEIF_PACKAGES.map(|(_, name)| name)));
        return println!("this Windows has no HEIF and HEVC extensions: skipped");
    }
    assert_eq!(err.reason, reason);
    assert_eq!(err.said.len(), 1, "{err:?}");
    assert!(said.contains(&err.said[0].as_str()), "{:?} is not one of Python's {said:?}", err.said);
    assert!(err.said[0].starts_with("Windows codecs: "), "{err:?}");
    assert!(said.iter().all(|s| s.starts_with("libvips: ") || s.starts_with("Windows codecs: ")), "{said:?}");
}

/// Python's own words for the Store check (formats.py:1426-1439).
#[test]
fn heic_words_name_the_missing_extensions() {
    let names = wic::HEIF_PACKAGES.map(|(_, name)| name);
    let all = messages::heic_unreadable(&[Some(true), Some(true)], &names);
    assert!(all.starts_with("Windows' HEIF and HEVC extensions are installed but can't read this HEIC file"), "{all}");
    assert_eq!(
        messages::heic_unreadable(&[Some(true), Some(false)], &names),
        "This is a HEIC photo, which opens through Windows' own codecs. Install \"HEVC Video Extensions\" from the Microsoft Store, then open the file again."
    );
    assert_eq!(
        messages::heic_unreadable(&[None, None], &names),
        "This is a HEIC photo, which opens through Windows' own codecs. Install \"HEIF Image Extensions\" and \"HEVC Video Extensions\" from the Microsoft Store, then open the file again."
    );
}

#[test]
fn too_big_for_the_memory_is_pythons_too_big() {
    // 53 x 37 pixels at 3 bytes are 5,883 bytes; 60% of 5,000 is 3,000.
    let tight = Budget { ram: 5_000, workers: 2 };
    for (name, kind) in [("wic_raw_rgb.dng", "camera RAW"), ("wic_jxr_rgb.jxr", "JPEG XR")] {
        let e = Store::open(&fixture::dir().join(name), tight).err().unwrap_or_else(|| panic!("{name} opened"));
        assert_eq!(e.kind, ErrorKind::TooBig, "{name}: {e:?}");
        assert!(!e.needs_fallback && e.final_, "{name}: {e:?}");
        assert_eq!(e.reason, messages::check_need(kind, 53, 37, 5883.0, 3000.0), "{name}");
        assert!(Store::open(&fixture::dir().join(name), fixture::PLENTY).is_ok(), "{name}");
    }
}

/// The layouts `wic::target` must follow: one file of each.
const MUST_READ: [&str; 34] = [
    "bmp_32.bmp", "bmp_555.bmp", "bmp_565.bmp", "bmp_bilevel.bmp", "bmp_palette8.bmp", "bmp_rgb.bmp", "gif.gif",
    "ico.ico", "jpeg_grey.jpg", "jpeg_rgb.jpg", "jxr_grey.jxr", "jxr_grey16.jxr", "jxr_rgb.jxr", "jxr_rgb16.jxr",
    "jxr_rgba16.jxr", "png_bilevel.png", "png_grey.png", "png_grey16.png", "png_grey2.png", "png_grey4.png",
    "png_grey_alpha.png", "png_palette.png", "png_palette_trns.png", "png_rgb.png", "png_rgb16.png", "png_rgba.png",
    "png_rgba16.png", "tif_assoc.tif", "tif_grey.tif", "tif_rgb.tif", "tif_rgba.tif", "webp.webp", "tif_cmyk.tif",
    "jpeg_cmyk.jpg",
];

#[test]
fn wic_decode_as_imagecodecs() {
    let dir = fixture::dir().join("wicraw");
    let text = fs::read_to_string(dir.join("expect.json")).expect("wicraw/expect.json: run make.py");
    let Json::Map(expect) = Parser::parse(&text) else { panic!("expect.json") };
    let mut read = Vec::new();
    let mut refused = Vec::new();
    // (Windows Server comes without it.)
    let webp = wic::store_package("Microsoft.WebpImageExtension") == Some(true);
    for (name, e) in &expect {
        if name == "webp.webp" && !webp {
            println!("this Windows has no WebP extension: {name} skipped");
            continue;
        }
        let data = fs::read(dir.join(name)).unwrap();
        assert_eq!(e.at("file_sha256").str(), Some(sha256(&data).as_str()), "{name}: changed since make.py");
        let got = wic::decode(&data, |_, _, _, _| Ok(()));
        if let Some(err) = e.get("error").and_then(|j| j.str()) {
            match got {
                Err(wic::Failed::Hresult(_, hr)) => {
                    assert!(err.contains(&format!("HRESULT 0x{:08X}", hr as u32)), "{name}: {err} against 0x{:08X}", hr as u32)
                }
                Err(other) => panic!("{name}: imagecodecs said {err}; here {other}"),
                Ok(_) => panic!("{name}: imagecodecs failed ({err}) but this read it"),
            }
            continue;
        }
        match got {
            Ok(f) => {
                let shape: Vec<f64> = match e.at("shape") {
                    Json::List(v) => v.iter().map(|x| x.num().unwrap()).collect(),
                    _ => panic!("{name}: shape"),
                };
                let mine: Vec<f64> = if f.channels == 1 {
                    vec![f.height as f64, f.width as f64]
                } else {
                    vec![f.height as f64, f.width as f64, f.channels as f64]
                };
                assert_eq!(mine, shape, "{name}: shape");
                assert_eq!(Some(if f.bits == 16 { "uint16" } else { "uint8" }), e.at("dtype").str(), "{name}: dtype");
                assert_eq!(Some(f.family), e.at("format").str(), "{name}: format");
                assert_eq!(Some(f.layout.as_str()), e.at("pixelformat").str(), "{name}: pixelformat");
                assert_eq!(Some(sha256(&f.samples).as_str()), e.at("sha256").str(), "{name}: samples differ");
                read.push(name.clone());
            }
            Err(wic::Failed::NotPorted(why)) => refused.push(format!("{name} ({why})")),
            Err(other) => panic!("{name}: {other}"),
        }
    }
    for m in MUST_READ {
        assert!(m == "webp.webp" && !webp || read.iter().any(|r| r == m), "{m} was not read; refused: {refused:?}");
    }
    // Every layout refused is one this port leaves out on purpose.
    for r in &refused {
        assert!(["float", "pRGBA"].iter().any(|k| r.contains(k)), "refused: {r}");
    }
}

/// PE import table of a file: the DLL names.
fn imports(path: &std::path::Path) -> Vec<String> {
    let d = fs::read(path).unwrap();
    let u16_at = |o: usize| u16::from_le_bytes([d[o], d[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap()) as usize;
    let pe = u32_at(0x3c);
    let sections = u16_at(pe + 6);
    let opt = pe + 24;
    let table = opt + u16_at(pe + 20);
    let dirs = opt + if u16_at(opt) == 0x20b { 112 } else { 96 };
    let off = |rva: usize| -> usize {
        for i in 0..sections {
            let s = table + 40 * i;
            let (vs, va, rs, ro) = (u32_at(s + 8), u32_at(s + 12), u32_at(s + 16), u32_at(s + 20));
            if va <= rva && rva < va + vs.max(rs) {
                return rva - va + ro;
            }
        }
        panic!("rva {rva:#x} in no section")
    };
    let mut out = Vec::new();
    for (index, step, at) in [(1usize, 20usize, 12usize), (13, 32, 4)] {
        let rva = u32_at(dirs + 8 * index);
        if rva == 0 {
            continue;
        }
        let mut o = off(rva);
        loop {
            let name = u32_at(o + at);
            if name == 0 {
                break;
            }
            let n = off(name);
            let end = d[n..].iter().position(|&b| b == 0).unwrap();
            out.push(String::from_utf8_lossy(&d[n..n + end]).to_lowercase());
            o += step;
        }
    }
    out
}

#[test]
fn com_is_not_linked_at_start_up() {
    if option_env!("CARGO_PROFILE_RELEASE_LTO") == Some("off") {
        eprintln!("built without link-time optimization, which is what leaves these DLLs out: skipped");
        return;
    }
    let exe = std::path::Path::new(env!("CARGO_BIN_EXE_engine_bench"));
    let dlls = imports(exe);
    assert!(dlls.iter().any(|d| d == "kernel32.dll"), "{dlls:?}");
    for com in ["ole32.dll", "oleaut32.dll", "combase.dll", "windowscodecs.dll", "mfplat.dll", "advapi32.dll"] {
        assert!(!dlls.iter().any(|d| d == com), "{com} is linked: {dlls:?}");
    }
}
