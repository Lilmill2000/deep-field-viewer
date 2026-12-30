//! Pictures of the kinds that others decode (AVIF, HEIC, JPEG XL, camera RAWs), made here so
//! large that they are read by rows in the memory each comes with (P6-W5d). A module by
//! itself, beside `pictures`, `raws` and `tiles`.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;

use dfv_engine::export::{self, formats, Request};
use dfv_engine::{Budget, Store};

use crate::{pictures, raws, tiles};

/// Each with too little for the picture and enough for its rows: AVIF in tiles and in one
/// piece, HEIC by this engine's two roads and by the system's codec (the odd crop), JPEG XL,
/// RAWs as the sensor gave them and in lossless JPEGs.
pub const ALL: &[(&str, u64)] = &[
    ("tiles.avif", 24 << 20), ("tiles_deep.avif", 24 << 20), ("tiles_clear.avif", 24 << 20), ("one.avif", 46 << 20),
    ("one_clear.avif", 79 << 20), ("one_deep.avif", 46 << 20), ("tiles.heic", 90 << 20), ("tiles_deep.heic", 90 << 20),
    ("tiles_odd.heic", 90 << 20), ("lossless.jxl", 46 << 20), ("lossy.jxl", 46 << 20), ("lossless_deep.jxl", 46 << 20),
    ("lossy_deep.jxl", 46 << 20), ("split.jxl", 46 << 20), ("photo.dng", 76 << 20), ("packed.dng", 76 << 20),
];

/// Grids of thousands of small tiles: the lists with a place for each tile are too large
/// for what is held back, so they have to be asked for (from some 2,700 tiles on in an AVIF
/// and 7,300 in a HEIC). For `no_memory.rs`.
pub const MANY: &[(&str, u64)] = &[("many.avif", 150 << 20), ("many.heic", 200 << 20)];

fn at(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(concat!("by_rows_", env!("CARGO_CRATE_NAME"))).join(name)
}

/// `ALL`, made anew by this version.
pub fn make() {
    std::fs::create_dir_all(at("")).unwrap();
    for (name, _) in ALL.iter().chain(MANY) {
        let _ = std::fs::remove_file(at(name));
        file(name);
    }
}

/// The picture `name` of `ALL` or `MANY`.
pub fn file(name: &str) -> PathBuf {
    let file = at(name);
    // (Not `exists`: that says "no" as well where the system can't look for want of memory. A
    // child under a limit then made the picture anew, and fell: Windows on Arm, 2026-12-29.)
    if !matches!(file.try_exists(), Ok(false)) {
        return file;
    }
    let new = at(&format!("{}{name}", std::process::id()));
    let fixture = |name: &str| std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures").join(name)).unwrap();
    let write = |bytes: &[u8]| std::fs::write(&new, bytes).unwrap();
    // (In one piece it has to be large, or its rows take no less than the picture held.)
    let (w, h) = if name == "one_clear.avif" { (3200, 4000) } else { (2400, 3600) };
    let saved = |key: &str, lossless, alpha, bits| {
        let from = new.with_extension("tif");
        std::fs::write(&from, pictures::tiff(&pictures::soft(w, h, alpha, bits), None, &Default::default())).unwrap();
        let ram = 6 << 30;
        let store = Store::open_to_save(&from, Budget { ram, workers: 8 }, Default::default()).unwrap();
        let req = Request { threads: 8, ram: Some(ram), lossless, ..Request::new(formats::save(key).unwrap()) };
        export::save(&Arc::new(store), &req, &new, &AtomicI32::new(0)).unwrap();
        std::fs::remove_file(&from).unwrap();
    };
    // (Windows' HEVC decoder takes 60 MB at least.)
    let (small, large) = ((2501, 4103), (3001, 5001));
    match name {
        "tiles.avif" => write(&tiles::repeated(&fixture("avif_grid.avif"), small, &[])),
        "tiles_deep.avif" => write(&tiles::repeated(&fixture("avif_grid_10.avif"), small, &[tiles::irot(1)])),
        "tiles_clear.avif" => write(&tiles::repeated(&fixture("avif_grid_alpha.avif"), small, &[])),
        "one.avif" => saved("avif", false, false, 8),
        "one_clear.avif" => saved("avif", false, true, 8),
        "one_deep.avif" => {
            // (Its opacity as the picture: grey. With colours it takes more than the picture held.)
            saved("avif", false, true, 16);
            let mut avif = std::fs::read(&new).unwrap();
            let place = |avif: &[u8], of: &[u8]| avif.windows(4).position(|w| w == of).unwrap();
            let at = place(&avif, b"pitm") + 9;
            assert_eq!(std::mem::replace(&mut avif[at], 3), 1);
            for of in [b"auxC", b"auxl"] {
                let at = place(&avif, of);
                avif[at..at + 4].copy_from_slice(b"none");
            }
            write(&avif);
        }
        "many.avif" => write(&tiles::repeated(&fixture("avif_grid.avif"), (60 * 136, 70 * 128), &[])),
        "many.heic" => write(&tiles::repeated(&fixture("heic_plain.heic"), (90 * 128, 100 * 96), &[])),
        "tiles.heic" => write(&tiles::repeated(&fixture("heic_plain.heic"), large, &[])),
        "tiles_deep.heic" => write(&tiles::repeated(&fixture("heic_deep.heic"), large, &[tiles::irot(3)])),
        "tiles_odd.heic" => write(&tiles::repeated(&fixture("heic_plain.heic"), large, &[tiles::clap(2999, 4999)])),
        "lossless.jxl" => saved("jxl", true, false, 8),
        "lossy.jxl" => saved("jxl", false, false, 8),
        "split.jxl" => {
            // (Its codestream in several boxes: the road by a scratch file.)
            saved("jxl", false, false, 8);
            let jxl = std::fs::read(&new).unwrap();
            let bare = if jxl.starts_with(&[0xFF, 0x0A]) { 0..jxl.len() } else {
                let at = jxl.windows(4).position(|w| w == b"jxlc").unwrap();
                let len = u32::from_be_bytes(jxl[at - 4..at].try_into().unwrap()) as usize;
                at + 4..if len == 0 { jxl.len() } else { at - 4 + len }
            };
            let bare = &jxl[bare];
            let parts: Vec<&[u8]> = bare.chunks(bare.len() / 5).collect();
            let boxes = parts.iter().enumerate().map(|(i, part)| {
                let last = u32::from(i + 1 == parts.len()) << 31;
                tiles::bx(b"jxlp", &[&(i as u32 | last).to_be_bytes()[..], part].concat())
            });
            let head = [tiles::bx(b"JXL ", b"\r\n\x87\n"), tiles::bx(b"ftyp", b"jxl \0\0\0\0jxl ")].concat();
            write(&[head, boxes.collect::<Vec<_>>().concat()].concat());
        }
        "lossless_deep.jxl" => saved("jxl", true, true, 16),
        "lossy_deep.jxl" => saved("jxl", false, false, 16),
        "photo.dng" => write(&raws::dng(4200, 3000, 1, false)),
        "packed.dng" => write(&raws::packed_dng(4200, 3000, (256, 128))),
        _ => unreachable!(),
    }
    std::fs::rename(&new, &file).unwrap();
    file
}
