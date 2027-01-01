//! The file is let go when the load ends, not when the Store is dropped.
//!
//! Python's `_load` ends with `view.release()`, `mm.close()` and
//! `plan.clear()` in its `finally` (imaging.py:1383-1414), so while the
//! picture is shown (the ImageStore kept) another program can save over the
//! file. On Windows a mapped view stops that ("a file with a user-mapped
//! section open", os error 1224). Every fixture `tests/fixtures/make.py`
//! wrote is copied, opened and loaded; with the Store still alive, the copy
//! must then be cut to nothing and written again. The pixels of one fixture
//! of each mapped plan are checked against Python's `.rgb` as well.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use common::fixture::{self, PLENTY};
use dfv_engine::{ErrorKind, Store};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dfv_release_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Cut `path` to nothing and write it again, as a program saving over it would.
fn save_over(path: &Path) -> std::io::Result<()> {
    let mut f = OpenOptions::new().write(true).open(path)?;
    f.set_len(0)?;
    f.write_all(b"saved over")?;
    Ok(())
}

/// Every fixture make.py wrote (with its expectations), by name.
fn all_fixtures() -> Vec<String> {
    let dir = fixture::dir();
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("no fixtures in {} ({e})", dir.display())) {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        if name.ends_with(".expect.json") || name.ends_with(".rgb") {
            continue;
        }
        if dir.join(format!("{name}.expect.json")).exists() {
            out.push(name);
        }
    }
    out.sort();
    out
}

#[test]
fn every_fixture_can_be_saved_over_while_its_store_is_kept() {
    let scratch = Scratch::new("all");
    let mut failed = Vec::new();
    let mut loaded = 0;
    for name in all_fixtures() {
        let copy = scratch.0.join(&name);
        fs::copy(fixture::dir().join(&name), &copy).unwrap();
        let store = match Store::open(&copy, PLENTY) {
            Ok(s) => s,
            Err(_) => {
                // Refused at open: nothing may be left holding the file either.
                if let Err(e) = save_over(&copy) {
                    failed.push(format!("{name} (refused at open): {e}"));
                }
                continue;
            }
        };
        let result = store.load_frame();
        if result.is_ok() {
            loaded += 1;
        }
        drop(result);
        assert!(store.status().done(), "{name}: load not done");
        if let Err(e) = save_over(&copy) {
            failed.push(format!("{name} ({}): {e}", store.header().how));
        }
        drop(store);
    }
    assert!(failed.is_empty(), "{} files still held after the load:\n{}", failed.len(), failed.join("\n"));
    assert!(loaded > 300, "only {loaded} fixtures loaded");
}

/// One fixture of each plan that maps the file, loaded from a copy: the
/// pixels as Python's, then the copy saved over with the Store alive.
#[test]
fn mapped_plans_let_go_with_pythons_pixels() {
    let scratch = Scratch::new("plans");
    // (fixture, how the engine reads it, how Python did, levels the pixels
    // may differ by). libvips' JPEG reader is zune-jpeg here (design §7).
    let cases: &[(&str, &str, &str, u8)] = &[
        ("jpeg_420.jpg", "JPEG via zune-jpeg", "JPEG via libvips", 2),
        ("dri_420_r5.jpg", "parallel JPEG", "parallel JPEG", 2),
        ("colour_p3.png", "PNG via dfv_core", "PNG via dfv_core", 0),
        ("png_dfv_slabs.png", "parallel PNG", "parallel PNG", 0),
        ("tif_rgb16.tif", "16-bit deflate TIFF", "16-bit deflate TIFF", 0),
        ("fits_f32_nan.fits", "32-bit FITS", "32-bit FITS", 0),
    ];
    for &(name, how, py_how, tolerance) in cases {
        let copy = scratch.0.join(name);
        fs::copy(fixture::dir().join(name), &copy).unwrap();
        let e = fixture::expect(name);
        let store = Store::open(&copy, PLENTY).unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(store.header().how, how, "{name}: how");
        let (mut frame, outcome) = store.load_frame().unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(e.at("how").str(), Some(py_how), "{name}: Python's how");
        assert_eq!(outcome.how, how, "{name}: outcome");
        assert_eq!(outcome.warning.as_deref(), e.at("warning").str(), "{name}: warning");
        let want = fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        let px = frame.rows();
        assert_eq!(px.len(), want.len(), "{name}: frame size");
        let worst = px.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(worst <= tolerance, "{name}: differs from Python's pixels by {worst}");
        // The picture is still held (frame and store), the file is not.
        save_over(&copy).unwrap_or_else(|err| panic!("{name}: saving over it with the store kept: {err}"));
        assert!(store.status().error().is_none(), "{name}");
        drop(frame);
        drop(store);
    }
}

/// The plan is gone after a load: a second one is an error, not a panic
/// and not a picture made of a file that has changed since.
#[test]
fn second_load_is_refused() {
    let scratch = Scratch::new("twice");
    let copy = scratch.0.join("dfv_444.jpg");
    fs::copy(fixture::dir().join("dfv_444.jpg"), &copy).unwrap();
    let store = Store::open(&copy, PLENTY).unwrap();
    store.load_frame().unwrap();
    save_over(&copy).unwrap();
    let err = store.load_frame().err().expect("a second load");
    assert_eq!(err.kind, ErrorKind::Internal);
}
