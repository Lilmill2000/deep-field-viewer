//! P6-F10 review: `dfv_app decode` of a camera RAW with too little memory
//! ends with the refusal in words (exit 1), never with the end of the
//! program: flashraw's failed allocation is one. On a pool of 32 threads, as
//! each of them wants some.
//!
//! A test binary of its own, with this one test: its process, and so each
//! `dfv_app` it starts, is in a job that holds it to so much memory.
#![cfg(windows)]

use std::path::Path;
use std::process::Command;

#[path = "../../dfv_engine/tests/common/job.rs"]
#[allow(dead_code)]
mod job;
#[path = "../../dfv_engine/tests/common/raws.rs"]
mod raws;

/// Whether `decode` opened `file`; a panic unless it did or refused politely.
fn decodes(file: &Path, mb: u64) -> bool {
    let to = std::env::temp_dir().join(format!("dfv_cli_memory_{}.raw", std::process::id()));
    let out = Command::new(env!("CARGO_BIN_EXE_dfv_app"))
        .arg("decode")
        .args([file, Path::new("--raw"), &to])
        .env("DFV_POOL_THREADS", "32")
        .env_remove("DFV_RAW")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    for made in [&to, &to.with_extension("json")] {
        let _ = std::fs::remove_file(made);
    }
    match out.status.code() {
        Some(0) => true,
        Some(1) if said.contains("ran out of free memory") => false,
        other => panic!("{file:?} in {mb} MB ended with {other:x?}: {said}"),
    }
}

#[test]
fn decode_of_a_raw_with_too_little_memory_is_a_refusal() {
    let made = std::env::temp_dir().join(format!("dfv_cli_memory_{}.dng", std::process::id()));
    std::fs::write(&made, raws::dng(4800, 3200, 1, false)).unwrap();
    let job = job::Job::of_this_process();
    for file in ["photo.CR2", "canon_eos_2000d.cr2"].iter().filter_map(|n| raws::sample(n)).chain([made.clone()]) {
        let mut came = Vec::new();
        for mb in (60..=460).step_by(10) {
            job.set(Some(mb << 20));
            if decodes(&file, mb) {
                came.push(mb);
            }
        }
        eprintln!("{file:?} comes from {:?} MB", came.first());
        assert!(came.first().is_some_and(|&mb| (100..440).contains(&mb)) && came.windows(2).all(|m| m[1] == m[0] + 10), "{came:?}");
    }
    std::fs::remove_file(made).unwrap();
}
