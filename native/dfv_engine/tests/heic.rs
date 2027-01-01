//! HEIC (PHASE5_DESIGN 4.1, 4.2, P5-2 and P5-2b): the boxes `isobmff.rs`
//! reads, the header at open, and the pixels at load: the engine's own
//! (`small/heic.rs`), or Windows' HEIF codec's. Files of every other sort are in
//! `heic_kinds.rs`.
//!
//! - photo.heic from the bench corpus (a grid of 77 tiles of 512 x 512, no
//!   `colr`) and the same file with libvips' Display P3 profile put in a
//!   `colr prof` of the grid item (made here, in memory): the boxes, the
//!   header at open (no decode), the profile, and the pixels, the same for
//!   both. Skipped when the corpus is not on this PC. Both are compared
//!   with Python by `bench\engine_compare.py` (with the files
//!   `bench\make_heic_samples.py` makes).
//! - The engine's own pixels: the marks of P5-2b against Windows' codec's
//!   (`bench\heic_rule.py` has them for the harness), the same on any
//!   number of threads, turned and cropped as the boxes say.
//! - What the boxes foresee (`heif::heic_facts`) on small files built here:
//!   only what Windows' codec is known to give.
//! - A picture over the memory: Python's TooBig, at open, before Windows'
//!   codec is asked.
//! - Where nobody on the system decodes HEVC (P6-S4): the header all the same,
//!   and a refusal in words for the pixels.
//!
//! What needs Windows' codec runs on Windows only; the rest runs everywhere.
//!
//! `target/fixtures/colour/vips_p3.icc` comes from `make.py`.

mod common;

use std::fs;
use std::path::PathBuf;

use common::fixture;
use dfv_engine::isobmff::{Heif, Property};
#[cfg(windows)]
use dfv_engine::small::heic_strips::heic_rows;
#[cfg(windows)]
use dfv_engine::small::heif::heic_own;
use dfv_engine::small::heif::{heic_facts, HeicFacts};
use dfv_engine::small::hevc_decoder::{roads, Format};
use dfv_engine::small::heif_ready;
use dfv_engine::{messages, Budget, ErrorKind, Store};
#[cfg(windows)]
use dfv_engine::{small::wic, Look};

fn corpus_heic() -> Option<PathBuf> {
    let data = std::env::var_os("DFV_BENCH_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"));
    let p = data.join("corpus").join("open").join("photo_heic").join("photo.heic");
    p.is_file().then_some(p)
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-heic-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

// ---------------------------------------------------------------------------
// Box writing, for the files made here
// ---------------------------------------------------------------------------

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((8 + body.len()) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(body);
    v
}

fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = vec![version];
    b.extend_from_slice(&flags.to_be_bytes()[1..]);
    b.extend_from_slice(body);
    bx(kind, &b)
}

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

/// A body's boxes: (type, start of the box, end of the box).
fn children(d: &[u8], start: usize, end: usize) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut at = start;
    while at + 8 <= end {
        let size = u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize;
        assert!(size >= 8 && at + size <= end, "test files have plain box sizes");
        out.push((d[at + 4..at + 8].try_into().unwrap(), at, at + size));
        at += size;
    }
    out
}

fn find(list: &[([u8; 4], usize, usize)], kind: &[u8; 4]) -> (usize, usize) {
    list.iter().find(|c| &c.0 == kind).map(|c| (c.1, c.2)).unwrap_or_else(|| panic!("no {}", String::from_utf8_lossy(kind)))
}

fn grow(d: &mut [u8], at: usize, by: usize) {
    let size = u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize + by;
    d[at..at + 4].copy_from_slice(&(size as u32).to_be_bytes());
}

