//! T4: the first look (design §4.2) and long paths (§4.1), on real files.
//!
//! The expected texts are what imaging.ImageStore._first_look raised for the
//! same cases with the repository's .venv Python on 2026-12-12 (copied here
//! literally, not from messages.rs, so a change there is caught).
#![cfg(windows)]

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use dfv_engine::first_look::{first_look, open_failed, read_failed, HEAD_BYTES};
use dfv_engine::paths::{long_path, short_path};
use dfv_engine::{plain_words, Doing, Error, ErrorKind};

const GONE: &str = "This file is no longer there. It may have been moved, renamed or deleted, or its drive unplugged.";
const FOLDER: &str = "This is a folder, not a picture.";
const LOCKED: &str = "This file can't be read just now: another program has it open and isn't sharing it, or you don't have permission to read it. Close it in the other program (or wait until that has finished saving) and try again.";
const EMPTY: &str = "This file is empty (0 bytes): there is no picture in it. It was probably not saved or copied completely, so get a fresh copy.";
const INVALID: &str = "Windows couldn't read this file (Invalid argument). Check that its drive is connected and try again.";

/// A fresh folder under %TEMP%, removed (long-path safe) when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dfv_t4_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(long_path(&dir));
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        fs::write(long_path(&p), bytes).unwrap();
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(long_path(&self.0));
    }
}

/// The first look as the engine does it: on long_path of the user's path.
fn look(p: &Path) -> Result<Vec<u8>, Error> {
    first_look(&long_path(p))
}

fn refused(p: &Path) -> Error {
    match look(p) {
        Ok(head) => panic!("{} opened ({} bytes)", p.display(), head.len()),
        Err(e) => e,
    }
}

/// An error from a message alone: no errno, and plain_words passes it on.
fn assert_sentence(e: &Error, kind: ErrorKind, text: &str) {
    assert_eq!(e.kind, kind, "{e}");
    assert_eq!(e.to_string(), text);
    assert_eq!(e.errno, None);
    assert!(!e.final_);
    assert_eq!(plain_words(e, Doing::Open), text);
}

#[test]
fn reads_the_first_bytes() {
    let s = Scratch::new("head");
    let small = s.file("small.png", b"\x89PNG\r\n\x1a\n");
    assert_eq!(look(&small).unwrap(), b"\x89PNG\r\n\x1a\n");
    let data: Vec<u8> = (0..10_000u32).map(|i| (i * 7) as u8).collect();
    let big = s.file("big.bin", &data);
    assert_eq!(look(&big).unwrap(), &data[..HEAD_BYTES]);
}

#[test]
fn missing_file() {
    let s = Scratch::new("missing");
    assert_sentence(&refused(&s.0.join("gone.png")), ErrorKind::FileNotFound, GONE);
    // A missing folder on the way (Windows error 3) is ENOENT too.
    assert_sentence(&refused(&s.0.join("nodir").join("gone.png")), ErrorKind::FileNotFound, GONE);
}

#[test]
fn missing_drive() {
    let free = "QRSTUVWXYZ".chars().rev().find(|d| !Path::new(&format!("{d}:\\")).exists());
    if let Some(d) = free {
        assert_sentence(&refused(Path::new(&format!("{d}:\\x.png"))), ErrorKind::FileNotFound, GONE);
    }
}

#[test]
fn empty_file() {
    let s = Scratch::new("empty");
    let p = s.file("empty.png", b"");
    assert_sentence(&refused(&p), ErrorKind::Damaged, EMPTY);
}

#[test]
fn folder() {
    let s = Scratch::new("folder");
    let d = s.0.join("folder");
    fs::create_dir(&d).unwrap();
    // File::open fails on a folder with Windows error 5 (EACCES), as
    // Python's _wopen does: the PermissionError branch.
    assert_eq!(File::open(&d).unwrap_err().raw_os_error(), Some(5));
    assert_sentence(&refused(&d), ErrorKind::Value, FOLDER);
    let mut slash = d.clone().into_os_string();
    slash.push("\\");
    assert_sentence(&refused(Path::new(&slash)), ErrorKind::Value, FOLDER);
    // The same branch, by its error.
    let denied = std::io::Error::from_raw_os_error(5);
    assert_sentence(&open_failed(&denied, &long_path(&d)), ErrorKind::Value, FOLDER);
    // The same error on a file is the locked text.
    let f = s.file("f.png", b"x");
    assert_sentence(&open_failed(&denied, &long_path(&f)), ErrorKind::Permission, LOCKED);
}

