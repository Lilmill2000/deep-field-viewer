//! The JPEG writer (PHASE2_DESIGN §5.1, §8.4) against the Python engine:
//! - the quantisation tables, as DQT payloads, against imagecodecs'
//!   libjpeg-turbo for q = 1..100 (dqt.json);
//! - the Exif resolution block against `jpeg_parallel._exif_resolution`
//!   (settings.json);
//! - whole files, header and layout included, against
//!   `jpeg_parallel.encode(..., optimize=True)` of the same pixels (jpeg/);
//! - the profile-too-big refusal, and a cancel before the start, leave no file.

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicI32;

use common::{Json, Parser};
use dfv_engine::export::geometry::View;
use dfv_engine::export::jpeg::{self, dqt_payloads, exif_resolution, header, strip_layout, ICC_TOO_BIG};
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

fn unhex(t: &str) -> Vec<u8> {
    (0..t.len()).step_by(2).map(|i| u8::from_str_radix(&t[i..i + 2], 16).unwrap()).collect()
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dfv-export-jpeg-{tag}-{}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn dqt_like_libjpeg_turbo() {
    let cases = load("dqt.json");
    let cases = list(&cases);
    assert_eq!(cases.len(), 100);
    for c in cases {
        let q = num(c.at("q")) as i64;
        let want: Vec<Vec<u8>> = list(c.at("dqt")).iter().map(|t| unhex(s(t))).collect();
        assert_eq!(dqt_payloads(q).to_vec(), want, "q {q}");
    }
}

#[test]
fn exif_like_python() {
    let settings = load("settings.json");
    let cases = list(settings.at("exif_resolution"));
    assert!(cases.len() > 2000);
    for c in cases {
        let c = list(c);
        let ppi = num(&c[0]);
        assert_eq!(exif_resolution(ppi), unhex(s(&c[1])), "ppi {ppi}");
    }
}

/// The SOS segment ends the header: its end, in a file.
fn header_end(data: &[u8]) -> usize {
    let mut i = 2;
    loop {
        assert_eq!(data[i], 0xFF);
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if data[i + 1] == 0xDA {
            return i + 2 + len;
        }
        i += 2 + len;
    }
}

#[test]
fn files_like_jpeg_parallel() {
    let folder = dir().join("jpeg");
    let index = load("jpeg/index.json");
    let cases = list(&index);
    assert!(cases.len() >= 50);
    let work = scratch("files");
    let cancel = AtomicI32::new(0);
    for c in cases {
        let name = s(c.at("name"));
        let (w, h) = (num(c.at("width")) as u32, num(c.at("height")) as u32);
        let quality = num(c.at("quality")) as i64;
        let (hs, vs) = match s(c.at("subsampling")) {
            "444" => (1, 1),
            "422" => (2, 1),
            "420" => (2, 2),
            other => panic!("{other}"),
        };
        let ppi = if c.at("ppi").is_null() { 0.0 } else { num(c.at("ppi")) };
        let icc = matches!(c.at("icc"), Json::Bool(true)).then(|| fs::read(folder.join(format!("{name}.icc"))).unwrap());
        let raw = fs::read(folder.join(format!("{name}.raw"))).unwrap();
        let want = fs::read(folder.join(format!("{name}.jpg"))).unwrap();

        // The layout Python reported.
        let l = strip_layout(w, h, hs, vs);
        assert_eq!(l.strips as f64, num(c.at("strips")), "{name}: strips");
        assert_eq!(l.rows as f64, num(c.at("strip_rows")), "{name}: strip rows");
        assert_eq!(l.restart as f64, num(c.at("restart_interval")), "{name}: DRI");
        assert_eq!(if l.every == 1 { "full" } else { "sample" }, s(c.at("optimized")), "{name}: counted");

        // The whole file, for 1 and several threads.
        let view = View { data: &raw, stride: w as usize * 3, w, h };
        for threads in [1usize, 3, 8] {
            let out = work.join(format!("{name}.{threads}.jpg"));
            let bytes = jpeg::write(&out, &view, quality, (hs, vs), icc.as_deref(), ppi, threads, &cancel)
                .unwrap_or_else(|e| panic!("{name}: {e:?}"));
            let got = fs::read(&out).unwrap();
            assert_eq!(bytes, got.len() as u64, "{name}: size reported");
            let end = header_end(&want);
            assert_eq!(&got[..header_end(&got)], &want[..end], "{name}: header");
            assert!(got == want, "{name} ({threads} threads): {} bytes, Python's {}", got.len(), want.len());
            fs::remove_file(&out).unwrap();
        }
        // header() alone gives the same bytes, given Python's own DHT payloads.
        let mut dht = Vec::new();
        let mut i = 2;
        while want[i + 1] != 0xDA {
            let len = u16::from_be_bytes([want[i + 2], want[i + 3]]) as usize;
            if want[i + 1] == 0xC4 {
                dht.push(want[i + 4..i + 2 + len].to_vec());
            }
            i += 2 + len;
        }
        let head = header(w, h, &l, quality, icc.as_deref(), ppi, &dht).unwrap();
        assert_eq!(head, want[..header_end(&want)], "{name}: header()");
    }
    let _ = fs::remove_dir_all(&work);
}

#[test]
fn refusals_leave_nothing() {
    let work = scratch("refusals");
    let px = vec![90u8; 16 * 16 * 3];
    let view = View { data: &px, stride: 48, w: 16, h: 16 };
    let cancel = AtomicI32::new(0);
    // A profile of more than 255 APP2 chunks: Python's ValueError text.
    let out = work.join("big.jpg");
    let icc = vec![0u8; 255 * jpeg::ICC_CHUNK + 1];
    match jpeg::write(&out, &view, 90, (1, 1), Some(&icc), 300.0, 4, &cancel) {
        Err(Refusal::Words(e)) => assert_eq!(e.reason, ICC_TOO_BIG),
        other => panic!("{other:?}"),
    }
    assert!(!out.exists());
    // 255 chunks are fine.
    let icc = vec![0u8; 255 * jpeg::ICC_CHUNK];
    jpeg::write(&out, &view, 90, (1, 1), Some(&icc), 300.0, 4, &cancel).unwrap();
    fs::remove_file(&out).unwrap();
    // Cancelled before the start: no file.
    let stop = AtomicI32::new(1);
    assert!(matches!(jpeg::write(&out, &view, 90, (1, 1), None, 300.0, 4, &stop), Err(Refusal::Cancelled)));
    assert!(!out.exists());
    // Sampling the writer doesn't take.
    assert!(matches!(jpeg::write(&out, &view, 90, (1, 2), None, 300.0, 4, &cancel), Err(Refusal::Words(_))));
    assert!(!out.exists());
    let _ = fs::remove_dir_all(&work);
}