/// `data` with `prop` added to `ipco` and given to `item` (last in its
/// `ipma` list), the `iloc` offsets after `meta` moved on: the same edit as
/// `tests/fixtures/heif_edit.py`'s `add_properties`.
fn add_property(data: &[u8], prop: &[u8], item: u32, essential: bool) -> Vec<u8> {
    let top = children(data, 0, data.len());
    let (meta, meta_end) = find(&top, b"meta");
    let inner = children(data, meta + 12, meta_end);
    let (iprp, iprp_end) = find(&inner, b"iprp");
    let props = children(data, iprp + 8, iprp_end);
    let (ipco, ipco_end) = find(&props, b"ipco");
    let (ipma, ipma_end) = find(&props, b"ipma");
    let index = children(data, ipco + 8, ipco_end).len() + 1;
    // The new ipma: the same entries, `index` added to `item`'s.
    let version = data[ipma + 8];
    let wide = data[ipma + 11] & 1 != 0;
    let mut at = ipma + 12;
    let count = u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
    at += 4;
    let mut body = data[ipma + 8..ipma + 16].to_vec();
    for _ in 0..count {
        let id_len = if version < 1 { 2 } else { 4 };
        let id = data[at..at + id_len].iter().fold(0u32, |a, &b| a << 8 | b as u32);
        let n = data[at + id_len] as usize;
        let each = if wide { 2 } else { 1 };
        let list = &data[at + id_len + 1..at + id_len + 1 + n * each];
        body.extend_from_slice(&data[at..at + id_len]);
        if id == item {
            body.push(n as u8 + 1);
            body.extend_from_slice(list);
            if wide {
                body.extend_from_slice(&((index as u16) | if essential { 0x8000 } else { 0 }).to_be_bytes());
            } else {
                assert!(index < 128);
                body.push(index as u8 | if essential { 0x80 } else { 0 });
            }
        } else {
            body.push(n as u8);
            body.extend_from_slice(list);
        }
        at += id_len + 1 + n * each;
    }
    assert_eq!(at, ipma_end);
    // `body` starts with ipma's version and flags, as they were.
    let new_ipma = bx(b"ipma", &body);
    let delta = prop.len() + new_ipma.len() - (ipma_end - ipma);
    let mut out = Vec::with_capacity(data.len() + delta);
    // Rebuild: everything up to the end of ipco, the property, the boxes
    // between ipco and ipma, the new ipma, the rest.
    assert!(ipco_end <= ipma, "ipco comes before ipma");
    out.extend_from_slice(&data[..ipco_end]);
    out.extend_from_slice(prop);
    out.extend_from_slice(&data[ipco_end..ipma]);
    out.extend_from_slice(&new_ipma);
    out.extend_from_slice(&data[ipma_end..]);
    grow(&mut out, ipco, prop.len());
    grow(&mut out, iprp, delta);
    grow(&mut out, meta, delta);
    // iloc (before iprp in the files edited here): the file's data after meta moved on.
    let (iloc, _) = find(&inner, b"iloc");
    assert!(iloc < iprp, "iloc comes before iprp");
    let b = iloc + 8;
    let version = out[b];
    let (off, len) = ((out[b + 4] >> 4) as usize, (out[b + 4] & 15) as usize);
    let (base, idx) = ((out[b + 5] >> 4) as usize, if version >= 1 { (out[b + 5] & 15) as usize } else { 0 });
    assert!(base == 0 && (off == 4 || off == 8), "an iloc this test edits");
    let mut at = b + 6;
    let field = if version < 2 { 2 } else { 4 };
    let count = out[at..at + field].iter().fold(0usize, |a, &x| a << 8 | x as usize);
    at += field;
    for _ in 0..count {
        at += field; // item ID
        let method = if version >= 1 { out[at + 1] & 15 } else { 0 };
        at += if version >= 1 { 2 } else { 0 };
        at += 2; // data reference
        let n = u16::from_be_bytes([out[at], out[at + 1]]) as usize;
        at += 2;
        for _ in 0..n {
            at += idx;
            let v = out[at..at + off].iter().fold(0u64, |a, &x| a << 8 | x as u64);
            if method == 0 && v >= meta_end as u64 {
                let moved = (v + delta as u64).to_be_bytes();
                out[at..at + off].copy_from_slice(&moved[8 - off..]);
            }
            at += off + len;
        }
    }
    out
}

fn colr_prof(icc: &[u8]) -> Vec<u8> {
    bx(b"colr", &[b"prof".as_slice(), icc].concat())
}

// ---------------------------------------------------------------------------
// photo.heic
// ---------------------------------------------------------------------------

