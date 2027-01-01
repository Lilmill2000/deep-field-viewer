//! `dfv_app convert` of a folder with too little memory (review of P6-N3c): a batch saves
//! each picture that is saved when it is the only one. What a thread keeps from one picture
//! for the next, and the JPEG writer from its first pass for its second, is never what is
//! missing.
//!
//! A test binary of its own, with this one test: its process, and so each `dfv_app` it
//! starts, is in a job that holds it to so much memory.
#![cfg(windows)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[path = "../../dfv_engine/tests/common/job.rs"]
#[allow(dead_code)]
mod job;

fn convert(args: &[&Path], more: &[&str]) {
    let mut run = Command::new(env!("CARGO_BIN_EXE_dfv_app"));
    let out = run.arg("convert").args(args).args(more).stdin(Stdio::null()).output().unwrap();
    // (1: some weren't saved.)
    assert!(matches!(out.status.code(), Some(0 | 1)), "{args:?} {more:?}: {} {}", out.status, String::from_utf8_lossy(&out.stderr));
}

/// A picture with so much in it that its JPEG has two numbers for each pixel and more (`fine`), or
/// next to nothing; with 16 bits, which are kept on another road than 8 are.
fn picture(path: &Path, w: usize, h: usize, fine: bool, deep: bool) {
    let mut data = format!("P6\n{w} {h}\n{}\n", if deep { 65535 } else { 255 }).into_bytes();
    let mut x = 1u32;
    data.extend((0..w * h * if deep { 6 } else { 3 }).map(|i| {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        if fine { (x >> 24) as u8 } else { (i / 3 % w / 16 + i / w / 48) as u8 }
    }));
    std::fs::write(path, data).unwrap();
}

/// The pictures of `from` that are saved in `mb` MB: each by itself, or all in a batch.
fn saved(job: &job::Job, from: &Path, dir: &Path, mb: u64, workers: Option<&str>) -> BTreeSet<PathBuf> {
    let to = dir.join("out");
    let _ = std::fs::remove_dir_all(&to);
    std::fs::create_dir(&to).unwrap();
    job.set(Some(mb << 20));
    match workers {
        Some(n) => convert(&[from, Path::new("--out"), &to], &["--to", "jpeg", "--test-workers", n]),
        None => {
            for file in std::fs::read_dir(from).unwrap() {
                let file = file.unwrap().path();
                convert(&[&file, &to.join(file.file_name().unwrap()).with_extension("jpg")], &[]);
            }
        }
    }
    job.set(None);
    std::fs::read_dir(&to).unwrap().map(|e| PathBuf::from(e.unwrap().file_name())).collect()
}

#[test]
fn a_batch_saves_what_is_saved_alone() {
    if job::is_translated() {
        // (Its translator takes memory of the program's own: 2 of the 12 weren't saved in 60 MB, 2026-12-28.)
        println!("a batch with too little memory, on Windows on Arm: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("dfv-app-batch-memory-{}", std::process::id()));
    let from = dir.join("in");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&from).unwrap();
    for (i, (w, h, fine, deep, ext)) in [
        (2048, 2048, false, false, "bmp"), (2500, 1700, true, false, "jpg"), (3100, 2100, true, false, "jpg"), (1000, 700, true, false, "jpg"),
        (2500, 1700, false, false, "png"), (2000, 2048, true, false, "png"), (1633, 1225, true, true, "png"), (3100, 2100, false, false, "bmp"),
        (2047, 2049, false, true, "tif"), (2000, 1500, true, false, "bmp"), (2500, 1700, true, false, "png"), (3000, 2000, false, false, "jpg"),
    ].into_iter().enumerate() {
        let made = dir.join("made.ppm");
        picture(&made, w, h, fine, deep);
        convert(&[&made, &from.join(format!("{i:02}.{ext}"))], &[]);
    }
    let all = std::fs::read_dir(&from).unwrap().count();
    assert_eq!(all, 12);
    let job = job::Job::of_this_process();
    for mb in [66, 72, 80, 100] {
        let alone = saved(&job, &from, &dir, mb, None);
        // (The noisy one of 3100 x 2100 needs the most: alone it was refused 18 times of 100 in 60 MB, once in 62 and never in 64, 2026-12-30.)
        assert_eq!(alone.len(), all, "{mb} MB, each by itself: {alone:?}");
        for workers in ["1", "4"] {
            let many = saved(&job, &from, &dir, mb, Some(workers));
            assert_eq!(many, alone, "{mb} MB, {workers} workers");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
