//! P4-7 (PHASE4_DESIGN 6.6, decision 21): the damage verdict from stage
//! one's walk of the scan, held against the separate check's.
//!
//! For every JPEG fixture (`native/target/fixtures`), every corpus JPEG
//! (`dfv-bench-data\corpus`, or `DFV_BENCH_DATA`; skipped when absent) and
//! damaged copies made here of the baseline fixtures (bytes flipped in the
//! scan, bytes left over before the end marker, a restart marker after the
//! last interval, fill bytes, the end marker gone, the file cut short): when
//! the two stages take the file, the load's verdict (`verdict_from_stage_one`,
//! the code the load runs) equals the separate check's (`damage_check_only`,
//! rules 1 and 2), and where stage one's walk settled it, `jpeg_check` counts
//! 0 damaged intervals (the same count: stage one passes only intervals the
//! check passes). Where it did not settle it, the load runs the check itself
//! (so the count is the check's own).
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py` first.

use std::fs;
use std::path::{Path, PathBuf};

use dfv_engine::jpeg::whole::{check_count, damage_check_only, verdict_from_stage_one};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

fn corpus() -> PathBuf {
    std::env::var_os("DFV_BENCH_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"))
        .join("corpus")
}

fn jpegs_in(dir: &Path, deep: bool, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if deep {
                jpegs_in(&p, deep, out);
            }
        } else if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg")) {
            out.push(p);
        }
    }
}

#[derive(Default)]
struct Tally {
    files: usize,
    /// The two stages took the file: the load's verdict is stage one's.
    taken: usize,
    /// ... and stage one's walk settled it alone (no second Huffman walk).
    settled: usize,
    damaged: usize,
}

/// The verdicts of one file agree; counted into `t`.
fn agree(name: &str, data: &[u8], t: &mut Tally) {
    t.files += 1;
    let Some(check) = damage_check_only(data) else {
        assert!(verdict_from_stage_one(data).is_none(), "{name}: stage one took a file this path does not read");
        return;
    };
    let Some((damaged, settled)) = verdict_from_stage_one(data) else { return };
    t.taken += 1;
    assert_eq!(damaged, check, "{name}: stage one's verdict {damaged}, the check's {check}");
    if settled {
        t.settled += 1;
        // Stage one passed every interval: so does the check.
        if let Some(n) = check_count(data) {
            assert_eq!(n, 0, "{name}: stage one passed it, the check counts {n} damaged intervals");
        }
    }
    if damaged {
        t.damaged += 1;
    }
}

/// Where the first scan's data starts (after its SOS segment) and where the
/// end marker is (the last `FF D9`).
fn scan_span(data: &[u8]) -> Option<(usize, usize)> {
    let h = dfv_engine::jpeg::segments::read_header(data).ok()?;
    let eoi = data.windows(2).rposition(|w| w == [0xFF, 0xD9])?;
    (h.scan < eoi).then_some((h.scan, eoi))
}

/// Damaged copies of a baseline file (none for a file without a scan and an end marker).
fn damaged_copies(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let Some((start, eoi)) = scan_span(data) else { return Vec::new() };
    let mut out = Vec::new();
    let len = eoi - start;
    // Bytes flipped across the scan (never into a marker byte).
    let mut s = 0x2545_F491u32;
    for i in 0..24 {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        let at = start + (s as usize) % len;
        let mut d = data.to_vec();
        let v = d[at] ^ (1 << (i % 8));
        if v == 0xFF || d[at] == 0xFF || (at > 0 && d[at - 1] == 0xFF) {
            continue;
        }
        d[at] = v;
        out.push((format!("flip {at}"), d));
    }
    let with = |at: usize, bytes: &[u8]| {
        let mut d = data[..at].to_vec();
        d.extend_from_slice(bytes);
        d.extend_from_slice(&data[at..]);
        d
    };
    out.push(("a byte left over before the end".into(), with(eoi, &[0x5A])));
    out.push(("three bytes left over before the end".into(), with(eoi, &[0x12, 0x34, 0x56])));
    out.push(("a restart marker after the last interval".into(), with(eoi, &[0xFF, 0xD3])));
    out.push(("fill bytes before the end".into(), with(eoi, &[0xFF, 0xFF])));
    out.push(("a comment after the scan".into(), with(eoi, &[0xFF, 0xFE, 0x00, 0x04, 0x41, 0x42])));
    out.push(("stuffing after the scan".into(), with(eoi, &[0xFF, 0x00])));
    out.push(("no end marker".into(), data[..eoi].to_vec()));
    out.push(("half an end marker".into(), data[..eoi + 1].to_vec()));
    for k in [1usize, 2, 3, 5] {
        out.push((format!("cut at {k}/6 of the scan"), data[..start + len * k / 6].to_vec()));
    }
    out
}

#[test]
fn stage_ones_verdict_is_the_checks_on_every_fixture_and_damaged_copy() {
    let mut files = Vec::new();
    jpegs_in(&fixtures(), false, &mut files);
    assert!(files.len() >= 50, "{} JPEG fixtures: run make.py", files.len());
    let mut t = Tally::default();
    let mut copies = Tally::default();
    for p in &files {
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let data = fs::read(p).unwrap();
        agree(&name, &data, &mut t);
        // The copies of every file the two stages take.
        if verdict_from_stage_one(&data).is_some() {
            for (what, d) in damaged_copies(&data) {
                agree(&format!("{name}, {what}"), &d, &mut copies);
            }
        }
    }
    println!(
        "fixtures: {} JPEGs, {} taken by the two stages, {} settled by stage one alone, {} damaged",
        t.files, t.taken, t.settled, t.damaged
    );
    println!(
        "damaged copies: {} files, {} taken, {} settled by stage one alone, {} damaged",
        copies.files, copies.taken, copies.settled, copies.damaged
    );
    assert!(t.taken >= 20 && t.settled >= 20, "too few fixtures went through stage one");
    assert!(copies.taken >= 100 && copies.damaged >= 50, "too few damaged copies went through stage one");
    // The clean ones end cleanly: stage one settles every undamaged taken fixture
    // that has a single scan (the separate walk runs only for odd ends).
    assert!(t.settled + t.damaged >= t.taken, "a clean fixture was not settled by stage one");
}

#[test]
fn stage_ones_verdict_is_the_checks_on_every_corpus_jpeg() {
    let dir = corpus();
    if !dir.is_dir() {
        eprintln!("the corpus' JPEGs are not there: skipped");
        return;
    }
    let mut files = Vec::new();
    jpegs_in(&dir, true, &mut files);
    let mut t = Tally::default();
    for p in &files {
        let data = fs::read(p).unwrap();
        agree(&p.display().to_string(), &data, &mut t);
    }
    println!(
        "corpus: {} JPEGs, {} taken by the two stages, {} settled by stage one alone, {} damaged",
        t.files, t.taken, t.settled, t.damaged
    );
    assert!(t.files >= 20, "{} corpus JPEGs", t.files);
    assert_eq!(t.settled, t.taken, "every corpus JPEG stage one takes is settled by it");
}
