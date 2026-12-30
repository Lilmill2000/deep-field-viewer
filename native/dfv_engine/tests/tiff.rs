//! T14 and T15: TIFF (design §5.3), against the Python engine.
//!
//! - Every TIFF fixture written by `tests/fixtures/make.py` (into
//!   `native/target/fixtures/`) opened and loaded through `Store`: pixels
//!   exactly Python's `.rgb` (within 2 levels for JPEG pieces) and the facts
//!   and warning as `imaging.ImageStore` had them, or Python's own error
//!   text, whichever of Python's readers took it (its own strips, libvips,
//!   tifffile whole; P5-7); or, for what isn't read (WebP inside), words
//!   that say so rather than the "can't be opened" text.
//! - The cut TIFF's `incomplete` text; the planner's TIFF replacement rule;
//!   a damaged strip; a camera-named TIFF; `plain_tiff`.
//! - The LZW decoder against Python's pixels on every strip of the LZW
//!   fixtures, and (`#[ignore]`d: it runs the repository's Python) every
//!   codec against tifffile's own decompressors, strip by strip.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the fixture tests fail if the folder is missing.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::fixture::{self, Want};
use common::{sha256, Json, Parser};
use dfv_engine::tiff::ifd::{self, Numbers};
use dfv_engine::tiff::jpeg::{self as tiff_jpeg, JpegPage};
use dfv_engine::tiff::predictor;
use dfv_engine::tiff::strips::{self, Codec};
use dfv_engine::tiff::{lzw, plain_tiff, HOW_RAW};
use dfv_engine::{identify, messages, Budget, Error, ErrorKind, Kind, Outcome, Store};

const PLENTY: Budget = Budget { ram: 64 << 30, workers: 8 };

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

fn expect(name: &str) -> Json {
    let path = fixtures().join(format!("{name}.expect.json"));
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{} ({e}): run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py",
            path.display()
        )
    });
    Parser::parse(&text)
}

fn rgb(name: &str) -> Vec<u8> {
    fs::read(fixtures().join(format!("{name}.rgb"))).unwrap()
}