#[test]
fn photo_heic_boxes() {
    let Some(path) = corpus_heic() else {
        eprintln!("photo.heic not in the corpus: skipped");
        return;
    };
    let data = fs::read(&path).unwrap();
    let h = Heif::parse(&data).unwrap();
    assert_eq!(&h.brands[0], b"heic");
    assert_eq!(h.handler, *b"pict");
    let grid_id = h.primary.unwrap();
    let grid = h.grid(grid_id).unwrap().expect("a grid");
    assert_eq!((grid.rows, grid.columns, grid.width, grid.height), (7, 11, 5202, 3464));
    let tiles = h.references_from(b"dimg", grid_id);
    assert_eq!(tiles.len(), 77);
    for &t in &tiles {
        assert_eq!(&h.item(t).unwrap().kind, b"hvc1");
        assert_eq!(h.ispe(t), Some((512, 512)));
        let hv = h.hvcc(t).unwrap();
        assert_eq!((hv.chroma_format, hv.bit_depth_luma, hv.bit_depth_chroma, hv.length_size), (1, 8, 8, 4));
        assert_eq!(h.pixi(t), Some(&[8u8, 8, 8][..]));
        assert!(!h.item_data(t).unwrap().is_empty());
    }
    let colr = h.properties.iter().filter(|p| matches!(p, Property::Colr(_))).count();
    assert_eq!(colr, 0, "photo.heic has no colr");
    assert_eq!(h.icc(grid_id), None);
    assert!(!h.has_alpha(grid_id));
    assert_eq!(heic_facts(&h), Some(HeicFacts { width: 5202, height: 3464, tile_rows: Some(512) }));
}

#[test]
fn photo_heic_with_a_display_p3_profile() {
    let Some(path) = corpus_heic() else {
        eprintln!("photo.heic not in the corpus: skipped");
        return;
    };
    let p3 = fs::read(fixture::dir().join("colour").join("vips_p3.icc")).expect("vips_p3.icc: run make.py");
    let data = fs::read(&path).unwrap();
    let grid_id = Heif::parse(&data).unwrap().primary.unwrap();
    let with = add_property(&data, &colr_prof(&p3), grid_id, false);
    let h = Heif::parse(&with).unwrap();
    assert_eq!(h.icc(grid_id), Some(&p3[..]));
    assert_eq!(heic_facts(&h), Some(HeicFacts { width: 5202, height: 3464, tile_rows: Some(512) }));
    let p3_path = temp("photo_p3.heic");
    fs::write(&p3_path, &with).unwrap();

    // The header at open, before any decode; the pixels at load.
    for (path, icc) in [(&path, None), (&p3_path, Some(&p3))] {
        let store = Store::open(path, fixture::PLENTY).unwrap();
        let hd = store.header();
        assert_eq!((hd.width, hd.height, hd.turn, hd.bits, hd.grey), (5202, 3464, 1, 8, false));
        let nobody = roads(&[Format::PLAIN]).is_empty();
        // (On a Mac without a decoder for us ImageIO reads it.)
        assert_eq!(hd.how, if !nobody { "HEIC" } else if cfg!(target_os = "macos") { "HEIC via ImageIO" } else { "HEIC, its header only" });
        assert_eq!(hd.icc.as_ref(), icc);
        assert_eq!(hd.ppi, None);
    }
    if !heif_ready() {
        return;
    }
    let (plain_store, plain_px, _) = fixture::load(&path, fixture::PLENTY).unwrap();
    let (p3_store, p3_px, outcome) = fixture::load(&p3_path, fixture::PLENTY).unwrap();
    for store in [&plain_store, &p3_store] {
        let status = store.status();
        assert!((0..status.bands()).all(|b| status.band_done(b)));
    }
    assert_eq!(outcome.warning, None);
    assert_eq!(plain_px.len(), 5202 * 3464 * 3);
    assert!(plain_px == p3_px, "the profile changes no pixel");
    // A picture, not a black frame.
    assert!(plain_px.iter().step_by(4099).any(|&v| v > 16));
    let _ = fs::remove_file(&p3_path);
}

