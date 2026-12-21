//! The TIFF writer (PHASE2_DESIGN §5.3, §8.4) against the Python engine:
//! - the LZW encoder against `imagecodecs.lzw_encode` (after
//!   `imagecodecs.delta_encode(axis=-2)` where the case says so), byte for
//!   byte, on every `lzw/` case and every stream of the edges pack;
//! - `rational` against `tifffile.rational` (settings.json);
//! - whole files against tifffile's (`software=False`): classic and BigTIFF,
//!   one strip and several, StripByteCounts SHORT/LONG/LONG8, profiles
//!   inline and not, none (tiff/); the same bytes from a crop read in place
//!   and with 1 or 7 threads;
//! - the classic offset guard: past the limit, an error and no file;
//! - BigTIFF from `bigtiff_from`; a cancel before the start leaves no file.

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicI32;

use common::{sha256, Json, Parser};
use dfv_engine::export::geometry::View;
use dfv_engine::export::lzw;
use dfv_engine::export::tiff::{self, rational, Options, PASSED_4GB};
use dfv_engine::export::Refusal;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures").join("export")
}

fn load(name: &str) -> Json {
    let path = dir().join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(r"{} ({e}): run .venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make_export.py", path.display())
    });
    Parser::parse(&text)
}

fn list(j: &Json) -> &[Json] {
    match j {
        Json::List(v) => v,
        other => panic!("not a list: {other:?}"),
    }
}

fn num(j: &Json) -> f64 {
    j.num().unwrap_or_else(|| panic!("not a number: {j:?}"))
}

