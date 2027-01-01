//! T13: PNG (design §5.2) against the Python engine.
//!
//! - Every PNG fixture written by `tests/fixtures/make.py` (into
//!   `native/target/fixtures/`) opened and loaded through `Store`: pixels
//!   exactly Python's `.rgb`, and the facts (size, turn, bits, grey, ppi,
//!   ICC, how, warning, bands) as `imaging.ImageStore` had them. Python's
//!   `PNG via libvips` (an APNG named `.png`, a PNG stored turned) is
//!   `PNG via dfv_core` here (design §7).
//! - The damage rules: the cut PNG, the bad CRC, a damaged slab, a PNG
//!   dfv_core can't start on, the 20,000 x 20,000 claim in 1 KB.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the fixture tests fail if the folder is missing.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::{sha256, Json, Parser};
use dfv_engine::png::{read_png_slabs, HOW_ANY, HOW_SLABS};
use dfv_engine::{messages, Budget, ErrorKind, Kind, Outcome, Store};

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

/// Every fixture that starts like a PNG, with its expectations (the file
/// checked against the digest make.py wrote).
fn png_fixtures() -> Vec<(String, Json)> {
    let dir = fixtures();
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("no fixtures in {} ({e})", dir.display())) {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if name.ends_with(".expect.json") || name.ends_with(".rgb") || !dir.join(format!("{name}.expect.json")).exists() {
            continue;
        }
        let data = fs::read(dir.join(&name)).unwrap();
        if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
            continue;
        }
        let e = expect(&name);
        assert_eq!(e.at("file_sha256").str(), Some(sha256(&data).as_str()), "{name}: fixture changed since make.py");
        if e.at("kind").str() == Some("apng") {
            continue; // named .apng: Python's APNG reader (tests/rare.rs, P5-8)
        }
        out.push((name, e));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn load(path: &Path, budget: Budget) -> Result<(Store, Vec<u8>, Outcome), dfv_engine::Error> {
    let store = Store::open(path, budget)?;
    let (mut frame, outcome) = store.load_frame()?;
    let px = frame.rows().to_vec();
    Ok((store, px, outcome))
}

/// A scratch folder of this test's own, emptied first.
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv_t13_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// APNGs with transparency, which Python opens with libvips instead of dfv_core.
const SEEN_THROUGH: [&str; 8] = ["moving_1.png", "moving_200.png", "moving_bad.png", "moving_default.png", "moving_parts.png",
                                 "moving_passes.png", "moving_table.png", "moving_too_far.png"];

/// The native `how` for Python's (design §7).
fn native_how(py: &str) -> &str {
    match py {
        "PNG via libvips" => HOW_ANY,
        other => other,
    }
}