/// The P5-2 review: photo.heic with the Display P3 profile and then 4 zero
/// bytes, or a `free` box that claims 4096 bytes and has 100, lost its
/// profile (the whole parse failed on the bytes after `meta`). libheif keeps
/// it (Python shows it: 480 bytes, measured 2026-12-20), so it is kept here;
/// Windows' codec decodes such a file at open, as in Python, to the pixels it
/// gives photo.heic (within P5-2b's marks of the engine's own).
#[cfg(windows)]
#[test]
fn photo_heic_with_a_profile_and_damage_after_meta() {
    let Some(path) = corpus_heic() else {
        eprintln!("photo.heic not in the corpus: skipped");
        return;
    };
    let p3 = fs::read(fixture::dir().join("colour").join("vips_p3.icc")).expect("vips_p3.icc: run make.py");
    let data = fs::read(&path).unwrap();
    let grid_id = Heif::parse(&data).unwrap().primary.unwrap();
    let with = add_property(&data, &colr_prof(&p3), grid_id, false);
    let cut_free = [with.clone(), 4096u32.to_be_bytes().to_vec(), b"free".to_vec(), vec![0; 92]].concat();
    let pad4 = [with.clone(), vec![0; 4]].concat();
    let windows_px = windows(&data);
    for (name, file) in [("pad4", pad4), ("cut_free", cut_free)] {
        let h = Heif::parse(&file).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(h.icc(grid_id), Some(&p3[..]), "{name}");
        assert!(h.outside_meta.is_some(), "{name}");
        assert_eq!(heic_facts(&h), None, "{name}: decoded at open, as Python decodes it");
        let p = temp(&format!("photo_p3_{name}.heic"));
        fs::write(&p, &file).unwrap();
        let (store, px, outcome) = fixture::load(&p, fixture::PLENTY).unwrap();
        let hd = store.header();
        assert_eq!((hd.width, hd.height, hd.turn, hd.bits, hd.grey), (5202, 3464, 1, 8, false), "{name}");
        assert_eq!(hd.how, "HEIC via Windows codecs", "{name}");
        assert_eq!(hd.icc.as_ref(), Some(&p3), "{name}");
        assert_eq!(outcome.warning, None, "{name}");
        assert!(px == windows_px, "{name}: the pixels Windows' codec gives photo.heic");
        let _ = fs::remove_file(&p);
    }
}

/// P6-B1's look (`Store::look`) goes with the code that S4 moved: a picture
/// foreseen by its boxes is opened, one that Windows' codec has to decode for
/// that ends at the reader's check for room.
#[cfg(windows)]
#[test]
fn a_look_ends_before_windows_codec_decodes() {
    let told = |path: &std::path::Path| match Store::look(path, fixture::PLENTY).unwrap() {
        Look::Opened(store) => (store.header().width, store.header().height, 0),
        Look::Decodes(d) => (d.width, d.height, d.bytes / (u64::from(d.width) * u64::from(d.height))),
    };
    let jxr = fixture::dir().join("jxr_uint16_rgb.jxr");
    let store = Store::open(&jxr, fixture::PLENTY).unwrap();
    let hd = store.header();
    // Six bytes a pixel, three for the frame, and what jxr-native works in, much
    // for so small a picture. (Windows' codec would take 3 MB.)
    let (w, h, bytes) = told(&jxr);
    assert!((w, h) == (hd.width, hd.height) && (9 + 1..100).contains(&bytes), "{:?}", (w, h, bytes));
    let Some(path) = corpus_heic() else {
        eprintln!("photo.heic not in the corpus: skipped");
        return;
    };
    assert_eq!(told(&path), (5202, 3464, 0));
    let tail = temp("photo_tail.heic");
    fs::write(&tail, [fs::read(&path).unwrap(), vec![0; 4]].concat()).unwrap();
    // (Six, and the 60 MB that Windows' codec takes for itself.)
    assert_eq!(told(&tail), (5202, 3464, 9));
    let _ = fs::remove_file(&tail);
}

/// Windows' HEIF codec's pixels of a file, RGB.
#[cfg(windows)]
fn windows(data: &[u8]) -> Vec<u8> {
    let f = wic::decode(data, |_, _, _, _| Ok(())).unwrap();
    assert_eq!((f.channels, f.bits), (3, 8));
    f.samples
}

/// P5-2b's marks for the engine's own pixels against Windows' codec's
/// (`bench\heic_rule.py`; PHASE5_DESIGN 4.2, the decision of 2026-12-21).
#[cfg(windows)]
fn within_the_marks(ours: &[u8], theirs: &[u8], what: &str) {
    assert_eq!(ours.len(), theirs.len(), "{what}");
    let n = (ours.len() / 3) as f64;
    let (mut size, mut signed, mut over) = ([0u64; 3], [0i64; 3], 0u64);
    for (a, b) in ours.chunks_exact(3).zip(theirs.chunks_exact(3)) {
        let mut most = 0;
        for c in 0..3 {
            let d = i64::from(a[c]) - i64::from(b[c]);
            signed[c] += d;
            size[c] += d.unsigned_abs();
            most = most.max(d.abs());
        }
        over += u64::from(most > 4);
    }
    for c in 0..3 {
        assert!(size[c] as f64 / n <= 0.6, "{what}: a mean difference of {:.3} in channel {c}", size[c] as f64 / n);
        assert!((signed[c] as f64 / n).abs() <= 0.6, "{what}: a colour cast of {:.3} in channel {c}", signed[c] as f64 / n);
    }
    assert!(over as f64 / n <= 0.005, "{what}: {over} pixels over 4 levels");
}