#[test]
fn locked_file() {
    let s = Scratch::new("locked");
    let p = s.file("locked.png", b"0123456789");
    let holder = OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
    assert_sentence(&refused(&p), ErrorKind::Permission, LOCKED);
    drop(holder);
    assert_eq!(look(&p).unwrap(), b"0123456789");
}

#[test]
fn bad_name_gives_windows_words() {
    // Windows error 123 (ERROR_INVALID_NAME) -> EINVAL, as Python saw it.
    let s = Scratch::new("badname");
    for name in ["a<b.png", "a?b.png"] {
        assert_sentence(&refused(&s.0.join(name)), ErrorKind::Os, INVALID);
    }
}

#[test]
fn nul_in_the_name() {
    let e = refused(Path::new("a\0b.png"));
    assert_eq!(e.kind, ErrorKind::Value);
    assert_eq!(e.to_string(), "embedded null character");
    // A library's words, not a sentence: plain_words wraps them.
    assert!(plain_words(&e, Doing::Open).ends_with("\n(What the reader said: embedded null character)"));
}

#[test]
fn other_windows_errors() {
    let f = Path::new(r"C:\x.png");
    let e = open_failed(&std::io::Error::from_raw_os_error(1113), f);
    assert_sentence(&e, ErrorKind::Os,
        "Windows couldn't read this file (Illegal byte sequence). Check that its drive is connected and try again.");
    let e = open_failed(&std::io::Error::from_raw_os_error(112), f);
    assert_sentence(&e, ErrorKind::Os,
        "Windows couldn't read this file (No space left on device). Check that its drive is connected and try again.");
    // Reading: access denied is EBADF in _read; 33 (a part that is locked) is EACCES.
    let e = read_failed(&std::io::Error::from_raw_os_error(5), f).unwrap();
    assert_sentence(&e, ErrorKind::Os,
        "Windows couldn't read this file (Bad file descriptor). Check that its drive is connected and try again.");
    let e = read_failed(&std::io::Error::from_raw_os_error(33), f).unwrap();
    assert_sentence(&e, ErrorKind::Permission, LOCKED);
    // A disk that can't be read there (23: Python says another program has it open), a
    // stick pulled out, a server that is gone (2026-12-25, P6-S6).
    for code in [23, 64, 1117, 1167] {
        let e = read_failed(&std::io::Error::from_raw_os_error(code), f).unwrap();
        assert_sentence(&e, ErrorKind::Os, dfv_engine::messages::DRIVE_WENT);
    }
    assert!(read_failed(&std::io::Error::from_raw_os_error(109), f).is_none());
    assert!(read_failed(&std::io::Error::from_raw_os_error(232), f).is_none());
}

#[test]
fn long_path_over_200_characters_opens() {
    let s = Scratch::new("long");
    let mut d = s.0.clone();
    while d.as_os_str().len() < 230 {
        d = d.join("abcdefghij");
    }
    fs::create_dir_all(long_path(&d)).unwrap();
    let p = d.join("long.png");
    let data = b"\x89PNG".repeat(2000);
    File::create(long_path(&p)).unwrap().write_all(&data).unwrap();
    assert!(p.as_os_str().len() > 200);
    let lp = long_path(&p);
    assert!(lp.to_string_lossy().starts_with(r"\\?\"), "{}", lp.display());
    assert_eq!(short_path(&lp), p);
    assert_eq!(first_look(&lp).unwrap(), &data[..HEAD_BYTES]);
    // The plain long name opens too (std adds the prefix itself).
    assert_eq!(first_look(&p).unwrap(), &data[..HEAD_BYTES]);
    // And a missing file there still gets the plain sentence.
    assert_sentence(&refused(&d.join("gone.png")), ErrorKind::FileNotFound, GONE);
}

#[test]
fn long_path_unc() {
    let p = format!(r"\\srv\share\{}\x.png", "d".repeat(200));
    let lp = long_path(Path::new(&p));
    assert_eq!(lp, PathBuf::from(format!(r"\\?\UNC\srv\share\{}\x.png", "d".repeat(200))));
    assert_eq!(short_path(&lp), PathBuf::from(&p));
    // Short UNC paths are left alone.
    assert_eq!(long_path(Path::new(r"\\srv\share\x.png")), PathBuf::from(r"\\srv\share\x.png"));
}