#[test]
fn every_png_fixture_is_exact_and_its_facts_match() {
    let dir = fixtures();
    let mut read = Vec::new();
    for (name, e) in png_fixtures() {
        if !e.at("error").is_null() {
            continue; // the size claim: see below
        }
        let (store, px, outcome) = load(&dir.join(&name), PLENTY).unwrap_or_else(|err| panic!("{name}: {err}"));
        let h = store.header();
        let how = native_how(e.at("how").str().unwrap());
        assert_eq!(h.how, how, "{name}: how");
        let warning = e.at("warning").str().map(str::to_string);
        assert_eq!(outcome, Outcome { warning: warning.clone(), how: how.into(), rows: h.height }, "{name}");
        assert_eq!(store.status().warning(), warning, "{name}: status warning");
        let n = |k: &str| e.at(k).num().unwrap_or_else(|| panic!("{name}: {k}"));
        assert_eq!((h.width as f64, h.height as f64), (n("width"), n("height")), "{name}: size");
        assert_eq!(h.turn as f64, n("turn"), "{name}: turn");
        assert_eq!(h.bits as f64, n("bits"), "{name}: bits");
        assert_eq!(&Json::Bool(h.grey), e.at("grey"), "{name}: grey");
        assert_eq!(h.ppi, e.at("ppi").num(), "{name}: ppi");
        assert_eq!(h.icc.as_ref().map_or(0, |i| i.len()) as f64, n("icc_len"), "{name}: icc length");
        assert_eq!(h.icc.as_deref().map(sha256).as_deref(), e.at("icc_sha256").str(), "{name}: icc");
        assert_eq!(&Json::Bool(h.streamable), e.at("streamable"), "{name}: streamable");
        assert_eq!((h.kind, h.top), (Kind::Png, 0), "{name}");
        assert_eq!(h.band_h as f64, n("band_h"), "{name}: band_h");
        let status = store.status();
        assert_eq!(status.bands() as f64, n("bands_done"), "{name}: bands");
        assert!((0..status.bands()).all(|b| status.band_done(b)), "{name}: bands done");
        assert_eq!(status.version(), status.bands() as u64 + 1, "{name}: version");
        assert!(status.error().is_none(), "{name}");
        let want = rgb(&name);
        assert_eq!(px.len(), want.len(), "{name}: frame size");
        // (GATE1 1.4, 80: libvips rounds down where it lays a see-through colour on the page.)
        let near = SEEN_THROUGH.contains(&name.as_str()) as u8;
        if let Some(first) = px.iter().zip(&want).position(|(a, b)| a.abs_diff(*b) > near) {
            panic!("{name}: differs from Python's pixels, first at byte {first} (row {})", first / (h.width as usize * 3));
        }
        read.push(name);
    }
    for must in [
        "png_rgb8.png", "png_rgb16.png", "png_rgba8.png", "png_rgba16.png", "png_palette_trns.png", "png_palette4.png",
        "png_grey1.png", "png_grey2.png", "png_grey4.png", "png_grey8.png", "png_grey16.png", "png_greya8.png",
        "png_adam7.png", "png_adam7_grey2.png", "png_exif_turn6.png", "png_dfv_slabs.png", "png_dfv_slabs_no_iend.png",
        "png_apng.png", "png_cut60.png", "png_bad_crc.png", "png_rgb8_ppi_icc.png",
        "png_iccp_name0.png", "png_iccp_name79.png", "png_iccp_name80.png", "png_iccp_after_plte.png",
        "png_iccp_after_odd_plte.png", "png_iccp_name0_then_p3.png", "png_iccp_junk_then_p3.png",
        "png_iccp_adobe_then_p3.png",
    ] {
        assert!(read.iter().any(|n| n == must), "{must} was not compared");
    }
}

#[test]
fn slab_files_take_the_slab_path_and_no_iend_does_not() {
    let dir = fixtures();
    let (store, _, _) = load(&dir.join("png_dfv_slabs.png"), PLENTY).unwrap();
    assert_eq!(store.header().how, HOW_SLABS);
    let info = read_png_slabs(&fs::read(dir.join("png_dfv_slabs.png")).unwrap()).unwrap().unwrap();
    assert_eq!(store.header().band_h, info.rows_per);
    assert_eq!(info.slabs.len(), store.status().bands());
    // Without IEND Python's read_png_slabs says None (dfv_core's scanner
    // would take it): any-PNG road.
    assert_eq!(read_png_slabs(&fs::read(dir.join("png_dfv_slabs_no_iend.png")).unwrap()).unwrap(), None);
    let (store, _, _) = load(&dir.join("png_dfv_slabs_no_iend.png"), PLENTY).unwrap();
    assert_eq!(store.header().how, HOW_ANY);
}

/// Adler-32 of `data`.
fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    b << 16 | a
}

/// A DFV slab PNG (dfSL version 2) of `w` x `h` pixels, `rows_per` rows a
/// slab, its deflate data in stored blocks (byte-aligned, as the writer's
/// full flushes are), and the RGB it holds.
fn slab_png(w: u32, h: u32, rows_per: u32) -> (Vec<u8>, Vec<u8>) {
    let px: Vec<u8> = (0..w * h * 3).map(|i| (i * 7 % 251) as u8).collect();
    let row = w as usize * 3;
    let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut f, b"IHDR", &ihdr);
    let mut dfsl = vec![2u8];
    dfsl.extend_from_slice(&rows_per.to_be_bytes());
    chunk(&mut f, b"dfSL", &dfsl);
    let mut all = Vec::new();
    let slabs = h.div_ceil(rows_per);
    for s in 0..slabs {
        let (y0, y1) = (s * rows_per, h.min((s + 1) * rows_per));
        let mut raw = Vec::new();
        for y in y0..y1 {
            raw.push(0); // filter: None
            raw.extend_from_slice(&px[y as usize * row..(y as usize + 1) * row]);
        }
        all.extend_from_slice(&raw);
        let mut z = if s == 0 { vec![0x78, 0x01] } else { Vec::new() };
        let blocks: Vec<&[u8]> = raw.chunks(65535).collect();
        for (i, b) in blocks.iter().enumerate() {
            let last = s + 1 == slabs && i + 1 == blocks.len();
            z.push(last as u8);
            z.extend_from_slice(&(b.len() as u16).to_le_bytes());
            z.extend_from_slice(&(!(b.len() as u16)).to_le_bytes());
            z.extend_from_slice(b);
        }
        chunk(&mut f, b"IDAT", &z);
    }
    chunk(&mut f, b"IDAT", &adler32(&all).to_be_bytes());
    chunk(&mut f, b"IEND", &[]);
    (f, px)
}

