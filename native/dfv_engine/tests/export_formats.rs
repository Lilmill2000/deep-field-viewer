//! The SaveFormat table, check_size, check_memory, memory_error and the
//! encoder settings against what the Python engine says
//! (PHASE2_DESIGN §8.4; fixtures from tests/fixtures/make_export.py).

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use common::{Json, Parser};
use dfv_engine::export::formats::{self, Setting, Settings, SaveFormat, SAVE};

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

fn map(j: &Json) -> &BTreeMap<String, Json> {
    match j {
        Json::Map(m) => m,
        other => panic!("not a map: {other:?}"),
    }
}

fn boolean(j: &Json) -> bool {
    match j {
        Json::Bool(b) => *b,
        other => panic!("not a bool: {other:?}"),
    }
}

fn num(j: &Json) -> f64 {
    j.num().unwrap_or_else(|| panic!("not a number: {j:?}"))
}

fn int(j: &Json) -> i64 {
    let n = num(j);
    assert_eq!(n.fract(), 0.0, "not a whole number: {n}");
    n as i64
}

fn s(j: &Json) -> &str {
    j.str().unwrap_or_else(|| panic!("not a string: {j:?}"))
}

fn text(j: &Json) -> Option<&str> {
    if j.is_null() {
        None
    } else {
        Some(s(j))
    }
}

fn fmt(key: &str) -> &'static SaveFormat {
    formats::save(key).unwrap_or_else(|| panic!("no SaveFormat {key}"))
}

fn same_settings(got: &Settings, want: &Json, what: &str) {
    let want = list(want);
    assert_eq!(got.len(), want.len(), "{what}: {got:?} / {want:?}");
    for ((name, value), w) in got.iter().zip(want) {
        let w = list(w);
        assert_eq!(*name, s(&w[0]), "{what}");
        assert_eq!(value.type_name(), s(&w[1]), "{what} {name}");
        match value {
            Setting::Int(v) => assert_eq!(*v, int(&w[2]), "{what} {name}"),
            Setting::Float(v) => assert_eq!(v.to_bits(), num(&w[2]).to_bits(), "{what} {name}: {v} / {}", num(&w[2])),
            Setting::Bool(v) => assert_eq!(*v, boolean(&w[2]), "{what} {name}"),
            Setting::Str(v) => assert_eq!(*v, s(&w[2]), "{what} {name}"),
        }
    }
}

#[test]
fn table_and_names() {
    let j = load("settings.json");
    let rows = list(j.at("save"));
    assert_eq!(rows.len(), SAVE.len());
    for (f, r) in SAVE.iter().zip(rows) {
        let what = f.key;
        assert_eq!(f.key, s(r.at("key")));
        assert_eq!(f.label, s(r.at("label")), "{what}");
        assert_eq!(f.ext, s(r.at("ext")), "{what}");
        assert_eq!(f.saver, s(r.at("saver")), "{what}");
        assert_eq!(f.quality as i64, int(r.at("quality")), "{what}");
        assert_eq!(f.lossless, boolean(r.at("lossless")), "{what}");
        assert_eq!(f.icc, boolean(r.at("icc")), "{what}");
        assert_eq!(f.lossless_icc, boolean(r.at("lossless_icc")), "{what}");
        assert_eq!(f.max_side as i64, int(r.at("max_side")), "{what}");
        assert_eq!(f.max_pixels as i64, int(r.at("max_pixels")), "{what}");
        assert_eq!(f.lossy_max_pixels as i64, int(r.at("lossy_max_pixels")), "{what}");
        assert_eq!(f.memory, num(r.at("memory")), "{what}");
        assert_eq!(f.memory_lossless, num(r.at("memory_lossless")), "{what}");
        assert_eq!(f.can_cancel, boolean(r.at("can_cancel")), "{what}");
        assert_eq!(f.note, s(r.at("note")), "{what}");
        assert_eq!(f.name(), s(r.at("name")), "{what}");
        assert_eq!(formats::saver(f), s(r.at("saver_now")), "{what}");
        let carries = list(r.at("carries"));
        assert_eq!(f.carries_profile(false), boolean(&carries[0]), "{what}");
        assert_eq!(f.carries_profile(true), boolean(&carries[1]), "{what}");
        for w in list(r.at("working")) {
            let w = list(w);
            let got = f.working_memory(num(&w[0]), boolean(&w[1]));
            assert_eq!(got.to_bits(), num(&w[2]).to_bits(), "{what} working_memory{w:?}");
        }
    }
    let ext = map(j.at("ext_to_key"));
    assert_eq!(ext.len(), formats::EXT_TO_KEY.len());
    for (e, k) in formats::EXT_TO_KEY {
        assert_eq!(s(&ext[e]), k, "{e}");
    }
    for case in list(j.at("format_for_path")) {
        let case = list(case);
        let got = formats::format_for_path(Path::new(s(&case[0]))).map(|f| f.key);
        assert_eq!(got, text(&case[1]), "format_for_path({:?})", s(&case[0]));
    }
    let names = |j: &Json| list(j).iter().map(|v| s(v).to_string()).collect::<Vec<_>>();
    assert_eq!(names(j.at("streamed")), formats::STREAMED);
    assert_eq!(names(j.at("banded")), formats::BANDED);
}

