//! T12: engine_bench's JSON lines, --dump, --no-check, --folder and its
//! refusals, on the fixtures of `tests/fixtures/make.py`
//! (`native/target/fixtures/`; run make.py first).

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bench() -> Command {
    Command::new(env!("CARGO_BIN_EXE_engine_bench"))
}

fn fixture(name: &str) -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures").join(name);
    assert!(
        p.exists(),
        "{} is missing: run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py",
        p.display()
    );
    p
}

fn run(args: &[&str], files: &[&Path]) -> Output {
    let out = bench().args(args).args(files).output().expect("engine_bench runs");
    assert!(out.status.success(), "{:?}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    out
}

fn lines(out: &Output) -> Vec<String> {
    String::from_utf8(out.stdout.clone()).unwrap().lines().map(str::to_string).collect()
}

/// The raw text of `key`'s value in a one-line JSON object written by
/// engine_bench (string with its quotes, number, bool, null or list).
fn field(line: &str, key: &str) -> String {
    let tag = format!("\"{key}\":");
    let at = line.find(&tag).unwrap_or_else(|| panic!("no {key} in {line}")) + tag.len();
    let rest = &line[at..];
    let b = rest.as_bytes();
    let end = match b[0] {
        b'"' => {
            let mut i = 1;
            while b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i + 1
        }
        b'[' => rest.find(']').unwrap() + 1,
        _ => rest.find([',', '}']).unwrap(),
    };
    rest[..end].to_string()
}

fn num(line: &str, key: &str) -> f64 {
    field(line, key).parse().unwrap_or_else(|_| panic!("{key} is not a number in {line}"))
}

fn list(line: &str, key: &str) -> Vec<f64> {
    let t = field(line, key);
    let t = &t[1..t.len() - 1];
    if t.is_empty() {
        Vec::new()
    } else {
        t.split(',').map(|x| x.parse().unwrap()).collect()
    }
}

/// Every line is one well-formed object with the design's keys, in order.
fn assert_shape(line: &str) {
    assert!(line.starts_with("{\"label\":") && line.ends_with('}'), "{line}");
    let mut at = 0;
    for key in [
        "label", "path", "kind", "how", "width", "height", "turn", "restart", "warning", "error",
        "needs_fallback", "total_ms", "median_total_ms", "min_total_ms", "median_open_ms",
        "median_decode_ms", "median_first_band_ms", "median_cpu_s", "peak_ws_mb", "peak_private_mb",
        "threads", "ram",
    ] {
        let tag = format!("\"{key}\":");
        let i = line[at..].find(&tag).unwrap_or_else(|| panic!("{key} missing or out of order in {line}"));
        at += i + tag.len();
    }
}

#[test]
fn a_jpeg_without_restart_markers_is_timed_on_the_whole_file_path() {
    let out = run(&["--runs", "3", "--warmup", "1", "--threads", "4"], &[&fixture("jpeg_444.jpg")]);
    let l = lines(&out);
    assert_eq!(l.len(), 1, "{l:?}");
    let line = &l[0];
    assert_shape(line);
    assert_eq!(field(line, "label"), "\"jpeg_444.jpg\"");
    assert_eq!(field(line, "kind"), "\"jpeg\"");
    assert_eq!(field(line, "how"), "\"JPEG via zune-jpeg\"");
    assert_eq!(field(line, "restart"), "false");
    assert_eq!(field(line, "error"), "null");
    assert_eq!(field(line, "warning"), "null");
    assert_eq!(field(line, "needs_fallback"), "false");
    assert_eq!(field(line, "runs"), "3");
    assert_eq!(field(line, "threads"), "4");
    let total = list(line, "total_ms");
    let (open, decode) = (list(line, "open_ms"), list(line, "decode_ms"));
    assert_eq!((total.len(), open.len(), decode.len(), list(line, "cpu_s").len()), (3, 3, 3, 3));
    for i in 0..3 {
        assert!(total[i] > 0.0 && (open[i] + decode[i] - total[i]).abs() < 0.01, "{line}");
    }
    let mut sorted = total.clone();
    sorted.sort_by(f64::total_cmp);
    assert_eq!(num(line, "median_total_ms"), sorted[1]);
    assert_eq!(num(line, "min_total_ms"), sorted[0]);
    // Every band is done when zune finishes: first band = the whole load.
    assert_eq!(list(line, "first_band_ms").len(), 3);
    assert!(num(line, "median_check_ms") >= 0.0, "the check alone is timed: {line}");
    assert!(num(line, "peak_ws_mb") > 0.0);
    // (Only Windows says how much a process has asked for.)
    if cfg!(windows) {
        assert!(num(line, "peak_private_mb") > 0.0);
    } else {
        assert_eq!(field(line, "peak_private_mb"), "null");
    }
}

#[test]
fn a_jpeg_with_restart_markers_takes_the_parallel_path() {
    let out = run(&["--runs", "2", "--warmup", "0", "--label", "dri"], &[&fixture("dri_420_r5.jpg")]);
    let line = &lines(&out)[0];
    assert_shape(line);
    assert_eq!(field(line, "label"), "\"dri\"");
    assert_eq!(field(line, "how"), "\"parallel JPEG\"");
    assert_eq!(field(line, "restart"), "true");
    assert_eq!(field(line, "median_check_ms"), "null", "the check alone is timed on the whole-file path only");
    let first = list(line, "first_band_ms");
    let total = list(line, "total_ms");
    assert_eq!(first.len(), 2);
    assert!(first.iter().zip(&total).all(|(f, t)| f <= t), "{line}");
}

#[test]
fn no_check_turns_the_damage_check_off() {
    let cut = fixture("jpeg_turn1_cut60.jpg");
    let with = run(&["--runs", "1", "--warmup", "0"], &[&cut]);
    let line = &lines(&with)[0];
    assert_eq!(field(line, "how"), "\"JPEG via zune-jpeg\"");
    assert_ne!(field(line, "warning"), "null", "{line}");
    assert_eq!(field(line, "check"), "true");
    let without = run(&["--runs", "1", "--warmup", "0", "--no-check"], &[&cut]);
    let line = &lines(&without)[0];
    assert_eq!(field(line, "warning"), "null", "{line}");
    assert_eq!(field(line, "check"), "false");
    assert_eq!(field(line, "median_check_ms"), "null");
}

/// A TIFF with WebP inside, which the engine doesn't read yet.
fn left_for_later(dir: &Path) -> PathBuf {
    let path = dir.join("tif_webp.tif");
    fs::write(&path, common::fixture::said_to_be_webp(&fs::read(fixture("tif_zstd_strips.tif")).unwrap())).unwrap();
    path
}

#[test]
fn files_left_for_later_say_so_without_failing() {
    let dir = std::env::temp_dir().join(format!("dfv-engine-bench-later-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let out = run(&["--runs", "1", "--warmup", "0"], &[&left_for_later(&dir), &fixture("raw_like.nef")]);
    fs::remove_dir_all(&dir).unwrap();
    let l = lines(&out);
    assert_eq!(l.len(), 2, "{l:?}");
    // (A camera RAW neither flashraw nor Windows' codec reads is refused for
    // good since P6-F10: Python has only the second.)
    for (line, later) in l.iter().zip(["true", "false"]) {
        assert_shape(line);
        assert_eq!(field(line, "needs_fallback"), later, "{line}");
        assert_ne!(field(line, "error"), "null");
        assert_eq!(field(line, "how"), "null");
        assert_eq!(field(line, "runs"), "0");
        assert_eq!(field(line, "total_ms"), "[]");
        assert_eq!(field(line, "median_total_ms"), "null");
    }
}

#[test]
fn dump_writes_the_frame_and_its_facts() {
    let dir = std::env::temp_dir().join(format!("dfv-engine-bench-dump-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let raw = dir.join("out.raw");
    let src = fixture("dri_turn6.jpg");
    run(&["--runs", "1", "--warmup", "0", "--dump", raw.to_str().unwrap()], &[&src]);
    let side = fs::read_to_string(dir.join("out.json")).unwrap();
    let (w, h) = (num(&side, "width") as usize, num(&side, "height") as usize);
    assert_eq!(field(&side, "turn"), "6");
    assert_eq!(field(&side, "error"), "null");
    let got = fs::read(&raw).unwrap();
    assert_eq!(got.len(), w * h * 3);
    let want = fs::read(fixture("dri_turn6.jpg.rgb")).unwrap();
    assert_eq!(got.len(), want.len());
    let max = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(max <= 2, "max diff {max} against Python's levels[0]");

    // A file with an ICC profile leaves it beside the frame.
    run(&["--runs", "1", "--warmup", "0", "--dump", raw.to_str().unwrap()], &[&fixture("jpeg_adobe_icc.jpg")]);
    let side = fs::read_to_string(dir.join("out.json")).unwrap();
    let icc = fs::read(dir.join("out.icc")).unwrap();
    assert_eq!(num(&side, "icc") as usize, icc.len());

    // A file left for later: the sidecar says why, and no frame is left behind.
    run(&["--runs", "1", "--warmup", "0", "--dump", raw.to_str().unwrap()], &[&left_for_later(&dir)]);
    let side = fs::read_to_string(dir.join("out.json")).unwrap();
    assert_eq!(field(&side, "needs_fallback"), "true");
    assert!(!raw.exists() && !dir.join("out.icc").exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn folder_runs_every_jpg_and_adds_a_folder_line() {
    let dir = std::env::temp_dir().join(format!("dfv-engine-bench-folder-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::copy(fixture("jpeg_420.jpg"), dir.join("b.jpg")).unwrap();
    fs::copy(fixture("jpeg_422.jpg"), dir.join("a.JPG")).unwrap();
    fs::copy(fixture("png_grey1.png"), dir.join("c.png")).unwrap();
    let out = run(&["--runs", "2", "--warmup", "0", "--folder", dir.to_str().unwrap()], &[]);
    let l = lines(&out);
    assert_eq!(l.len(), 3, "{l:?}");
    assert_eq!(field(&l[0], "label"), "\"a.JPG\"");
    assert_eq!(field(&l[1], "label"), "\"b.jpg\"");
    let last = &l[2];
    assert!(last.starts_with("{\"label\":\"folder:"), "{last}");
    assert_eq!(field(last, "files"), "2");
    assert_eq!(field(last, "failed"), "0");
    let medians = [num(&l[0], "median_total_ms"), num(&l[1], "median_total_ms")];
    let m = num(last, "median_total_ms");
    assert!(medians.contains(&m), "{m} is one of {medians:?}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bad_arguments_are_refused_with_exit_2() {
    let f = fixture("jpeg_444.jpg");
    let f = f.to_str().unwrap();
    for args in [
        vec!["--runs", "0", f],
        vec!["--threads", "0", f],
        vec!["--runs", "many", f],
        vec!["--dump", "x.raw", f, f],
        vec!["--label", "x", f, f],
        vec!["--warmup"],
        vec!["--frobnicate", f],
    ] {
        let out = bench().args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}