/// `px` (rows of `w` pixels) turned a quarter anticlockwise.
#[cfg(windows)]
fn quarter(px: &[u8], w: usize) -> Vec<u8> {
    let h = px.len() / 3 / w;
    let mut out = Vec::with_capacity(px.len());
    for x in (0..w).rev() {
        for y in 0..h {
            out.extend_from_slice(&px[(y * w + x) * 3..][..3]);
        }
    }
    out
}

#[cfg(windows)]
#[test]
fn photo_heic_is_the_engines_own() {
    let Some(path) = corpus_heic() else {
        eprintln!("photo.heic not in the corpus: skipped");
        return;
    };
    let data = fs::read(&path).unwrap();
    let own = |data: &[u8], workers: usize| heic_own(data, workers, false).expect("the engine's own").unwrap();
    // A few rows at a time (`big`): the same pixels, by both.
    let by_rows = |data: &[u8], whole: &(usize, usize, Vec<u8>)| {
        let rows = heic_rows(data, 3, 0, 200).expect("read by rows").unwrap();
        assert!((rows.0, rows.1) == (whole.0, whole.1) && rows.2 == whole.2);
    };
    let by_windows = |data: &[u8], what: &str| {
        let (w, h, rows) = heic_rows(data, 3, 2, 200).expect("read by rows").unwrap();
        let whole = windows(data);
        assert_eq!(w * h * 3, whole.len(), "{what}");
        let off = rows.iter().zip(&whole).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(off == 0, "{what}: {off} levels off by Windows");
    };
    by_windows(&data, "photo.heic");
    let (w, h, px) = own(&data, 8);
    by_rows(&data, &(w, h, px.clone()));
    assert_eq!((w, h), (5202, 3464));
    within_the_marks(&px, &windows(&data), "photo.heic");
    // The same pixels on any number of threads, and in a store's frame.
    for workers in [1, 2, 3, 28] {
        assert!(own(&data, workers).2 == px, "{workers} workers");
    }
    let (store, loaded, _) = fixture::load(&path, fixture::PLENTY).unwrap();
    assert!(loaded == px && store.header().turn == 1);
    // Turned, mirrored and cropped: the same pixels in their places.
    let grid = Heif::parse(&data).unwrap().primary.unwrap();
    let with = |props: &[Vec<u8>]| props.iter().fold(data.clone(), |d, p| add_property(&d, p, grid, true));
    let turned = own(&with(&[bx(b"irot", &[1])]), 8);
    by_rows(&with(&[bx(b"irot", &[1])]), &turned);
    let (turn, mirror) = (|n| bx(b"irot", &[n]), |axis| bx(b"imir", &[axis]));
    for (k, props) in [
        vec![turn(1)],
        vec![turn(2)],
        vec![turn(3), mirror(1)],
        vec![mirror(0)],
        vec![mirror(0), turn(1)],
        vec![clap(5000, 2998)],
        vec![clap(5002, 3000), turn(1)],
        vec![clap(5000, 2998), turn(3), mirror(0)],
    ].iter().enumerate() {
        by_windows(&with(props), &format!("turned or cropped, {k}"));
    }
    let quarter_px = quarter(&px, w);
    assert!((turned.0, turned.1) == (h, w) && turned.2 == quarter_px);
    let mirrored = own(&with(&[bx(b"irot", &[1]), bx(b"imir", &[0])]), 8);
    let flipped: Vec<u8> = quarter_px.chunks_exact(3 * h).rev().flatten().copied().collect();
    assert!((mirrored.0, mirrored.1) == (h, w) && mirrored.2 == flipped);
    let cropped = own(&with(&[clap(5002, 3000)]), 8);
    by_rows(&with(&[clap(5002, 3000)]), &cropped);
    let part = |px: &[u8]| -> Vec<u8> { (232..3232).flat_map(|y| &px[(y * w + 100) * 3..(y * w + 5102) * 3]).copied().collect() };

    let part = part(&px);
    assert!((cropped.0, cropped.1) == (5002, 3000) && cropped.2 == part);
    // Left to Windows' codec: a crop from an odd column, a mirror before a
    // turn, a curve that is not sRGB's without a profile, a matrix of none.
    let left = |file: &[u8], what: &str| {
        assert!(heic_facts(&Heif::parse(file).unwrap()).is_some(), "{what}: foreseen all the same");
        assert!(heic_own(file, 8, false).is_none(), "{what}");
    };
    let nclx = |t: u8, m: u8| bx(b"colr", &[b"nclx".as_slice(), &[0, 1, 0, t, 0, m, 0x80]].concat());
    for props in [vec![clap(5000, 3000)], vec![bx(b"imir", &[0]), bx(b"irot", &[1])], vec![nclx(1, 6)], vec![nclx(13, 0)]] {
        left(&with(&props), &format!("{props:?}"));
    }
    // And a tile with a turn, mirror or crop of its own, whichever tile it
    // is: the picture is the one Windows' codec gives, that tile turned.
    let tiles = Heif::parse(&data).unwrap().references_from(b"dimg", grid);
    for (t, prop) in [(0, bx(b"irot", &[2])), (12, bx(b"irot", &[2])), (76, bx(b"imir", &[1])), (12, clap(510, 510))] {
        left(&add_property(&data, &prop, tiles[t], true), &format!("tile {t}: {prop:?}"));
    }
    let file = add_property(&data, &bx(b"irot", &[2]), tiles[12], true);
    let path = temp("photo_tile_irot2.heic");
    fs::write(&path, &file).unwrap();
    let (_, loaded, _) = fixture::load(&path, fixture::PLENTY).unwrap();
    let _ = fs::remove_file(&path);
    assert!(loaded == windows(&file), "a turned tile: Windows' codec's picture");
    // (Tile 12 is the second of the second row.)
    let tile = |px: &[u8]| -> Vec<u8> { (512..1024).flat_map(|y| px[(y * w + 512) * 3..(y * w + 1024) * 3].to_vec()).collect() };
    let turned: Vec<u8> = tile(&px).rchunks_exact(3).flatten().copied().collect();
    within_the_marks(&tile(&loaded), &turned, "tile 12, turned half round");
}