fn s(j: &Json) -> &str {
    j.str().unwrap_or_else(|| panic!("not a string: {j:?}"))
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dfv-export-tiff-{tag}-{}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

/// `delta_encode(arr, axis=-2)` of an array whose last axis is 3, row by row.
fn predicted(data: &[u8], shape: &[usize]) -> Vec<u8> {
    let row = shape[shape.len() - 2] * shape[shape.len() - 1];
    assert_eq!(shape[shape.len() - 1], 3);
    let mut out = vec![0u8; data.len()];
    for (src, dst) in data.chunks(row).zip(out.chunks_mut(row)) {
        lzw::predict_row(src, dst);
    }
    out
}

#[test]
fn lzw_like_imagecodecs() {
    let cases = load("lzw/index.json");
    let mut n = 0;
    for c in list(&cases) {
        let name = s(c.at("name"));
        let shape: Vec<usize> = list(c.at("shape")).iter().map(|v| num(v) as usize).collect();
        let raw = fs::read(dir().join("lzw").join(format!("{name}.in"))).unwrap();
        let want = fs::read(dir().join("lzw").join(format!("{name}.lzw"))).unwrap();
        assert_eq!(sha256(&want), s(c.at("lzw_sha256")), "{name}: fixture");
        let data = if c.at("delta") == &Json::Bool(true) { predicted(&raw, &shape) } else { raw };
        let mut got = Vec::new();
        lzw::encode(&data, &mut got);
        assert!(got == want, "{name}: {} bytes, imagecodecs {}", got.len(), want.len());
        // The same, row by row, through one encoder (as the strips are made).
        if c.at("delta") == &Json::Bool(true) && !data.is_empty() {
            let row = shape[shape.len() - 2] * 3;
            let mut e = lzw::Encoder::new();
            let mut rows = Vec::new();
            e.begin(&mut rows);
            for r in data.chunks(row) {
                e.push(r, &mut rows);
            }
            e.finish(&mut rows);
            assert!(rows == want, "{name}: row by row");
        }
        n += 1;
    }
    // The pack of short streams.
    let edges = load("lzw/edges.json");
    let inp = fs::read(dir().join("lzw").join("edges.in")).unwrap();
    let outp = fs::read(dir().join("lzw").join("edges.lzw")).unwrap();
    assert_eq!(sha256(&inp), s(edges.at("in_sha256")));
    assert_eq!(sha256(&outp), s(edges.at("lzw_sha256")));
    let (mut i, mut o) = (0usize, 0usize);
    let mut e = lzw::Encoder::new();
    for c in list(edges.at("cases")) {
        let v = list(c);
        let (len, alphabet, enc) = (num(&v[0]) as usize, num(&v[1]) as u32, num(&v[2]) as usize);
        let mut got = Vec::new();
        e.begin(&mut got);
        e.push(&inp[i..i + len], &mut got);
        e.finish(&mut got);
        assert!(got == outp[o..o + enc], "edges: {len} bytes of {alphabet} values: {} bytes, imagecodecs {enc}", got.len());
        i += len;
        o += enc;
        n += 1;
    }
    assert_eq!((i, o), (inp.len(), outp.len()));
    println!("{n} LZW streams byte-equal to imagecodecs.lzw_encode");
}

#[test]
fn rational_like_tifffile() {
    let settings = load("settings.json");
    let cases = list(settings.at("rational"));
    assert!(cases.len() >= 2000, "{} cases", cases.len());
    for c in cases {
        let v = list(c);
        let ppi = num(&v[0]);
        let want = list(&v[1]);
        let want = (num(&want[0]) as u32, num(&want[1]) as u32);
        assert_eq!(rational(ppi), Some(want), "rational({ppi:?})");
    }
    for (ppi, want) in [(72.4, (362, 5)), (300.0, (300, 1)), (1000.0 / 3.0, (1000, 3)), (2.54, (127, 50)), (0.0, (0, 1))] {
        assert_eq!(rational(ppi), Some(want), "{ppi}");
    }
    println!("{} values equal to tifffile.rational", cases.len());
}

fn read_icc(name: &str, has: bool) -> Option<Vec<u8>> {
    has.then(|| fs::read(dir().join("tiff").join(format!("{name}.icc"))).unwrap())
}

#[test]
fn files_like_tifffile() {
    let cases = load("tiff/index.json");
    let folder = scratch("files");
    let cancel = AtomicI32::new(0);
    let mut n = 0;
    for c in list(&cases) {
        let name = s(c.at("name"));
        let (w, h) = (num(c.at("width")) as u32, num(c.at("height")) as u32);
        let rows = num(c.at("rows_per_strip")) as u32;
        let big = c.at("bigtiff") == &Json::Bool(true);
        let ppi = num(c.at("ppi"));
        let icc = read_icc(name, c.at("icc") == &Json::Bool(true));
        let raw = fs::read(dir().join("tiff").join(format!("{name}.raw"))).unwrap();
        let want = fs::read(dir().join("tiff").join(format!("{name}.tif"))).unwrap();
        assert_eq!(sha256(&want), s(c.at("sha256")), "{name}: fixture");
        let options = Options { bigtiff: big, rows_per_strip: rows, classic_limit: u32::MAX as u64 };
        let view = View { data: &raw, stride: w as usize * 3, w, h };
        for threads in [1usize, 7] {
            let out = folder.join(format!("{name}-{threads}.tif"));
            let bytes = tiff::write_with(&out, &view, icc.as_deref(), ppi, threads, &options, &cancel)
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let got = fs::read(&out).unwrap();
            assert_eq!(bytes, got.len() as u64, "{name}");
            if got != want {
                let at = got.iter().zip(&want).position(|(a, b)| a != b).unwrap_or(got.len().min(want.len()));
                panic!("{name} ({threads} threads): {} bytes, tifffile {}; first difference at {at}", got.len(), want.len());
            }
            fs::remove_file(&out).unwrap();
        }
        // A crop read in place: the picture inside a wider, taller one.
        let (pw, ph, x0, y0) = (w as usize + 5, h as usize + 3, 3usize, 2usize);
        let mut padded = vec![0xA5u8; pw * ph * 3];
        for y in 0..h as usize {
            let at = ((y0 + y) * pw + x0) * 3;
            padded[at..at + w as usize * 3].copy_from_slice(&raw[y * w as usize * 3..(y + 1) * w as usize * 3]);
        }
        let outer = View { data: &padded, stride: pw * 3, w: pw as u32, h: ph as u32 };
        let crop = outer.crop(x0 as u32, y0 as u32, w, h);
        let out = folder.join(format!("{name}-crop.tif"));
        tiff::write_with(&out, &crop, icc.as_deref(), ppi, 3, &options, &cancel).unwrap();
        assert!(fs::read(&out).unwrap() == want, "{name}: from a crop");
        fs::remove_file(&out).unwrap();
        n += 1;
    }
    let _ = fs::remove_dir_all(&folder);
    println!("{n} files byte-equal to tifffile's (without Software), from 1 and 7 threads and from a crop");
}

#[test]
fn layouts() {
    let icc = vec![1u8; 101];
    // Classic, one strip: counts LONG; BigTIFF: LONG8.
    let l = tiff::layout(401, 300, 512, Some(&icc), 300.0, false).unwrap();
    assert_eq!((l.rows_per_strip, l.strips, l.count_type, l.ifd_at), (300, 1, 4, 8));
    // 2 + 15 * 12 + 4 = 186, then 258 (6), 282, 283 (8 each), the profile (101): 309 -> 310.
    assert_eq!(l.ifd_len, 186 + 6 + 8 + 8 + 101 + 1);
    assert_eq!(l.data_at, (8 + l.ifd_len).div_ceil(16) * 16);
    let b = tiff::layout(401, 300, 512, Some(&icc), 300.0, true).unwrap();
    assert_eq!((b.strips, b.count_type, b.ifd_at), (1, 16, 16));
    // 8 + 15 * 20 + 8 = 316, then the profile: 417 -> 418.
    assert_eq!(b.ifd_len, 316 + 101 + 1);
    // Several strips of 4 MB: LONG counts, in both.
    let m = tiff::layout(2000, 1100, 512, Some(&icc), 300.0, true).unwrap();
    assert_eq!((m.strips, m.count_type), (3, 4));
    // Small strips: SHORT.
    let m = tiff::layout(4, 1030, 512, Some(&icc), 300.0, false).unwrap();
    assert_eq!((m.strips, m.count_type), (3, 3));
}

#[test]
fn classic_offset_guard() {
    let folder = scratch("guard");
    let cancel = AtomicI32::new(0);
    let (w, h) = (300u32, 200u32);
    let raw: Vec<u8> = (0..w * h * 3).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let view = View { data: &raw, stride: w as usize * 3, w, h };
    let out = folder.join("guard.tif");
    let ok = Options { bigtiff: false, rows_per_strip: 16, classic_limit: u32::MAX as u64 };
    let size = tiff::write_with(&out, &view, Some(b"profile!"), 300.0, 4, &ok, &cancel).unwrap();
    fs::remove_file(&out).unwrap();
    // A limit inside the data: the write stops, and nothing is left.
    for limit in [size / 2, size - 2, 100] {
        let tight = Options { classic_limit: limit, ..ok.clone() };
        match tiff::write_with(&out, &view, Some(b"profile!"), 300.0, 4, &tight, &cancel) {
            Err(Refusal::Words(e)) => assert!(format!("{e:?}").contains(PASSED_4GB), "{e:?}"),
            other => panic!("limit {limit}: {other:?}"),
        }
        assert!(!out.exists(), "limit {limit}: a file is left");
    }
    // The exact end is allowed (the last byte at the limit).
    let exact = Options { classic_limit: size - 1, ..ok.clone() };
    tiff::write_with(&out, &view, Some(b"profile!"), 300.0, 4, &exact, &cancel).unwrap();
    // BigTIFF has no such limit.
    let big = Options { bigtiff: true, classic_limit: 100, ..ok };
    tiff::write_with(&out, &view, Some(b"profile!"), 300.0, 4, &big, &cancel).unwrap();
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn bigtiff_from_and_cancel() {
    let folder = scratch("big");
    let cancel = AtomicI32::new(0);
    let (w, h) = (40u32, 30u32);
    let raw: Vec<u8> = (0..w * h * 3).map(|i| (i % 251) as u8).collect();
    let view = View { data: &raw, stride: w as usize * 3, w, h };
    let out = folder.join("a.tif");
    let raw_bytes = (w * h * 3) as u64;
    for (from, big) in [(raw_bytes, false), (raw_bytes - 1, true), (2_800_000_000, false)] {
        tiff::write(&out, &view, None, 96.0, 2, from, &cancel).unwrap();
        let head = fs::read(&out).unwrap();
        assert_eq!(&head[..4], if big { b"II+\0" } else { b"II*\0" }, "from {from}");
    }
    fs::remove_file(&out).unwrap();
    let stop = AtomicI32::new(1);
    assert!(matches!(tiff::write(&out, &view, None, 96.0, 2, raw_bytes, &stop), Err(Refusal::Cancelled)));
    assert!(!out.exists());
    let _ = fs::remove_dir_all(&folder);
}