#[test]
fn a_damaged_slab_names_its_rows() {
    let tmp = scratch("slab");
    let (good, px) = slab_png(5, 300, 128);
    let info = read_png_slabs(&good).unwrap().unwrap();
    assert_eq!((info.rows_per, info.slabs.len()), (128, 3));
    // Whole, it is read slab by slab, exactly.
    let path = tmp.join("good_slabs.png");
    fs::write(&path, &good).unwrap();
    let (store, got, outcome) = load(&path, PLENTY).unwrap();
    assert_eq!((store.header().how.as_str(), store.header().band_h), (HOW_SLABS, 128));
    assert_eq!(outcome.warning, None);
    assert_eq!(got, px);
    // A byte in the middle of slab 1's data: its checksum fails.
    let mut bad = good.clone();
    let (at, len) = info.slabs[1];
    bad[(at + len / 2) as usize] ^= 0x55;
    let path = tmp.join("bad_slab.png");
    fs::write(&path, &bad).unwrap();
    let store = Store::open(&path, PLENTY).unwrap();
    assert_eq!(store.header().how, HOW_SLABS);
    let e = store.load_frame().err().unwrap();
    assert_eq!(e.kind, ErrorKind::Damaged);
    assert_eq!(e.reason, messages::png_slab_damaged(128, 256));
    assert!(e.reason.starts_with("Part of this PNG file is damaged: the pixels from row 129 to row 256 can't be decoded"));
    let status = store.status();
    assert!(status.band_done(0) && !status.band_done(1));
    assert_eq!(status.error().unwrap().reason, e.reason);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn the_cut_png_shows_its_top_rows_with_damaged_part() {
    let name = "png_cut60.png";
    let (store, px, outcome) = load(&fixtures().join(name), PLENTY).unwrap();
    assert_eq!(outcome.warning.as_deref(), Some(messages::DAMAGED_PART));
    assert_eq!(outcome.how, HOW_ANY);
    let want = rgb(name);
    let row = store.header().width as usize * 3;
    // The top rows, as far as the file goes, exactly; below them nothing.
    let good = px.chunks(row).zip(want.chunks(row)).take_while(|(a, b)| a == b && a.iter().any(|&v| v != 0)).count();
    assert!(good > 0, "no row at the top is Python's");
    assert!(px[good * row..].iter().all(|&v| v == 0), "rows below the damage are not cleared");
    assert_eq!(px, want);
}

#[test]
fn the_bad_crc_gives_damaged_read_with_the_words_in_parentheses() {
    let name = "png_bad_crc.png";
    let (store, px, outcome) = load(&fixtures().join(name), PLENTY).unwrap();
    let want = messages::damaged_read(messages::PNG_WARNED_SAID);
    assert_eq!(outcome.warning.as_deref(), Some(want.as_str()));
    assert!(want.starts_with("This file is slightly damaged (a checksum does not match, or its end is missing), but"));
    assert_eq!(store.status().warning().as_deref(), Some(want.as_str()));
    assert_eq!(px, rgb(name));
}

#[test]
fn the_huge_claim_is_damaged_before_any_allocation() {
    let path = fixtures().join("png_huge_claim.png");
    assert!(fs::metadata(&path).unwrap().len() <= 1024);
    let e = expect("png_huge_claim.png");
    // With almost no memory to spare, still Damaged (not TooBig): open
    // refuses the header before any planner, budget or frame.
    for budget in [PLENTY, Budget { ram: 1, workers: 1 }] {
        let err = Store::open(&path, budget).err().unwrap();
        assert_eq!(err.kind, ErrorKind::Damaged);
        assert_eq!(err.reason, messages::png_size_claim(20_000, 20_000));
        assert!(err.reason.contains("20,000 x 20,000 px"));
        assert_eq!(Some(err.reason.as_str()), e.at("error").str());
    }
}

#[test]
fn turned_png_is_upright_and_counts_its_scratch_frame() {
    let path = fixtures().join("png_exif_turn6.png");
    let (store, px, _) = load(&path, PLENTY).unwrap();
    assert_eq!((store.header().turn, store.header().width, store.header().height), (6, 157, 203));
    assert_eq!(px, rgb("png_exif_turn6.png"));
    // The frame and a stored-size frame of its own must fit in the share.
    let e = Store::open(&path, Budget { ram: 157 * 203 * 3 * 2, workers: 4 }).err().unwrap();
    assert_eq!(e.kind, ErrorKind::TooBig);
    assert!(e.reason.starts_with("This picture is 157 x 203 px, and its kind of file has to be unpacked whole"), "{}", e.reason);
}

/// PHASE4_DESIGN 6.5 (P4-10): `api::png_decode_file` (by name, what the
/// store now uses for a whole mapped file) gives what `api::png_decode` gives
/// from the file's mapping, on every PNG fixture: the same result (clean,
/// warned with the same words, or the same error and row count), pixels and
/// bands, on one thread and on several.
#[test]
fn png_decode_file_equals_the_mapped_decode_on_every_png_fixture() {
    use dfv_core::api;
    use std::sync::atomic::AtomicI32;
    let dir = fixtures();
    let cancel = AtomicI32::new(0);
    let mut compared = Vec::new();
    for (name, _) in png_fixtures() {
        let path = dir.join(&name);
        let mapped = dfv_engine::mapped::Mapped::open(&path, 64 << 30, "PNG").unwrap();
        assert!(mapped.is_mapped() || !cfg!(windows), "{name}: not mapped"); // (elsewhere a file this small is read)
        let Ok(probe) = api::png_probe(mapped.bytes()) else {
            continue; // no size to decode to (the store refuses it before any decode)
        };
        let (w, h) = (probe.width, probe.height);
        let stride = w as usize * 3;
        let Some(len) = stride.checked_mul(h as usize).filter(|&n| n <= 256 << 20) else {
            continue; // the size claim: refused before any decode (see the_huge_claim_is_damaged_before_any_allocation)
        };
        for threads in [1, 0] {
            let run = |by_name: bool| {
                let mut px = vec![0xA5u8; len];
                let mut bands = Vec::new();
                let mut on_band = |y0: u32, y1: u32| {
                    if y0 != y1 {
                        bands.push((y0, y1));
                    }
                    false
                };
                let done = if by_name {
                    api::png_decode_file(&path, &mut px, stride, w, h, [255, 255, 255], threads, 16, &cancel, &mut on_band)
                } else {
                    api::png_decode(mapped.bytes(), &mut px, stride, w, h, [255, 255, 255], threads, 16, &cancel, &mut on_band)
                };
                (done, px, bands)
            };
            let (want, got) = (run(false), run(true));
            assert_eq!(got.0, want.0, "{name}, threads {threads}: result");
            assert!(got.1 == want.1, "{name}, threads {threads}: the pixels differ");
            assert_eq!(got.2, want.2, "{name}, threads {threads}: bands");
        }
        compared.push(name);
    }
    for must in ["png_rgb8.png", "png_rgba16.png", "png_adam7.png", "png_palette_trns.png", "png_cut60.png", "png_bad_crc.png", "png_exif_turn6.png"] {
        assert!(compared.iter().any(|n| n == must), "{must} was not compared");
    }
}

#[test]
fn decode_threads_follow_the_room() {
    let path = fixtures().join("png_rgb8.png");
    let store = Store::open(&path, PLENTY).unwrap();
    assert_eq!(store.workers(), 8);
    // 400 MB free: (400 MB - frame) / 2 is about 190.7 MiB, room for 3
    // threads (152 MiB); 4 would need 192 MiB.
    let ram = 400_000_000u64;
    let store = Store::open(&path, Budget { ram, workers: 28 }).unwrap();
    let room = (ram as f64 - 203.0 * 157.0 * 3.0) * 0.5;
    assert_eq!(store.workers(), dfv_engine::png::png_decode_threads(room, 28));
    assert_eq!(store.workers(), 3);
}

#[test]
fn an_apng_named_apng_is_read_as_imagecodecs_reads_it() {
    // P5-8: the PNG module's decode of the default picture, named as
    // Python names it (imagecodecs' apng_decode, frame 0), with no profile,
    // resolution or turn; the same pixels as the file named .png gives.
    let tmp = scratch("apng");
    let path = tmp.join("anim.apng");
    fs::copy(fixtures().join("png_apng.png"), &path).unwrap();
    let store = Store::open(&path, PLENTY).unwrap();
    let h = store.header();
    assert_eq!((h.how.as_str(), h.kind, h.icc.is_none(), h.ppi, h.turn, h.streamable), ("APNG via imagecodecs", Kind::Apng, true, None, 1, false));
    let (mut frame, outcome) = store.load_frame().unwrap();
    assert_eq!(outcome.warning, None);
    let as_png = Store::open(&fixtures().join("png_apng.png"), PLENTY).unwrap();
    let (mut png_frame, _) = as_png.load_frame().unwrap();
    assert_eq!(frame.rows(), png_frame.rows());
    let _ = ErrorKind::Unreadable;
    let _ = fs::remove_dir_all(&tmp);
}

fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let mut crc = !0u32;
    for &b in tag.iter().chain(data) {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { 0xEDB8_8320 ^ (crc >> 1) } else { crc >> 1 };
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

#[test]
fn a_png_dfv_core_cant_start_on_is_damaged() {
    let tmp = scratch("start");
    // Pixel data that is not a zlib stream: no row can be read.
    let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut f, b"IHDR", &[0, 0, 0, 4, 0, 0, 0, 3, 8, 2, 0, 0, 0]);
    chunk(&mut f, b"IDAT", &[0xFF; 40]);
    chunk(&mut f, b"IEND", &[]);
    let path = tmp.join("garbage_idat.png");
    fs::write(&path, &f).unwrap();
    let store = Store::open(&path, PLENTY).unwrap();
    let e = store.load_frame().err().unwrap();
    assert_eq!(e.kind, ErrorKind::Damaged);
    assert!(e.final_);
    assert!(e.reason.starts_with("This PNG file"), "{}", e.reason);
    // A header dfv_core makes no sense of (colour type 5): at open.
    let mut f = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut f, b"IHDR", &[0, 0, 0, 4, 0, 0, 0, 3, 8, 5, 0, 0, 0]);
    chunk(&mut f, b"IDAT", &[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
    chunk(&mut f, b"IEND", &[]);
    let path = tmp.join("bad_header.png");
    fs::write(&path, &f).unwrap();
    let e = Store::open(&path, PLENTY).err().unwrap();
    assert_eq!((e.kind, e.final_), (ErrorKind::Damaged, true));
    assert_eq!(e.reason, messages::PNG_BAD_HEADER);
    let _ = fs::remove_dir_all(&tmp);
}

/// A PNG whose eXIf stands behind the picture data, as the standard allows, is
/// turned as one that has it before (P6-N4; 1.1.0 showed it as stored). So is
/// one of our own slab files that another program has turned since.
#[test]
fn an_exif_behind_the_pixels_turns_too() {
    let read = |path: &Path| {
        let store = Store::open(path, PLENTY).unwrap();
        let (h, w) = (store.header().height, store.header().width);
        let turn = store.header().turn;
        let (mut frame, _) = store.load_frame().unwrap();
        ((w, h, turn), store.header().how.clone(), frame.rows().to_vec())
    };
    let before = fixtures().join("png_exif_turn6.png");
    let file = fs::read(&before).unwrap();
    let at = file.windows(4).position(|t| t == b"eXIf").unwrap() - 4;
    let size = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize + 12;
    let (exif, end) = (&file[at..at + size], file.len() - 12);
    let path = std::env::temp_dir().join(format!("dfv_exif_behind_{}.png", std::process::id()));
    fs::write(&path, [&file[..at], &file[at + size..end], exif, &file[end..]].concat()).unwrap();
    let (want, got) = (read(&before), read(&path));
    assert_eq!((got.0, &got.1), (want.0, &want.1));
    assert_eq!(got.0.2, 6);
    assert!(got.2 == want.2);

    let slabs = fs::read(fixtures().join("png_dfv_slabs.png")).unwrap();
    let end = slabs.len() - 12;
    fs::write(&path, [&slabs[..end], exif, &slabs[end..]].concat()).unwrap();
    let (((w, h, _), how, px), turned) = (read(&fixtures().join("png_dfv_slabs.png")), read(&path));
    assert_eq!((how.as_str(), turned.1.as_str()), (HOW_SLABS, HOW_ANY));
    assert_eq!(turned.0, (h, w, 6));
    // (Its first row is the first column from below.)
    let (w, h) = (w as usize, h as usize);
    for x in 0..h {
        let from = ((h - 1 - x) * w) * 3;
        assert_eq!(turned.2[x * 3..x * 3 + 3], px[from..from + 3]);
    }
    fs::remove_file(&path).unwrap();
}