// ---------------------------------------------------------------------------
// Small files made here
// ---------------------------------------------------------------------------

/// An HEVC configuration record: 4:2:0 (chroma 1) at `bits`, no NAL units.
fn hvcc(chroma: u8, bits: u8) -> Vec<u8> {
    let mut v = vec![1, 1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x5d, 0xf0, 0, 0xfc];
    v.extend_from_slice(&[0xfc | chroma, 0xf8 | (bits - 8), 0xf8 | (bits - 8), 0, 0, 0x0f, 0]);
    bx(b"hvcC", &v)
}

/// A HEIF whose primary item 1 (`hvc1`) has `props` in this order, each
/// `(box, essential)`; with `alpha`, an item 2 that is its alpha picture.
fn small_heif(props: &[(Vec<u8>, bool)], alpha: bool) -> Vec<u8> {
    let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
    let hdlr = full(b"hdlr", 0, 0, &[vec![0; 4], b"pict".to_vec(), vec![0; 13]].concat());
    let pitm = full(b"pitm", 0, 0, &[0, 1]);
    let infe = |id: u8, hidden: u32| full(b"infe", 2, hidden, &[vec![0, id, 0, 0], b"hvc1".to_vec(), vec![0]].concat());
    let n = if alpha { 2 } else { 1 };
    let mut iinf_body = vec![0, n];
    iinf_body.extend(infe(1, 0));
    if alpha {
        iinf_body.extend(infe(2, 1));
    }
    let iinf = full(b"iinf", 0, 0, &iinf_body);
    let mut ipco_body = Vec::new();
    let mut one = Vec::new();
    for (i, (p, essential)) in props.iter().enumerate() {
        ipco_body.extend_from_slice(p);
        one.push((i as u8 + 1) | if *essential { 0x80 } else { 0 });
    }
    let mut ipma_body = vec![0, 0, 0, n, 0, 1, one.len() as u8];
    ipma_body.extend_from_slice(&one);
    let mut iref = Vec::new();
    if alpha {
        ipco_body.extend(full(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0"));
        ipma_body.extend_from_slice(&[0, 2, 1, props.len() as u8 + 1]);
        iref = full(b"iref", 0, 0, &bx(b"auxl", &[0, 2, 0, 1, 0, 1]));
    }
    let iprp = bx(b"iprp", &[bx(b"ipco", &ipco_body), full(b"ipma", 0, 0, &ipma_body)].concat());
    let meta = full(b"meta", 0, 0, &[hdlr, pitm, iinf, iref, iprp].concat());
    [ftyp, meta, bx(b"mdat", b"")].concat()
}

fn ispe(w: u32, h: u32) -> Vec<u8> {
    full(b"ispe", 0, 0, &u32s(&[w, h]))
}

fn clap(w: u32, h: u32) -> Vec<u8> {
    bx(b"clap", &u32s(&[w, 1, h, 1, 0, 1, 0, 1]))
}

fn facts(props: &[(Vec<u8>, bool)], alpha: bool) -> Option<HeicFacts> {
    let data = small_heif(props, alpha);
    heic_facts(&Heif::parse(&data).unwrap())
}

#[test]
fn the_boxes_foresee_only_what_windows_is_known_to_give() {
    let base = || vec![(ispe(64, 48), false), (hvcc(1, 8), true)];
    let size = |w, h| Some(HeicFacts { width: w, height: h, tile_rows: None });
    assert_eq!(facts(&base(), false), size(64, 48));
    // An alpha picture, 10 bits, or monochrome: decoded at open, as Python.
    assert_eq!(facts(&base(), true), None);
    assert_eq!(facts(&[(ispe(64, 48), false), (hvcc(1, 10), true)], false), None);
    assert_eq!(facts(&[(ispe(64, 48), false), (hvcc(0, 8), true)], false), None);
    assert_eq!(facts(&[(ispe(64, 48), false), (hvcc(1, 8), true), (full(b"pixi", 0, 0, &[3, 10, 10, 10]), false)], false), None);
    // Turned and mirrored: Windows gives the picture upright.
    let mut p = base();
    p.push((bx(b"irot", &[1]), true));
    assert_eq!(facts(&p, false), size(48, 64));
    p.push((bx(b"imir", &[0]), true));
    assert_eq!(facts(&p, false), size(48, 64));
    // A crop before the turn; not after it, and not two.
    let mut p = base();
    p.push((clap(41, 29), true));
    p.push((bx(b"irot", &[3]), true));
    assert_eq!(facts(&p, false), size(29, 41));
    let mut p = base();
    p.push((bx(b"irot", &[1]), true));
    p.push((clap(41, 29), true));
    assert_eq!(facts(&p, false), None);
    let mut p = base();
    p.push((clap(41, 29), true));
    p.push((clap(41, 29), true));
    assert_eq!(facts(&p, false), None);
    // A crop of half pixels or past the picture.
    let mut p = base();
    p.push((bx(b"clap", &u32s(&[81, 2, 29, 1, 0, 1, 0, 1])), true));
    assert_eq!(facts(&p, false), None);
    let mut p = base();
    p.push((bx(b"clap", &u32s(&[41, 1, 29, 1, 40, 1, 0, 1])), true));
    assert_eq!(facts(&p, false), None);
    // A property this reader doesn't know: fine unless essential.
    let mut p = base();
    p.push((bx(b"abcd", &[0; 4]), false));
    assert_eq!(facts(&p, false), size(64, 48));
    let mut p = base();
    p.push((bx(b"abcd", &[0; 4]), true));
    assert_eq!(facts(&p, false), None);
    // No size.
    assert_eq!(facts(&[(hvcc(1, 8), true)], false), None);
}

/// The means of red, green and blue, and FNV-1a of the RGB, from Windows' decoder and
/// this engine (2026-12-24): photo.heic, and the samples of bench/make_heic10_samples.py,
/// 10 bits in Display P3 and in PQ.
const KNOWN: [(&str, [f64; 3], u64); 4] = [
    ("corpus/open/photo_heic/photo", [83.5536, 80.5783, 78.5412], 0x39f8_b800_e97c_c07e),
    ("heic10/p3_10bit", [80.1655, 77.7236, 78.2137], 0x4970_9bd1_17e4_da2b),
    ("heic10/p3_10bit_grid", [79.5426, 78.8409, 77.9402], 0xb1b2_3330_2ab0_194e),
    ("heic10/pq_10bit", [81.4122, 76.6003, 77.3177], 0xd6b6_d842_a447_c31b),
];

/// Windows' decoder, macOS' and the bundled one give the same samples, so the pixels are
/// the same to the bit. Not so the system's libheif: with Ubuntu 24.04's libde265
/// (1.0.15) 63,013 of photo.heic's 18 million pixels are others (2026-12-24: 99 by more
/// than 2 levels, at most 7), and the PQ sample's means are 0.06 off; and ImageIO, on a Mac whose decoder is missing, has ways of its own.
/// There only the whole is held to it.
#[test]
fn the_same_on_every_system() {
    let data = std::env::var_os("DFV_BENCH_DATA").map(PathBuf::from);
    let data = data.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data"));
    for (name, means, hash) in KNOWN {
        let path = data.join(format!("{name}.heic"));
        if !path.is_file() || !heif_ready() {
            eprintln!("{name}: not there, or nobody decodes it: skipped");
            continue;
        }
        let (store, px, _) = fixture::load(&path, fixture::PLENTY).unwrap();
        let bits = store.header().bits;
        assert_eq!(bits, if name.contains("10") { 10 } else { 8 }, "{name}");
        let got = [0, 1, 2].map(|c| px.iter().skip(c).step_by(3).map(|&v| f64::from(v)).sum::<f64>() / (px.len() / 3) as f64);
        let off = got.iter().zip(means).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        #[cfg(target_os = "linux")]
        let exact = roads(&[Format::PLAIN])[0] != dfv_engine::small::hevc_decoder::Road::Libheif;
        #[cfg(not(target_os = "linux"))]
        let exact = !cfg!(target_os = "macos") || store.header().how == "HEIC";
        eprintln!("{name}: {got:?}, off by {off:.4}");
        if exact {
            let is = px.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
            assert_eq!(is, hash, "{name}: {is:016x}");
        } else {
            assert!(off < if cfg!(target_os = "macos") { 1.0 } else { 0.1 }, "{name}: {got:?} {means:?}");
        }
    }
}

/// P6-S4: what a system can't decode it tells of all the same, as far as
/// the boxes say it, and refuses in one plain sentence.
#[cfg(target_os = "linux")]
#[test]
fn where_nobody_decodes_heic_the_header_is_told_and_the_pixels_refused_in_words() {
    if heif_ready() {
        return;
    }
    let refused = |e: dfv_engine::Error| {
        assert!(e.kind == ErrorKind::Unreadable && e.final_, "{e:?}");
        assert_eq!(e.reason, messages::HEIC_NEEDS_LIBHEIF);
    };
    let path = temp("told.heic");
    fs::write(&path, small_heif(&[(ispe(64, 48), false), (hvcc(1, 8), true), (bx(b"irot", &[1]), true)], false)).unwrap();
    let store = Store::open(&path, fixture::PLENTY).unwrap();
    let hd = store.header();
    assert_eq!((hd.width, hd.height, hd.turn, hd.how.as_str()), (48, 64, 1, "HEIC, its header only"));
    refused(store.load(&store.frame().unwrap()).unwrap_err());
    // Ten bits: not foreseen, so it is refused at open.
    fs::write(&path, small_heif(&[(ispe(64, 48), false), (hvcc(1, 10), true)], false)).unwrap();
    refused(Store::open(&path, fixture::PLENTY).err().unwrap());
    // Not a word about anything else: a cut file, junk under the name.
    for bytes in [&b"\0\0\0\x18ftypheic\0\0\0\0heicmif1"[..], b"\0\0\0\x18ftypheic"] {
        fs::write(&path, bytes).unwrap();
        refused(Store::open(&path, fixture::PLENTY).err().unwrap());
    }
    let _ = fs::remove_file(&path);
}

#[test]
fn a_heic_over_the_memory_is_pythons_too_big_at_open() {
    let data = small_heif(&[(ispe(40_000, 30_000), false), (hvcc(1, 8), true)], false);
    let path = temp("big.heic");
    fs::write(&path, &data).unwrap();
    let budget = Budget { ram: 1 << 30, workers: 2 };
    let e = Store::open(&path, budget).err().expect("refused");
    assert_eq!(e.kind, ErrorKind::TooBig, "{e:?}");
    assert!(e.final_, "{e:?}");
    let room = (1u64 << 30) as f64 * dfv_engine::RAM_SHARE;
    assert_eq!(e.reason, messages::check_need("HEIC", 40_000, 30_000, 40_000.0 * 30_000.0 * 3.0, room));
    let heif = temp("big.heif");
    fs::write(&heif, &data).unwrap();
    let e = Store::open(&heif, budget).err().expect("refused");
    assert_eq!(e.reason, messages::check_need("HEIF", 40_000, 30_000, 40_000.0 * 30_000.0 * 3.0, room));
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(&heif);
}