#[test]
fn constants() {
    let j = load("settings.json");
    let c = map(j.at("constants"));
    let ints: [(&str, i64); 13] = [
        ("JPEG_OPTIMIZE_FROM", formats::JPEG_OPTIMIZE_FROM),
        ("JPEG_OPTIMIZE_MAX", formats::JPEG_OPTIMIZE_MAX),
        ("PNG_LEVEL", formats::PNG_LEVEL),
        ("PNG_EFFORT", formats::PNG_EFFORT),
        ("TIFF_CLASSIC_MAX", formats::TIFF_CLASSIC_MAX as i64),
        ("WEBP_LOSSLESS_Q", formats::WEBP_LOSSLESS_Q),
        ("JP2_CHECK_MAX", formats::JP2_CHECK_MAX),
        ("JXL_EFFORT", formats::JXL_EFFORT),
        ("JXL_LOSSLESS_EFFORT", formats::JXL_LOSSLESS_EFFORT),
        ("AVIF_EFFORT", formats::AVIF_EFFORT),
        ("AVIF_LOSSLESS_EFFORT", formats::AVIF_LOSSLESS_EFFORT),
        ("JP2_SAMPLE", formats::JP2_SAMPLE),
        ("JXR_NARROW", formats::JXR_NARROW),
    ];
    for (name, v) in ints {
        assert_eq!(int(&c[name]), v, "{name}");
    }
    assert_eq!(num(&c["JXR_NARROW_LEVEL"]), formats::JXR_NARROW_LEVEL);
    assert_eq!(c.len(), ints.len() + 1);
    assert!(formats::IN_RAM_LIMIT.is_none());
    let knots: Vec<f64> = list(j.at("q_knots")).iter().map(num).collect();
    assert_eq!(knots, formats::Q_KNOTS);
    let table = map(j.at("native_quality_table"));
    assert_eq!(table.len(), formats::NATIVE_QUALITY.len());
    for (key, values) in formats::NATIVE_QUALITY {
        let want: Vec<f64> = list(&table[key]).iter().map(num).collect();
        assert_eq!(want, values, "{key}");
    }
}