fn is_tiff(data: &[u8]) -> bool {
    data.len() >= 4 && matches!(&data[..4], b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+")
}

/// Every fixture that starts like a TIFF, with its expectations (the file
/// checked against the digest make.py wrote).
fn tiff_fixtures() -> Vec<(String, Json)> {
    let dir = fixtures();
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("no fixtures in {} ({e})", dir.display())) {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if name.ends_with(".expect.json") || name.ends_with(".rgb") || !dir.join(format!("{name}.expect.json")).exists() {
            continue;
        }
        if name.starts_with("wic_") {
            // T17's camera-RAW fixtures: TIFF underneath, but kind raw and
            // read by Windows' codecs; tests/wic.rs checks each of them.
            continue;
        }
        let data = fs::read(dir.join(&name)).unwrap();
        if !is_tiff(&data) {
            continue;
        }
        let e = expect(&name);
        assert_eq!(e.at("file_sha256").str(), Some(sha256(&data).as_str()), "{name}: fixture changed since make.py");
        out.push((name, e));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn load(path: &Path, budget: Budget) -> Result<(Store, Vec<u8>, Outcome), Error> {
    let store = Store::open(path, budget)?;
    let (mut frame, outcome) = store.load_frame()?;
    let px = frame.rows().to_vec();
    Ok((store, px, outcome))
}

/// A scratch folder of this test's own, emptied first.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv_t14_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Four inks and a fifth channel, alpha or a spot colour.
const FIVE: [&str; 2] = ["tif_cmyk_alpha.tif", "tif_cmyk_spot.tif"];

/// They have no note, turned or not; damaged, they have.
#[test]
fn a_fifth_channel_beside_the_inks_is_no_damage() {
    let dir = scratch("five");
    let path = dir.join("five.tif");
    for name in FIVE {
        let sound = fs::read(fixture::dir().join(name)).unwrap();
        let word = |at: usize| u16::from_le_bytes(sound[at..at + 2].try_into().unwrap()) as usize;
        let long = |at: usize| u32::from_le_bytes(sound[at..at + 4].try_into().unwrap()) as usize;
        let first = long(4);
        let entry = |tag: usize| (0..word(first)).map(|i| first + 2 + i * 12).find(|&at| word(at) == tag).unwrap();
        // (A strip's place and length lie in the entry itself where there is only one.)
        let value = |tag: usize| { let at = entry(tag); if long(at + 4) == 1 { long(at + 8) } else { long(long(at + 8)) } };
        let (strip, len) = (value(273), value(279));
        let (_, whole, outcome) = load(&fixture::dir().join(name), PLENTY).unwrap();
        assert_eq!(outcome.warning, None, "{name}");
        // Codes that can't be; a strip that ends too early; one that isn't there.
        let count = entry(279);
        let count = if long(count + 4) == 1 { count + 8 } else { long(count + 8) };
        let hurt = |at: usize, bytes: &[u8]| {
            let mut file = sound.clone();
            file[at..at + bytes.len()].copy_from_slice(bytes);
            fs::write(&path, file).unwrap();
            let got = load(&path, PLENTY);
            println!("{name}: {:?}", got.as_ref().map(|(_, px, outcome)| (px == &whole, outcome.warning.clone())));
            match got {
                Ok((_, px, outcome)) => assert!(outcome.warning.is_some() && px != whole, "{name}: {:?}", outcome.warning),
                Err(e) => assert!(e.reason.contains("damaged"), "{name}: {e}"),
            }
        };
        hurt(strip + len / 2, &vec![0xFF; len / 2]);
        hurt(count, &(len as u32 / 2).to_le_bytes());
        hurt(count, &0u32.to_le_bytes());
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn every_tiff_fixture_is_pythons() {
    // raw_like.nef is a camera RAW to both, refused in other words here
    // (P6-F10: `a_camera_named_tiff_is_a_raw_and_a_plain_one_is_read`).
    let mut list: Vec<_> = tiff_fixtures().into_iter().filter(|(n, _)| n != "raw_like.nef").collect();
    // Rows are missing here, and Python doesn't say it, or says that the whole
    // picture could still be read (P6-F6's review).
    let lost = [
        "tif_strip_short.tif", "tif_count_zero.tif", "tif_count_first_zero.tif", "tif_lzma_strips300_hole.tif",
        "tif_lzma_strips300_i16_hole.tif", "tif_lzma_strips300_f32_rgba_hole.tif",
    ];
    for name in lost {
        let Some((_, Json::Map(e))) = list.iter_mut().find(|(n, _)| n == name) else { panic!("{name}") };
        e.insert("warning".into(), Json::Str(messages::DAMAGED_PART.into()));
    }
    // Sound: Python's note is why libvips doesn't read them (P6-F20b, 25 Dec 2026; GATE1 1.4, 86).
    for name in FIVE {
        let Some((_, Json::Map(e))) = list.iter_mut().find(|(n, _)| n == name) else { panic!("{name}") };
        let why = "linear: vector must have 1 or 4 elements";
        assert!(matches!(e.insert("warning".into(), Json::Null), Some(Json::Str(w)) if w.contains(why)), "{name}");
    }
    let read = fixture::check_all(&list, Kind::Tiff, |name| {
        // Four inks libvips brings to RGB by a profile (InkSet 2 says the inks are others, shown as they are).
        let how = list.iter().find(|(n, _)| n == name).and_then(|(_, e)| e.get("how").and_then(|h| h.str()));
        if name.starts_with("tif_cmyk") && !name.contains("inkset2") && how == Some("TIFF via libvips") {
            return Want::Inks;
        }
        Want::Python { tolerance: if jpeg_fixture(name) { 2 } else { 0 } }
    });
    for must in [
        "tif_strip_none_p1.tif", "tif_strip_lzw_p1.tif", "tif_strip_lzw_p2.tif", "tif_strip_deflate_p1.tif",
        "tif_strip_deflate_p2.tif", "tif_strip_packbits_p1.tif", "tif_strip_packbits_p2.tif", "tif_tile_none_p1.tif",
        "tif_tile_lzw_p1.tif", "tif_tile_lzw_p2.tif", "tif_tile_deflate_p1.tif", "tif_tile_deflate_p2.tif",
        "tif_tile_packbits_p1.tif", "tif_tile_packbits_p2.tif", "tif_deflate32946_p2.tif", "tif_bigtiff_deflate_p2.tif",
        "tif_strips2_lzw_p2.tif", "tif_one_strip_none.tif", "tif_grey.tif", "tif_rgba.tif", "tif_rgba_premult.tif",
        "tif_rgb_extra0.tif", "tif_rgb16.tif", "tif_ppi300_icc.tif", "tif_ppi_cm.tif", "tif_cut60.tif",
        "tif_strip_short.tif", "tif_old_lzw.tif", "tif_two_pages.tif", "tif_next_ifd_past_end.tif", "tif_turn6.tif",
        "plain_tiff_named.nef",
        // P5-7: what libvips reads, the whole-TIFF read's new layouts, and libtiff's and tifffile's damage.
        "tif_palette1.tif", "tif_palette2_lzw.tif", "tif_palette4_full.tif", "tif_palette4_small_values.tif",
        "tif_palette_grey.tif", "tif_palette16.tif", "tif_palette_unsorted.tif", "tif_palette4.tif",
        "tif_palette_lzw.tif", "tif_turn2.tif", "tif_turn3.tif", "tif_turn4.tif", "tif_turn5.tif", "tif_turn7.tif",
        "tif_turn8.tif", "tif_turn6_unsorted.tif", "tif_grey4_turn4.tif", "tif_grey2_white.tif",
        "tif_bilevel_turn7.tif", "tif_bilevel_packbits.tif", "tif_grey16_white_turn5.tif", "tif_grey_alpha_turn2.tif",
        "tif_rgba16_assoc_turn8.tif", "tif_rgba_turn3_unassoc.tif", "tif_extra_turn3_assoc.tif",
        "tif_extra_planar_alpha.tif", "tif_planar_lzw16.tif", "tif_planar16_lzw16.tif", "tif_planar_raw.tif",
        "tif_planar16_raw.tif", "tif_ppi_unitless_turn6.tif", "tif_ppi_cm_turn2.tif", "tif_ycbcr_lzw.tif",
        "tif_jpeg_rgb_turn6.tif", "tif_jpeg_ycbcr_turn3.tif", "tif_jpeg_grey_turn8.tif", "tif_jpeg_ycbcr.tif",
        "tif_jpeg_grey_tables.tif", "tif_jpeg_grey_bad_first.tif", "tif_jpeg_grey_bad_strip.tif",
        "tif_jpeg_grey_cut_strip.tif", "tif_ojpeg_rgb.tif", "tif_ojpeg_grey.tif", "tif_tall_lzw.tif",
        "tif_missing_strips.tif", "tif_short_strip_turn6.tif", "tif_float24_grey.tif", "tif_float24_rgb_deflate.tif",
        "tif_old_lzw_wide.tif", "tif_rgb4.tif",
        // P5-7 review: byte counts and JPEG strips that are not the strips'.
        "tif_count_short.tif", "tif_count_last_short.tif", "tif_count_one_short.tif", "tif_count_one_zero.tif",
        "tif_count_zero.tif", "tif_count_first_zero.tif", "tif_count_long.tif", "tif_count_deflate_short.tif",
        "tif_count_deflate_huge.tif", "tif_count_tile_zero.tif", "tif_count_tile_deflate_zero.tif",
        "tif_count_tile_first_short.tif", "tif_count_tile_missing.tif", "tif_count_turn6_short.tif",
        "tif_count_huge_page.tif", "tif_jpeg_strip_short.tif", "tif_jpeg_strip_narrow.tif", "tif_jpeg_strip_tall.tif",
        "tif_jpeg_strip_last_tall.tif", "tif_jpeg_strip_last_huge.tif", "tif_jpeg_strip_last_cut.tif",
        "tif_jpeg_strip_16000_rows.tif", "tif_jpeg_strip_sampling_corrected.tif", "tif_jpeg_strip_sampling_wrong.tif",
        "tif_jpeg_strip_sampling_none.tif", "tif_jpeg_tile_sampling.tif", "tif_jpeg_tile_bad.tif",
        // P5-7 colour review: separated pages of every kind Python shows.
        "tif_cmyk_inkset2.tif", "tif_cmyk16_inkset2.tif", "tif_cmyk16_inkset2_five.tif", "tif_separated_1.tif",
        "tif_separated_3.tif", "tif_cmyk_float.tif", "tif_cmyk_half.tif", "tif_cmyk_i8.tif", "tif_cmyk_i16.tif",
        "tif_cmyk_u32.tif", "tif_cmyk_i32_unreadable_icc.tif", "tif_cmyk_float_alpha.tif", "tif_cmyk_jpeg_planar.tif",
        "tif_cmyk_jpeg_planar_inkset2.tif", "tif_cmyk_jpeg_planar_tile.tif", "tif_cmyk_jpeg_420.tif",
    ] {
        assert!(read.iter().any(|n| n == must), "{must} was not compared");
    }
    // T15's fixtures (make_tiff_t15): every one of them.
    let t15 = read.iter().filter(|n| t15_fixture(n)).count();
    assert!(t15 >= 190, "only {t15} of T15's TIFF fixtures were compared");
    // What Python reads with libvips is read here, not left for later.
    let by_vips = list
        .iter()
        .filter(|(n, e)| read.contains(n) && e.get("how").and_then(|h| h.str()) == Some(dfv_engine::tiff::VIPS_HOW))
        .count();
    assert!(by_vips >= 40, "only {by_vips} fixtures Python reads with libvips were compared");
}

/// A TIFF fixture with JPEG pieces.
fn jpeg_fixture(name: &str) -> bool {
    name.starts_with("tif_jpeg_") || name.starts_with("tif_ojpeg_")
}

/// Whether a fixture is one of make.py's T15 TIFFs.
fn t15_fixture(name: &str) -> bool {
    let index = fs::read_to_string(fixtures().join(format!("{name}.expect.json"))).unwrap();
    let note = Parser::parse(&index).at("note").str().unwrap_or("").to_string();
    !note.is_empty()
        && [
            "tif_ready_", "tif_linear_", "tif_u16_", "tif_u32_", "tif_extra_", "tif_zstd_", "tif_lzma_", "tif_palette",
            "tif_miniswhite", "tif_bilevel", "tif_cmyk", "tif_ycbcr", "tif_float_", "tif_bits", "tif_planar", "tif_f64_",
            "tif_u64_", "tif_map_", "tif_thin_", "tif_cut_", "tif_cut1_", "tif_fillorder2", "tif_jpeg_",
        ]
        .iter()
        .any(|p| name.starts_with(p))
}

#[test]
fn the_gate_layouts_take_the_paths_they_should() {
    let dir = fixtures();
    // As abell-3128: one uncompressed strip, plain reads.
    let store = Store::open(&dir.join("tif_one_strip_none.tif"), PLENTY).unwrap();
    assert_eq!((store.header().how.as_str(), store.header().band_h), (HOW_RAW, 128));
    // As fornax-a: 2-row LZW strips with predictor 2, 64 strips a band.
    let store = Store::open(&dir.join("tif_strips2_lzw_p2.tif"), PLENTY).unwrap();
    assert_eq!((store.header().how.as_str(), store.header().band_h), ("lzw TIFF", 128));
    // As galactic-center: BigTIFF, Adobe deflate, predictor 2, 128-row strips.
    let store = Store::open(&dir.join("tif_bigtiff_deflate_p2.tif"), PLENTY).unwrap();
    assert_eq!((store.header().how.as_str(), store.header().band_h), ("deflate TIFF", 128));
}

// -- Hand-built TIFFs ---------------------------------------------------------------------

/// A little-endian classic TIFF: header, the pieces' bytes, the arrays,
/// then one IFD with `tags` (code, type, values) plus the offsets and
/// counts (as LONG arrays under `offsets_tag` and `offsets_tag + 6`).
fn tiff_le(pieces: &[Vec<u8>], offsets_tag: u16, tags: &[(u16, u16, Vec<u32>)]) -> Vec<u8> {
    let mut f = b"II*\0\0\0\0\0".to_vec();
    let mut offsets = Vec::new();
    for p in pieces {
        offsets.push(f.len() as u32);
        f.extend_from_slice(p);
        if f.len() % 2 == 1 {
            f.push(0);
        }
    }
    let counts: Vec<u32> = pieces.iter().map(|p| p.len() as u32).collect();
    let counts_tag = if offsets_tag == 324 { 325 } else { 279 };
    let mut all: Vec<(u16, u16, Vec<u32>)> = tags.to_vec();
    all.push((offsets_tag, 4, offsets));
    all.push((counts_tag, 4, counts));
    all.sort_by_key(|t| t.0);
    // Arrays that don't fit in an entry go before the IFD.
    let mut fields = Vec::new();
    for (code, typ, values) in &all {
        let each = if *typ == 3 { 2 } else { 4 };
        let mut bytes = Vec::new();
        for v in values {
            if each == 2 {
                bytes.extend_from_slice(&(*v as u16).to_le_bytes());
            } else {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
        }
        let field = if bytes.len() <= 4 {
            let mut b = bytes.clone();
            b.resize(4, 0);
            b
        } else {
            let at = f.len() as u32;
            f.extend_from_slice(&bytes);
            at.to_le_bytes().to_vec()
        };
        fields.push((*code, *typ, values.len() as u32, field));
    }
    if f.len() % 2 == 1 {
        f.push(0);
    }
    let ifd = f.len() as u32;
    f[4..8].copy_from_slice(&ifd.to_le_bytes());
    f.extend_from_slice(&(fields.len() as u16).to_le_bytes());
    for (code, typ, count, field) in fields {
        f.extend_from_slice(&code.to_le_bytes());
        f.extend_from_slice(&typ.to_le_bytes());
        f.extend_from_slice(&count.to_le_bytes());
        f.extend_from_slice(&field);
    }
    f.extend_from_slice(&0u32.to_le_bytes());
    f
}

/// The usual tags of an 8-bit RGB picture in strips.
fn rgb_tags(w: u32, h: u32, rows_per: u32, compression: u32) -> Vec<(u16, u16, Vec<u32>)> {
    vec![
        (256, 4, vec![w]),
        (257, 4, vec![h]),
        (258, 3, vec![8, 8, 8]),
        (259, 3, vec![compression]),
        (262, 3, vec![2]),
        (277, 3, vec![3]),
        (278, 4, vec![rows_per]),
    ]
}

/// PackBits of `data` as literal runs only.
fn packbits(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for run in data.chunks(128) {
        out.push((run.len() - 1) as u8);
        out.extend_from_slice(run);
    }
    out
}

fn pattern(w: u32, h: u32) -> Vec<u8> {
    (0..w * h * 3).map(|i| (i * 13 % 251) as u8).collect()
}

#[test]
fn strips_that_share_no_handy_multiple_with_the_bands_go_by_rows() {
    // 33-row strips: lcm(33, 128) = 4224 > 4096, so bands of 128 rows, each
    // strip decoded for every band it touches.
    let (w, h, rps) = (37u32, 300u32, 33u32);
    let px = pattern(w, h);
    let row = w as usize * 3;
    let pieces: Vec<Vec<u8>> = (0..h.div_ceil(rps))
        .map(|s| {
            let (y0, y1) = ((s * rps) as usize, (h.min((s + 1) * rps)) as usize);
            packbits(&px[y0 * row..y1 * row])
        })
        .collect();
    let tmp = scratch("by_rows");
    let path = tmp.join("rows33.tif");
    fs::write(&path, tiff_le(&pieces, 273, &rgb_tags(w, h, rps, 32773))).unwrap();
    let (store, got, outcome) = load(&path, PLENTY).unwrap();
    assert_eq!((store.header().how.as_str(), store.header().band_h), ("packbits TIFF", 128));
    assert_eq!(outcome.warning, None);
    assert_eq!(got, px);
    // Tiles of 16 x 16 hanging over the right and bottom edges.
    let (tw, tl) = (16u32, 16u32);
    let across = w.div_ceil(tw);
    let mut tiles = Vec::new();
    for ty in 0..h.div_ceil(tl) {
        for tx in 0..across {
            let mut t = vec![0u8; (tw * tl * 3) as usize];
            for y in 0..tl {
                for x in 0..tw {
                    let (sy, sx) = (ty * tl + y, tx * tw + x);
                    if sy < h && sx < w {
                        let s = (sy * w + sx) as usize * 3;
                        let d = (y * tw + x) as usize * 3;
                        t[d..d + 3].copy_from_slice(&px[s..s + 3]);
                    }
                }
            }
            tiles.push(packbits(&t));
        }
    }
    let mut tags = rgb_tags(w, h, 0, 32773);
    tags.retain(|t| t.0 != 278);
    tags.push((322, 4, vec![tw]));
    tags.push((323, 4, vec![tl]));
    let path = tmp.join("tiles16.tif");
    fs::write(&path, tiff_le(&tiles, 324, &tags)).unwrap();
    let (store, got, _) = load(&path, PLENTY).unwrap();
    assert_eq!((store.header().how.as_str(), store.header().band_h), ("packbits TIFF", 128));
    assert_eq!(got, px);
    let _ = fs::remove_dir_all(&tmp);
}

/// A strip whose data goes on past its rows (a last one written at the full
/// RowsPerStrip, bytes of padding) shows its rows: libtiff doesn't look further.
/// Python refuses the 8-bit ones of these, and shows the others (P5-9).
#[test]
fn what_a_strip_holds_past_its_rows_is_not_looked_at() {
    let tmp = scratch("past_rows");
    let (w, h, rps) = (90u32, 70u32, 32u32);
    let zlib = |data: &[u8]| {
        // (Stored blocks.)
        let mut out = vec![0x78, 0x01];
        let mut left = data.chunks(60_000).peekable();
        while let Some(part) = left.next() {
            out.push(left.peek().is_none() as u8);
            out.extend_from_slice(&(part.len() as u16).to_le_bytes());
            out.extend_from_slice(&(!(part.len() as u16)).to_le_bytes());
            out.extend_from_slice(part);
        }
        let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), &v| {
            let a = (a + v as u32) % 65521;
            (a, (b + a) % 65521)
        });
        out.extend_from_slice(&(b << 16 | a).to_be_bytes());
        out
    };
    // (Bytes a sample, samples, SampleFormat.)
    for (size, spp, format) in [(4usize, 1usize, 3u32), (2, 1, 2), (1, 3, 1), (1, 1, 1), (2, 3, 1)] {
        let px: Vec<u8> = (0..(w * h) as usize * spp)
            .flat_map(|i| {
                let v = (i * 13 % 251) as f32;
                match (size, format) {
                    (4, _) => (v / 251.0).to_le_bytes().to_vec(),
                    (2, _) => ((v * 100.0) as u16).to_le_bytes().to_vec(),
                    _ => vec![v as u8],
                }
            })
            .collect();
        let row = w as usize * spp * size;
        let file = |codec: u32, past: usize, turn: u32| {
            let pieces: Vec<Vec<u8>> = px
                .chunks(row * rps as usize)
                .map(|strip| {
                    let mut strip = strip.to_vec();
                    strip.resize(if past == 0 { row * rps as usize } else { strip.len() + past }, 7);
                    if codec == 1 { strip } else if codec == 8 { zlib(&strip) } else { packbits(&strip) }
                })
                .collect();
            let mut tags = rgb_tags(w, h, rps, codec);
            tags.retain(|t| !matches!(t.0, 258 | 262 | 277));
            tags.extend([(258, 3, vec![size as u32 * 8; spp]), (262, 3, vec![if spp == 3 { 2 } else { 1 }]), (277, 3, vec![spp as u32])]);
            tags.extend([(274, 3, vec![turn]), (339, 3, vec![format; spp])]);
            tiff_le(&pieces, 273, &tags)
        };
        let shown = |codec: u32, past: usize, turn: u32| {
            let path = tmp.join("past.tif");
            fs::write(&path, file(codec, past, turn)).unwrap();
            let what = format!("{size} bytes, {spp} samples, codec {codec}, {past} past, turn {turn}");
            let (_, got, outcome) = load(&path, PLENTY).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            // (libtiff has a word on such PackBits, where it reads the file for libvips.)
            assert!(outcome.warning.as_ref().is_none_or(|w| codec == 32773 && turn == 6 && w.contains("Discarding")), "{what}: {:?}", outcome.warning);
            got
        };
        for turn in [1, 6] {
            let want = shown(1, 0, turn);
            assert!(want.iter().max().unwrap() - want.iter().min().unwrap() > 60);
            for codec in [8, 32773] {
                for past in [0, 3] {
                    assert!(shown(codec, past, turn) == want, "{size} bytes, {spp} samples, codec {codec}, {past} past, turn {turn}");
                }
            }
        }
        // One strip and no StripByteCounts: up to the file's end.
        for codec in [8, 32773] {
            let mut tags = rgb_tags(w, h, h, codec);
            tags.retain(|t| !matches!(t.0, 258 | 262 | 277));
            tags.extend([(258, 3, vec![size as u32 * 8; spp]), (262, 3, vec![if spp == 3 { 2 } else { 1 }]), (277, 3, vec![spp as u32])]);
            tags.push((339, 3, vec![format; spp]));
            let mut file = tiff_le(&[if codec == 8 { zlib(&px) } else { packbits(&px) }], 273, &tags);
            // (Tag 279 becomes one that nobody knows, which stays in its place.)
            let ifd = u32::from_le_bytes(file[4..8].try_into().unwrap()) as usize;
            let at = (ifd + 2..file.len()).step_by(12).find(|&at| file[at..at + 2] == 279u16.to_le_bytes()).unwrap();
            file[at..at + 2].copy_from_slice(&281u16.to_le_bytes());
            fs::write(tmp.join("none.tif"), file).unwrap();
            let (_, got, _) = load(&tmp.join("none.tif"), PLENTY).unwrap_or_else(|e| panic!("{size} bytes, {spp} samples, codec {codec}: {e:?}"));
            assert!(got == shown(1, 0, 1), "{size} bytes, {spp} samples, codec {codec}, no counts");
        }
    }
    let _ = fs::remove_dir_all(&tmp);
}

/// Separated pages (named in the P5-7 colour notes): an InkSet that is none
/// counts as none; what libvips makes in a way not followed the whole-TIFF read
/// shows, and what it doesn't take is refused for good (P5-9).
#[test]
fn separated_pages_that_libvips_reads_its_own_way() {
    let tmp = scratch("separated");
    let page = |bits: u32, samples: u32, more: &[(u16, u16, Vec<u32>)]| {
        let strip = vec![7u8; (4 * 4 * samples * bits / 8) as usize];
        let mut tags = rgb_tags(4, 4, 4, 1);
        tags.retain(|t| !matches!(t.0, 258 | 262 | 277));
        tags.extend([(258, 3, vec![bits; samples as usize]), (262, 3, vec![5]), (277, 3, vec![samples])]);
        tags.extend_from_slice(more);
        // (Planes apart: a strip each.)
        let pieces = if more.iter().any(|t| t.0 == 284) {
            strip.chunks(strip.len() / samples as usize).map(<[u8]>::to_vec).collect()
        } else {
            vec![strip]
        };
        tiff_le(&pieces, 273, &tags)
    };
    let open = |name: &str, data: &[u8]| {
        let path = tmp.join(name);
        fs::write(&path, data).unwrap();
        Store::open(&path, PLENTY)
    };
    let read = [
        ("cmyk.tif", page(8, 4, &[])),
        ("inkset1.tif", page(8, 4, &[(332, 3, vec![1])])),
        ("inkset2_long.tif", page(8, 4, &[(332, 4, vec![2])])),
        ("half.tif", page(16, 4, &[(339, 3, vec![3; 4])])),
        ("inkset_past_16_bits.tif", page(8, 4, &[(332, 4, vec![65538])])),
        ("inkset_of_two.tif", page(8, 4, &[(332, 3, vec![1, 1])])),
        ("four_inks_and_associated_alpha.tif", page(8, 5, &[(338, 3, vec![1])])),
    ];
    for (name, data) in &read {
        assert_eq!(open(name, data).unwrap_or_else(|e| panic!("{name}: {e}")).header().how, dfv_engine::tiff::VIPS_HOW, "{name}");
    }
    for (name, data) in [
        ("associated_alpha.tif", page(8, 4, &[(338, 3, vec![1])])),
        ("associated_alpha_inkset2.tif", page(8, 5, &[(332, 3, vec![2]), (338, 3, vec![1])])),
    ] {
        assert_eq!(open(name, &data).unwrap_or_else(|e| panic!("{name}: {e}")).header().how, "uncompressed TIFF read whole", "{name}");
    }
    for (name, data) in [
        ("half_planes_apart.tif", page(16, 4, &[(284, 3, vec![2]), (339, 3, vec![3; 4])])),
        ("64_bits.tif", page(64, 4, &[(339, 3, vec![3; 4])])),
    ] {
        let e = open(name, &data).err().unwrap_or_else(|| panic!("{name} was read"));
        assert!(e.final_, "{name}: {e}");
    }
    let _ = fs::remove_dir_all(&tmp);
}

/// The entry for `tag` in a classic little-endian TIFF's first IFD: where its value field is.
fn field_of(f: &[u8], tag: u16) -> usize {
    let ifd = u32::from_le_bytes(f[4..8].try_into().unwrap()) as usize;
    let entries = u16::from_le_bytes([f[ifd], f[ifd + 1]]) as usize;
    (0..entries)
        .map(|k| ifd + 2 + k * 12)
        .find(|&at| u16::from_le_bytes([f[at], f[at + 1]]) == tag)
        .map(|at| at + 8)
        .unwrap_or_else(|| panic!("no tag {tag}"))
}

/// Transparency that a pixel has no sample for (ExtraSamples, with as many
/// samples as there are colours) is none, whichever way the file is read; and
/// a pixel of no samples at all is no picture.
#[test]
fn a_pixel_has_no_more_samples_than_it_says() {
    let tmp = scratch("samples");
    for (name, how) in [
        ("tif_strip_none_p1.tif", HOW_RAW),
        ("tif_strip_deflate_p1.tif", "deflate TIFF"),
        ("tif_lzma_strips300.tif", "lzma TIFF"),
        ("tif_turn6.tif", dfv_engine::tiff::VIPS_HOW),
        ("tif_lzma_turn6.tif", "lzma TIFF read whole"),
    ] {
        let mut data = fs::read(fixtures().join(name)).unwrap();
        // (The last tag, ResolutionUnit, makes room for it.)
        let at = field_of(&data, 296);
        let path = tmp.join(name);
        for kind in [1u8, 2] {
            data[at - 8..at + 4].copy_from_slice(&[(338 & 255) as u8, 1, 3, 0, 1, 0, 0, 0, kind, 0, 0, 0]);
            fs::write(&path, &data).unwrap();
            let (store, px, outcome) = load(&path, PLENTY).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!((store.header().how.as_str(), outcome.warning), (how, None), "{name}");
            assert!(px == rgb(name), "{name}, ExtraSamples {kind}: other pixels");
        }
        let at = field_of(&data, 277);
        data[at..at + 2].fill(0);
        fs::write(&path, &data).unwrap();
        assert_eq!(load(&path, PLENTY).err().map(|e| e.kind), Some(ErrorKind::Damaged), "{name}");
    }
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn a_cut_tiff_gives_the_incomplete_text_with_its_numbers() {
    let tmp = scratch("cut");
    let (w, h) = (20u32, 40u32);
    let px = pattern(w, h);
    let row = w as usize * 3;
    let pieces: Vec<Vec<u8>> = (0..4).map(|s| packbits(&px[s * 10 * row..(s + 1) * 10 * row])).collect();
    let whole = tiff_le(&pieces, 273, &rgb_tags(w, h, 10, 32773));
    // Strips that lie past the end of the file (as a file cut short):
    // Python's _tiff_data_end is the furthest strip end.
    let mut far = whole.clone();
    let offsets = u32::from_le_bytes(far[field_of(&far, 273)..][..4].try_into().unwrap()) as usize;
    let counts = u32::from_le_bytes(far[field_of(&far, 279)..][..4].try_into().unwrap()) as usize;
    for k in 0..4 {
        far[offsets + 4 * k..offsets + 4 * k + 4].copy_from_slice(&(8 + 1000 * k as u32).to_le_bytes());
        far[counts + 4 * k..counts + 4 * k + 4].copy_from_slice(&600u32.to_le_bytes());
    }
    let path = tmp.join("past.tif");
    fs::write(&path, &far).unwrap();
    let e = Store::open(&path, PLENTY).err().unwrap();
    assert_eq!(e.kind, ErrorKind::Damaged);
    assert_eq!(e.reason, messages::incomplete("TIFF", far.len() as u64, 3608));
    assert!(e.reason.contains(" of the 3,608 bytes its header describes,"), "{}", e.reason);
    // An array of the IFD that lies past the end of the file (design §5.3).
    let mut built = whole.clone();
    let n = built.len() as u32;
    let at = field_of(&built, 273);
    built[at..at + 4].copy_from_slice(&(n + 100).to_le_bytes());
    let path = tmp.join("array_past.tif");
    fs::write(&path, &built).unwrap();
    let e = Store::open(&path, PLENTY).err().unwrap();
    assert_eq!(e.kind, ErrorKind::Damaged);
    assert_eq!(e.reason, messages::incomplete("TIFF", n as u64, n as u128 + 100 + 16));
    // The fixture cut at 60%: Python's own numbers (in every_tiff_fixture_...).
    let e = Store::open(&fixtures().join("tif_cut60.tif"), PLENTY).err().unwrap();
    assert!(e.reason.starts_with("This TIFF file is incomplete: it holds 76,318 of the 127,197 bytes"), "{e}");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn the_tiff_rule_names_what_the_reader_said() {
    let tmp = scratch("rule");
    let cases: [(&str, Vec<u8>, &str); 4] = [
        ("ifd_past_end.tif", [b"II*\0".to_vec(), 100_000u32.to_le_bytes().to_vec(), vec![0; 100]].concat(), "invalid offset to first page 100000"),
        ("ifd_zero.tif", [b"II*\0".to_vec(), 0u32.to_le_bytes().to_vec(), vec![0; 100]].concat(), "the TIFF file contains no pages"),
        ("tags_cut.tif", [b"II*\0".to_vec(), 8u32.to_le_bytes().to_vec(), 40u16.to_le_bytes().to_vec(), vec![1; 30]].concat(), "corrupted IFD structure"),
        ("no_entries.tif", [b"II*\0".to_vec(), 8u32.to_le_bytes().to_vec(), vec![0; 60]].concat(), "the TIFF's first page is 0 x 0 pixels"),
    ];
    for (name, data, said) in cases {
        let path = tmp.join(name);
        fs::write(&path, &data).unwrap();
        assert_eq!(identify(&path).unwrap(), Some(Kind::Tiff), "{name}");
        let e = Store::open(&path, PLENTY).err().unwrap();
        assert_eq!(e.kind, ErrorKind::Damaged, "{name}");
        assert_eq!(e.reason, messages::tiff_cant_open(said), "{name}");
        assert!(e.reason.starts_with("This TIFF file can't be opened: it is damaged, or it has not been completely saved or copied yet."));
        assert!(e.reason.ends_with(&format!("\n(What the reader said: {said})")), "{name}: {}", e.reason);
    }
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn a_damaged_strip_names_its_rows_and_a_damaged_first_strip_goes_to_libvips() {
    let tmp = scratch("strip");
    let name = "tif_strip_lzw_p2.tif";
    let good = fs::read(fixtures().join(name)).unwrap();
    let (offsets, _) = strip_table(&good);
    // Strip 3 (rows 97-128, 32-row strips) turned to 0xFF: a code not in the
    // table. Python: "the pixels from row 97 to row 128" (checked 2026-12-12).
    let mut bad = good.clone();
    for b in &mut bad[offsets[3] as usize..offsets[3] as usize + 200] {
        *b = 0xFF;
    }
    let path = tmp.join("lzw_bad_4th.tif");
    fs::write(&path, &bad).unwrap();
    let store = Store::open(&path, PLENTY).unwrap();
    assert_eq!(store.header().how, "lzw TIFF");
    let e = store.load_frame().err().unwrap();
    assert_eq!(e.kind, ErrorKind::Damaged);
    assert_eq!(e.reason, messages::tiff_piece_damaged(96, 32, 200));
    assert!(e.reason.starts_with("Part of this TIFF file is damaged: the pixels from row 97 to row 128 can't be decoded"));
    assert!(store.status().band_done(1) || !store.status().band_done(0));
    // The first strip damaged: the plan's probe fails. Python hands the file
    // to libvips, whose libtiff fails at the load; tifffile, reading it
    // whole, fails too: libtiff's words (Python's, 2026-12-21).
    let mut bad = good.clone();
    for b in &mut bad[offsets[0] as usize..offsets[0] as usize + 200] {
        *b = 0xFF;
    }
    let path = tmp.join("lzw_bad_first.tif");
    fs::write(&path, &bad).unwrap();
    let store = Store::open(&path, PLENTY).unwrap();
    assert_eq!(store.header().how, dfv_engine::tiff::VIPS_HOW);
    let e = store.load_frame().err().unwrap();
    assert_eq!((e.kind, e.reason.as_str()), (ErrorKind::Damaged, messages::damaged_said("Using code not yet in table").as_str()));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn what_is_not_read_is_not_called_damaged() {
    // LERC inside (Python: imagecodecs): final, with the reason, never the
    // TIFF rule's "can't be opened".
    let tmp = scratch("not_read");
    for name in ["tif_zstd_strips.tif", "tif_zstd_tall_strip.tif"] {
        let path = tmp.join(name);
        fs::write(&path, fixture::said_to_be_lerc(&fs::read(fixtures().join(name)).unwrap())).unwrap();
        let e = Store::open(&path, PLENTY).err().unwrap();
        assert!(e.final_, "{name}");
        assert_eq!(e.kind, ErrorKind::Unreadable, "{name}");
        assert_eq!(e.reason, messages::unreadable_kind(Some("TIFF")), "{name}");
        assert!(e.to_string().contains("compression 34887 (lerc)"), "{name}: {e}");
    }
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn jpeg_pieces_are_read_as_python_reads_them() {
    // Read by Python's own strip plan (imagecodecs' libjpeg-turbo, piece by
    // piece, no JPEGTables): within 2 levels, with Python's how.
    let dir = fixtures();
    let mut report = Vec::new();
    for name in [
        "tif_jpeg_grey.tif", "tif_jpeg_grey_tile.tif", "tif_jpeg_rgb_jfif.tif", "tif_jpeg_rgb_jfif_422_tile.tif",
        "tif_jpeg_rgb_444.tif", "tif_jpeg_rgb_plain.tif", "tif_jpeg_rgb_plain_tile.tif", "tif_jpeg_rgb_forced.tif",
        "tif_jpeg_rgb_jfif_adobe0.tif", "tif_jpeg_rgb_mixed.tif", "tif_jpeg_grey_jpegtables.tif",
        "tif_jpeg_grey_std_huffman.tif", "tif_ojpeg_grey.tif",
    ] {
        let e = expect(name);
        let (store, px, outcome) = load(&dir.join(name), PLENTY).unwrap_or_else(|err| panic!("{name}: {err}"));
        let how = e.at("how").str().unwrap();
        assert!(how == "jpeg TIFF" || how == "ojpeg TIFF", "{name}: Python's how is {how}");
        assert_eq!((store.header().how.as_str(), outcome.warning), (how, None), "{name}");
        let want = rgb(name);
        let worst = px.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        let off = px.iter().zip(&want).filter(|(a, b)| a != b).count();
        // (The JPEG limit is 2 levels; with libjpeg's IDCT, colour and, through
        // the two stages' code, upsampling, these are exact.)
        assert_eq!(worst, 0, "{name}: {worst} levels from Python");
        report.push(format!("{name}: max {worst}, {off} of {} bytes differ", px.len()));
    }
    println!("{}", report.join("
"));
    // Damage libjpeg-turbo draws over without an error (Python shows that
    // picture, no warning): drawn by libjpeg-turbo here too (P5-7), as
    // imagecodecs draws it.
    for name in ["tif_jpeg_grey_bad_strip.tif", "tif_jpeg_grey_cut_strip.tif"] {
        let (store, px, outcome) = load(&dir.join(name), PLENTY).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!((store.header().how.as_str(), outcome.warning), ("jpeg TIFF", None), "{name}");
        assert_eq!(expect(name).at("warning").str(), None, "{name}");
        assert_eq!(px, rgb(name), "{name}: Python's pixels");
    }
    // What libjpeg surely refuses (no SOI; no quantisation table, its
    // tables being only in JPEGTables): Python's own error, not left over.
    for name in ["tif_jpeg_grey_notjpeg_strip.tif", "tif_jpeg_grey_abbrev_4th.tif"] {
        let store = Store::open(&dir.join(name), PLENTY).unwrap();
        let err = store.load_frame().err().unwrap_or_else(|| panic!("{name} loaded"));
        assert_eq!(err.reason, messages::tiff_piece_damaged(48, 16, 120), "{name}");
        assert_eq!(Some(err.reason.as_str()), expect(name).at("error").str(), "{name}");
    }
    // The first piece can't be decoded: Python goes on to libvips (libtiff's
    // JPEG codec), and so does the engine (P5-7); abbreviated pieces (tables
    // in JPEGTables) and YCbCr pages likewise. An old-style JPEG page whose
    // pieces tifffile reads whole: the whole-TIFF read.
    for (name, how) in [
        ("tif_jpeg_grey_tables.tif", dfv_engine::tiff::VIPS_HOW),
        ("tif_jpeg_ycbcr.tif", dfv_engine::tiff::VIPS_HOW),
        ("tif_ojpeg_rgb.tif", "ojpeg TIFF read whole"),
    ] {
        let (store, px, _) = load(&dir.join(name), PLENTY).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!((store.header().how.as_str(), Some(how)), (how, expect(name).at("how").str()), "{name}");
        let worst = px.iter().zip(&rgb(name)).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 2, "{name}: {worst} levels from Python");
    }
    let name = "tif_jpeg_grey_bad_first.tif";
    let store = Store::open(&dir.join(name), PLENTY).unwrap();
    assert_eq!(store.header().how, dfv_engine::tiff::VIPS_HOW);
    let err = store.load_frame().err().unwrap_or_else(|| panic!("{name} loaded"));
    assert_eq!((err.kind, Some(err.reason.as_str())), (ErrorKind::Damaged, expect(name).at("error").str()), "{name}");
}

#[test]
fn a_camera_named_tiff_is_a_raw_and_a_plain_one_is_read() {
    let dir = fixtures();
    // NewSubfileType 1 under a .nef name: plain_tiff says no, so identify
    // says raw, which no planner reads (design §4.6). There is no sensor
    // data in it: both of RAW's readers refuse it, for good (P6-F10).
    // macOS' own codec, asked last there, shows the plain picture it is:
    // the pixels of plain_tiff_named.nef, which differs by that tag alone.
    let raw = dir.join("raw_like.nef");
    assert!(!plain_tiff(&raw));
    assert_eq!(identify(&raw).unwrap(), Some(Kind::Raw));
    match Store::open(&raw, PLENTY) {
        Ok(_) if cfg!(target_os = "macos") => {
            let (store, px, _) = load(&raw, PLENTY).unwrap();
            assert!(store.header().how.contains("ImageIO"), "{}", store.header().how);
            let want = rgb("plain_tiff_named.nef");
            assert_eq!(px.len(), want.len());
            let worst = px.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 2, "{worst} levels from the picture");
        }
        Ok(_) => panic!("raw_like.nef was read"),
        Err(e) => {
            assert!(e.final_);
            assert_eq!((e.kind, e.reason.as_str()), (ErrorKind::Unreadable, messages::unreadable_kind(Some("camera RAW")).as_str()));
            assert!(e.to_string().contains("\n  flashraw: "), "{e}");
            assert!(!cfg!(windows) || e.to_string().contains("\n  Windows codecs: "), "{e}");
        }
    }
    // A file of kind raw runs no planner at all (the planner's own tests
    // show it with a file that is not there).
    assert!(dfv_engine::planner::array_first(Kind::Raw));
    // An ordinary one-page TIFF under the same name is a TIFF.
    let plain = dir.join("plain_tiff_named.nef");
    assert!(plain_tiff(&plain));
    assert_eq!(identify(&plain).unwrap(), Some(Kind::Tiff));
    let (store, px, _) = load(&plain, PLENTY).unwrap();
    assert_eq!(store.header().how, HOW_RAW);
    assert_eq!(px, rgb("plain_tiff_named.nef"));
}

#[test]
fn plain_tiff_agrees_with_python() {
    // formats._plain_tiff on every TIFF fixture (the .venv's Python, 2026-12-12).
    let python = [
        ("plain_tiff_named.nef", true), ("raw_like.nef", false), ("tif_bigtiff_deflate_p2.tif", true),
        ("tif_cut60.tif", true), ("tif_deflate32946_p2.tif", true), ("tif_grey.tif", true),
        ("tif_next_ifd_past_end.tif", true), ("tif_old_lzw.tif", true), ("tif_one_strip_none.tif", true),
        ("tif_ppi300_icc.tif", true), ("tif_ppi_cm.tif", true), ("tif_rgb16.tif", true),
        ("tif_rgb_extra0.tif", true), ("tif_rgba.tif", true), ("tif_rgba_premult.tif", true),
        ("tif_strip_deflate_p1.tif", true), ("tif_strip_deflate_p2.tif", true), ("tif_strip_lzw_p1.tif", true),
        ("tif_strip_lzw_p2.tif", true), ("tif_strip_none_p1.tif", true), ("tif_strip_packbits_p1.tif", true),
        ("tif_strip_packbits_p2.tif", true), ("tif_strip_short.tif", true), ("tif_strips2_lzw_p2.tif", true),
        ("tif_tile_deflate_p1.tif", true), ("tif_tile_deflate_p2.tif", true), ("tif_tile_lzw_p1.tif", true),
        ("tif_tile_lzw_p2.tif", true), ("tif_tile_none_p1.tif", true), ("tif_tile_packbits_p1.tif", true),
        ("tif_tile_packbits_p2.tif", true), ("tif_turn6.tif", true), ("tif_two_pages.tif", false),
    ];
    let dir = fixtures();
    for (name, want) in python {
        assert_eq!(plain_tiff(&dir.join(name)), want, "{name}");
    }
    // Hand-built cases that Python answered the same way (2026-12-12):
    // garbage entries (skipped) and no entries are still one plain page.
    let tmp = scratch("plain");
    let garbage = [b"II*\0".to_vec(), 8u32.to_le_bytes().to_vec(), 3u16.to_le_bytes().to_vec(), vec![0xFF; 36], vec![0; 54]].concat();
    let none = [b"II*\0".to_vec(), 8u32.to_le_bytes().to_vec(), vec![0; 60]].concat();
    let past = [b"II*\0".to_vec(), 100_000u32.to_le_bytes().to_vec(), vec![0; 100]].concat();
    for (name, data, want) in [("garbage.tif", garbage, true), ("none.tif", none, true), ("past.tif", past, false)] {
        let path = tmp.join(name);
        fs::write(&path, &data).unwrap();
        assert_eq!(plain_tiff(&path), want, "{name}");
    }
    let _ = fs::remove_dir_all(&tmp);
}

// -- The LZW decoder against Python, strip by strip ---------------------------------------

/// The first IFD's piece offsets and counts.
fn strip_table(data: &[u8]) -> (Vec<u64>, Vec<u64>) {
    let src = &data;
    let lay = ifd::layout(src).unwrap();
    let first = ifd::first_ifd(src, lay).unwrap();
    let whole = |tags: [u16; 2]| {
        for t in tags {
            if let Numbers::Whole(v) = first.numbers(src, t).unwrap() {
                return v;
            }
        }
        panic!("no {tags:?}")
    };
    (whole([324, 273]), whole([325, 279]))
}

/// (width, height, samples, piece rows, piece width, tiled, predictor 2) of a fixture.
fn layout_of(data: &[u8]) -> (usize, usize, usize, usize, usize, bool, bool) {
    let src = &data;
    let lay = ifd::layout(src).unwrap();
    let first = ifd::first_ifd(src, lay).unwrap();
    let one = |t: u16, d: u64| match first.numbers(src, t).unwrap() {
        Numbers::Whole(v) => v[0],
        _ => d,
    };
    let (w, h, spp) = (one(256, 0) as usize, one(257, 0) as usize, one(277, 1) as usize);
    let tiled = first.has(322);
    let (rows, cols) = if tiled { (one(323, 0) as usize, one(322, 0) as usize) } else { (one(278, h as u64).min(h as u64) as usize, w) };
    (w, h, spp, rows, cols, tiled, one(317, 1) == 2)
}

#[test]
fn the_lzw_decoder_matches_python_on_every_strip_of_the_lzw_fixtures() {
    let dir = fixtures();
    let mut strips_seen = 0;
    for name in [
        "tif_strip_lzw_p1.tif", "tif_strip_lzw_p2.tif", "tif_strips2_lzw_p2.tif", "tif_tile_lzw_p1.tif",
        "tif_tile_lzw_p2.tif", "tif_grey.tif", "tif_ppi300_icc.tif",
    ] {
        let data = fs::read(dir.join(name)).unwrap();
        let want = rgb(name);
        let (w, h, spp, prow, pcol, tiled, p2) = layout_of(&data);
        let (offsets, counts) = strip_table(&data);
        let across = if tiled { w.div_ceil(pcol) } else { 1 };
        for i in 0..offsets.len() {
            let (y, x) = (i / across * prow, i % across * pcol);
            let rows = if tiled { prow } else { prow.min(h - y) };
            let piece = &data[offsets[i] as usize..(offsets[i] + counts[i]) as usize];
            let mut out = vec![0u8; rows * pcol * spp];
            let n = lzw::decode(piece, &mut out).unwrap_or_else(|e| panic!("{name} strip {i}: {e}"));
            assert_eq!(n, out.len(), "{name} strip {i}: decoded size");
            if p2 {
                predictor::undo(&mut out, rows, pcol, spp, 1);
            }
            for r in 0..rows.min(h - y) {
                for c in 0..pcol.min(w - x) {
                    let got = &out[(r * pcol + c) * spp..];
                    let px = &want[((y + r) * w + x + c) * 3..];
                    for k in 0..3 {
                        let v = got[if spp == 1 { 0 } else { k }];
                        assert_eq!(v, px[k], "{name} strip {i}, row {}, column {}", y + r, x + c);
                    }
                }
            }
            strips_seen += 1;
        }
    }
    assert!(strips_seen > 100, "{strips_seen}");
}

/// Every codec against tifffile's own decompressors on every piece of the
/// fixtures and on damaged copies (`tests/tiff_codecs.py`): the same bytes,
/// or both fail.
#[test]
#[ignore = "runs the repository's .venv Python (tifffile, imagecodecs)"]
fn every_codec_matches_tifffile_piece_by_piece() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
    let python = root.join(".venv").join("Scripts").join("python.exe");
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("tiff_codecs");
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("tiff_codecs.py");
    let status = std::process::Command::new(&python).arg(&script).arg(&out).arg(fixtures()).status().unwrap();
    assert!(status.success());
    let list = fs::read_to_string(out.join("cases.txt")).unwrap();
    let (mut checked, mut wrong, mut unsure) = (0, Vec::new(), 0);
    let (mut jpeg_cases, mut jpeg_near, mut deeper) = (0, 0, 0);
    for line in list.lines().filter(|l| !l.is_empty()) {
        let parts: Vec<&str> = line.split(' ').collect();
        let (n, codec, size) = (parts[0], parts[1], parts[2].parse::<usize>().unwrap());
        let data = fs::read(out.join(format!("{n}.in"))).unwrap();
        if codec == "jpeg" {
            // As _tiff_plan decodes a JPEG piece: the same samples (within the
            // JPEG limit), or both fail; never a failure here that
            // libjpeg-turbo reads (what zune-jpeg is unsure of goes to
            // libjpeg-turbo itself, P5-7).
            let k = |i: usize| parts[i].parse::<usize>().unwrap();
            let page = JpegPage { bands: k(5) as u8, force_rgb: k(6) == 1, tiled: k(7) == 1 };
            let mut buf = vec![0u8; size];
            let ours = tiff_jpeg::decode(page, &data, k(3), k(4), &mut Vec::new(), &mut buf);
            match (ours, fs::read(out.join(format!("{n}.out")))) {
                (Ok(()), Ok(b)) if b.len() == buf.len() => {
                    let worst = buf.iter().zip(&b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
                    if worst > 2 {
                        wrong.push(format!("case {n} (jpeg): {worst} levels from imagecodecs"));
                    } else if worst > 0 {
                        jpeg_near += 1;
                    }
                }
                (Ok(()), Ok(b)) => wrong.push(format!("case {n} (jpeg): {} bytes here, {} from tifffile", buf.len(), b.len())),
                (Ok(()), Err(_)) => wrong.push(format!(
                    "case {n} (jpeg): decoded here; tifffile: {}",
                    fs::read_to_string(out.join(format!("{n}.err"))).unwrap_or_default()
                )),
                // A bit flipped in the frame header's depth (8 to 12 here):
                // tifffile gives 16-bit samples, and Python puts their low
                // bytes in the picture, noise without a warning. Refused
                // here, on purpose (PHASE5_DESIGN 11, P5-7 review notes).
                (Err(e), Ok(b)) if b.len() == 2 * size && e == "a 12-bit JPEG in a piece of 8-bit samples" => deeper += 1,
                (Err(e), Ok(_)) => wrong.push(format!("case {n} (jpeg): failed here ({e}); tifffile decoded it")),
                (Err(_), Err(_)) => {}
            }
            jpeg_cases += 1;
            checked += 1;
            continue;
        }
        let codec = match codec {
            "lzw" => Codec::Lzw,
            "deflate" => Codec::Deflate,
            "packbits" => Codec::PackBits,
            "zstd" => Codec::Zstd,
            other => panic!("{other}"),
        };
        let mut buf = vec![0u8; size];
        let ours = strips::decode(codec, &data, &mut buf).map(|k| buf[..k].to_vec());
        let theirs = fs::read(out.join(format!("{n}.out")));
        match (ours, theirs) {
            (Ok(a), Ok(b)) if a == b => {}
            (Ok(a), Ok(b)) => wrong.push(format!("case {n} ({codec:?}): {} bytes here, {} from tifffile", a.len(), b.len())),
            (Err(_), Err(_)) => {}
            (Ok(a), Err(_)) => wrong.push(format!(
                "case {n} ({codec:?}): decoded {} bytes here; tifffile: {}",
                a.len(),
                fs::read_to_string(out.join(format!("{n}.err"))).unwrap_or_default()
            )),
            // Damage libzstd decodes to other bytes and ruzstd refuses: the
            // reader leaves those files to Python (see the test below).
            (Err(e), Ok(_)) if e.starts_with(strips::ZSTD_UNSURE) => unsure += 1,
            (Err(e), Ok(b)) => wrong.push(format!("case {n} ({codec:?}): failed here ({e}); tifffile gave {} bytes", b.len())),
        }
        checked += 1;
    }
    assert!(wrong.is_empty(), "{} of {checked} cases differ:
{}", wrong.len(), wrong.join("
"));
    assert!(checked > 200, "{checked}");
    assert!(unsure * 100 < checked, "{unsure} of {checked} cases are unsure ZSTD damage");
    println!(
"{checked} cases, {unsure} unsure ZSTD damage; JPEG: {jpeg_cases}, {jpeg_near} within 2 levels but not exact, {deeper} of 12 bits refused"
    );
    assert!(jpeg_cases > 100, "{jpeg_cases} JPEG cases");
    assert!(deeper * 100 < jpeg_cases, "{deeper} of {jpeg_cases} JPEG cases say 12 bits");
}

#[test]
fn zstd_damage_libzstd_may_read_is_damaged_without_the_flag() {
    // Flip bits in a strip of tif_zstd_strips.tif until ruzstd says the
    // literals don't add up (libzstd decodes some such strips to other
    // bytes, without an error): the load gives the damage text (PHASE5_DESIGN 4.8, row 23 of 6.1; P5-7).
    let path = fixtures().join("tif_zstd_strips.tif");
    let blob = fs::read(&path).unwrap();
    let store = Store::open(&path, PLENTY).unwrap();
    assert_eq!(store.header().how, "zstd TIFF");
    // The fourth strip: its offset and size from the file's own tags.
    let (offset, count) = strip_place(&blob, 3);
    let size = 16 * 176 * 3;
    let mut tried = 0;
    for at in offset..offset + count {
        for bit in 0..8 {
            let mut bad = blob.clone();
            bad[at] ^= 1 << bit;
            let mut out = vec![0u8; size];
            let Err(e) = strips::zstd(&bad[offset..offset + count], &mut out) else { continue };
            tried += 1;
            if !e.starts_with(strips::ZSTD_UNSURE) {
                continue;
            }
            let file = std::env::temp_dir().join(format!("dfv_t15_zstd_unsure_{}.tif", std::process::id()));
            fs::write(&file, &bad).unwrap();
            let err = load(&file, PLENTY).err().expect("a damaged strip loaded");
            let _ = fs::remove_file(&file);
            assert_eq!(err.kind, ErrorKind::Damaged);
            assert_eq!(err.reason, messages::tiff_piece_damaged(48, 16, 120));
            return;
        }
    }
    panic!("no flip of {tried} failing ones gave the unsure error");
}

/// Strip `i`'s offset and byte count in a little-endian classic TIFF.
fn strip_place(blob: &[u8], i: usize) -> (usize, usize) {
    let u16_at = |at: usize| u16::from_le_bytes([blob[at], blob[at + 1]]) as usize;
    let u32_at = |at: usize| u32::from_le_bytes(blob[at..at + 4].try_into().unwrap()) as usize;
    let ifd = u32_at(4);
    let (mut offset, mut count) = (None, None);
    for k in 0..u16_at(ifd) {
        let e = ifd + 2 + 12 * k;
        let (tag, kind, n, value) = (u16_at(e), u16_at(e + 2), u32_at(e + 4), u32_at(e + 8));
        let read = |j: usize| match (kind, n) {
            (3, 1) => u16_at(e + 8),
            (4, 1) => value,
            (3, _) => u16_at(value + 2 * j),
            _ => u32_at(value + 4 * j),
        };
        match tag {
            273 => offset = Some(read(i)),
            279 => count = Some(read(i)),
            _ => {}
        }
    }
    (offset.unwrap(), count.unwrap())
}

/// P5-7 review, a difference from Python kept on purpose: a tile of a page
/// libvips reads (stored turned here) that does not decode. libvips says
/// nothing and shows what its buffer held from the tile before; here the
/// tile is black past what was read, and the picture is said to be damaged.
#[test]
fn a_tile_that_does_not_decode_is_black_and_said_to_be_damaged() {
    const T: usize = 32;
    let dir = scratch("bad_tile");
    let tile = |k: usize| -> Vec<u8> { (0..T * T * 3).map(|i| 1 + ((i + k * 37) % 250) as u8).collect() };
    let whole: Vec<Vec<u8>> = (0..4).map(|k| packbits(&tile(k))).collect();
    let mut tags = rgb_tags(2 * T as u32, 2 * T as u32, 0, 32773);
    tags.retain(|t| t.0 != 278);
    tags.extend([(274, 3, vec![3]), (322, 4, vec![T as u32]), (323, 4, vec![T as u32])]);
    // Upside down: stored tile k is the picture's 3 - k, turned round.
    let stored = |px: &[u8], k: usize, y: usize, x: usize| -> [u8; 3] {
        let (sy, sx) = (2 * T - 1 - (k / 2 * T + y), 2 * T - 1 - (k % 2 * T + x));
        let at = (sy * 2 * T + sx) * 3;
        px[at..at + 3].try_into().unwrap()
    };
    // Tile 2 cut after 10 literal runs; not stored at all; whole.
    for (name, second, kept, warning) in [
        ("cut", whole[2][..10 * 129].to_vec(), 10 * 128, Some(dfv_engine::messages::DAMAGED_PART)),
        ("none", Vec::new(), 0, None),
        ("whole", whole[2].clone(), T * T * 3, None),
    ] {
        let mut pieces = whole.clone();
        pieces[2] = second;
        let path = dir.join(format!("{name}.tif"));
        fs::write(&path, tiff_le(&pieces, 324, &tags)).unwrap();
        let (store, px, outcome) = load(&path, PLENTY).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((outcome.how.as_str(), store.header().turn), (dfv_engine::tiff::VIPS_HOW, 3), "{name}");
        assert_eq!(outcome.warning.as_deref(), warning, "{name}");
        for k in 0..4 {
            let want = tile(k);
            for i in 0..T * T {
                let got = stored(&px, k, i / T, i % T);
                for c in 0..3 {
                    let w = if k == 2 && i * 3 + c >= kept { 0 } else { want[i * 3 + c] };
                    assert_eq!(got[c], w, "{name}: tile {k}, sample {}", i * 3 + c);
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
}