#[test]
fn native_quality_and_settings() {
    let j = load("settings.json");
    let mut n = 0;
    for (key, cases) in map(j.at("native_quality")) {
        for case in list(cases) {
            let case = list(case);
            let got = formats::native_quality(key, num(&case[0])).unwrap();
            assert_eq!(got.to_bits(), num(&case[1]).to_bits(), "native_quality({key}, {}) = {got} / {}", num(&case[0]), num(&case[1]));
            n += 1;
        }
    }
    assert!(formats::native_quality("jpeg", 50.0).is_none());
    let set = j.at("settings");
    for case in list(set.at("jpeg")) {
        let c = list(case);
        same_settings(&formats::jpeg_settings(int(&c[0]), int(&c[1])), &c[2], "jpeg_settings");
    }
    for case in list(set.at("jpeg_parallel")) {
        let c = list(case);
        same_settings(&formats::jpeg_parallel_settings(int(&c[0]), int(&c[1])), &c[2], "jpeg_parallel_settings");
    }
    for case in list(set.at("webp")) {
        let c = list(case);
        same_settings(&formats::webp_settings(int(&c[0]), boolean(&c[1])), &c[2], "webp_settings");
    }
    for case in list(set.at("avif")) {
        let c = list(case);
        same_settings(&formats::avif_settings(int(&c[0]), boolean(&c[1])), &c[2], "avif_settings");
    }
    for case in list(set.at("jxl")) {
        let c = list(case);
        same_settings(&formats::jxl_settings(int(&c[0]), boolean(&c[1])), &c[2], "jxl_settings");
    }
    for case in list(set.at("jxl_distance")) {
        let c = list(case);
        assert_eq!(formats::jxl_distance(int(&c[0])).to_bits(), num(&c[1]).to_bits(), "jxl_distance");
    }
    for case in list(set.at("jxr")) {
        let c = list(case);
        same_settings(&formats::jxr_settings(int(&c[0])), &c[1], "jxr_settings");
    }
    for case in list(set.at("pdf")) {
        let c = list(case);
        same_settings(&formats::pdf_settings(int(&c[0])), &c[1], "pdf_settings");
    }
    let rows = list(j.at("tiff_strip_rows"));
    assert_eq!(rows.len(), 70000);
    for (i, r) in rows.iter().enumerate() {
        assert_eq!(formats::tiff_strip_rows(i as u64 + 1) as i64, int(r), "tiff_strip_rows({})", i + 1);
    }
    println!("native_quality: {n} values; settings and 70,000 strip heights equal");
}

#[test]
fn check_size_like_python() {
    let j = load("check_size.json");
    let mut refused = 0;
    for case in list(&j) {
        let lossless = if case.at("lossless").is_null() { None } else { Some(boolean(case.at("lossless"))) };
        let (w, h) = (int(case.at("w")) as u64, int(case.at("h")) as u64);
        let got = formats::check_size(fmt(s(case.at("key"))), w, h, lossless).err().map(|e| e.reason);
        assert_eq!(got.as_deref(), text(case.at("text")), "check_size({}, {w}, {h}, {lossless:?})", s(case.at("key")));
        refused += got.is_some() as usize;
    }
    println!("check_size: {} cases, {refused} refused, texts equal", list(&j).len());
    assert!(refused > 1000);
}

#[test]
fn memory_like_python() {
    let j = load("memory.json");
    let mut refused = 0;
    for case in list(j.at("check_memory")) {
        let ram = int(case.at("ram")) as u64;
        let (w, h) = (int(case.at("w")) as u64, int(case.at("h")) as u64);
        let (lossless, built) = (boolean(case.at("lossless")), boolean(case.at("built")));
        let key = s(case.at("key"));
        let got = formats::check_memory(fmt(key), w, h, lossless, built, ram).err().map(|e| e.reason);
        assert_eq!(got.as_deref(), text(case.at("text")), "check_memory({key}, {w}, {h}, {lossless}, {built}) ram {ram}");
        refused += got.is_some() as usize;
    }
    let errors = list(j.at("memory_error"));
    for case in errors {
        let ram = int(case.at("ram")) as u64;
        let (w, h) = (int(case.at("w")) as u64, int(case.at("h")) as u64);
        let key = s(case.at("key"));
        let need = num(case.at("need"));
        let got = formats::memory_error(fmt(key), w, h, boolean(case.at("lossless")), need, ram);
        assert_eq!(got.reason, s(case.at("text")), "memory_error({key}, {w}, {h}, need {need}) ram {ram}");
    }
    for key in formats::STREAMED {
        assert!(formats::check_memory(fmt(key), 1_000_000, 1_000_000, false, true, 0).is_ok());
    }
    println!("check_memory: {refused} refused; memory_error: {} texts equal", errors.len());
    assert!(refused > 100);
}
