//! A page that there is not the memory for at once is drawn in parts, and is the same page
//! (P6-L11). (With limits on memory: tests/no_memory_many.rs.)

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{PoisonError, RwLock};

use super::doc::ROOM;
use super::page::MOST;
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::how::How;
use crate::store::Store;

#[path = "../../tests/common/pages.rs"]
mod pages;

/// Written by the test that sets `ROOM`, which is every page's, and by those of `doc` that ask for
/// the last document, of which there is one; read by those whose pages must have all the memory
/// they ask for.
pub(super) static ALONE: RwLock<()> = RwLock::new(());

/// The width, the pixels and the warning of a page.
type Page = (u32, Vec<u8>, Option<String>);

fn opened(file: &std::path::Path, size: Option<(u32, u32)>, ram: u64) -> Result<Page, Error> {
    let store = Store::open_how(file, Budget { ram, workers: 4 }, How { size, ..How::default() })?;
    let (frame, outcome) = store.load_frame()?;
    Ok((store.header().width, frame.into_vec(), outcome.warning))
}

/// Where and by how much `got` is another page than `want`, if it is.
fn other(got: &Page, want: &Page) -> Option<String> {
    let far = got.1.iter().zip(&want.1).enumerate().filter(|(_, (a, b))| a != b);
    let (n, most, row) = far.fold((0, 0, 0), |(n, most, _), (i, (a, b))| (n + 1, a.abs_diff(*b).max(most), i as u32 / 3 / want.0));
    let same = n == 0 && got.1.len() == want.1.len() && got.2 == want.2;
    (!same).then(|| format!("{n} values, up to {most}, the last in row {row}; {:?} and not {:?}", got.2, want.2))
}

/// `file`, with scenes of no more than `most` rows.
fn drawn(file: &std::path::Path, size: Option<(u32, u32)>, most: u32) -> Option<Page> {
    // (Another test's page may be drawn in parts for it: the same.)
    MOST.store(most, Ordering::Relaxed);
    let done = opened(file, size, 4 << 30);
    MOST.store(u32::MAX, Ordering::Relaxed);
    match done {
        Ok(done) => Some(done),
        // (locked.pdf.)
        Err(e) if e.kind == ErrorKind::Unreadable => None,
        Err(e) => panic!("{}: {e:?}", file.display()),
    }
}

#[test]
fn a_page_in_parts_is_the_same_page() {
    let _here = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let folder = std::env::temp_dir().join(format!("dfv_pdf_parts_{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut files: Vec<PathBuf> = (0..24)
        .map(|seed| {
            let file = folder.join(format!("page{seed}.pdf"));
            std::fs::write(&file, pages::page(seed, &pages::curves(20))).unwrap();
            file
        })
        .collect();
    files.push(folder.join("photos.pdf"));
    std::fs::write(&files[24], pages::photos(9, 300)).unwrap();
    for (name, data) in pages::blended().into_iter().chain([("shadings", pages::shadings(2, true))]) {
        files.push(folder.join(format!("{name}.pdf")));
        std::fs::write(files.last().unwrap(), data).unwrap();
    }
    let fixtures = std::fs::read_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/pdf")).unwrap();
    files.extend(fixtures.map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "pdf")));
    assert!(files.len() > 50, "{}", files.len());
    let (mut wrong, mut same) = (Vec::new(), 0);
    for file in &files {
        // (Widths that are no whole tiles, and rows of a half that are none.)
        for size in [None, Some((701, 907))] {
            let Some(want) = drawn(file, size, u32::MAX) else { continue };
            for most in [600, 256] {
                let got = drawn(file, size, most).unwrap();
                match other(&got, &want) {
                    Some(how) => wrong.push(format!("{} at {size:?} in parts of {most}: {how}", file.display())),
                    None => same += 1,
                }
            }
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(wrong.is_empty(), "{} of {}:\n{}", wrong.len(), wrong.len() + same, wrong.join("\n"));
}

/// What may be kept of a page is a part of the memory that is free when it is opened, and a mask is
/// made at once where there is the memory for it: neither is seen on the page.
#[test]
fn a_page_with_little_free_memory_is_the_same_page() {
    let _alone = ALONE.write().unwrap_or_else(PoisonError::into_inner);
    let folder = std::env::temp_dir().join(format!("dfv_pdf_budgets_{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let words: String = (0..60).map(|i| format!("BT /F 11 Tf 0.9950 0.0998 -0.0998 0.9950 {} {}.37 Tm (Turned a little, line {i}) Tj ET\n", 40 + i % 7 * 50, 20 + i * 12)).collect();
    let font = "/Font<</F<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>>>";
    let pages = [
        ("words", pages::document(&(pages::curves(6000) + &words), font, &[]), None),
        ("all", pages::page(3, &pages::curves(3000)), None),
        ("photos", pages::photos(9, 300), Some((2100, 2718))),
        ("masks", pages::page(7, "/G2 gs 1 0 0 rg 50 50 500 700 re f /G3 gs\n"), Some((3100, 4012))),
        // (While a shading is made it takes 20 bytes for a pixel of all of it, in any part of the
        // page: with these pixels that is less than the 64 MB that there are at least.)
        ("shadings", pages::shadings(6, false), Some((1550, 2006))),
    ];
    let (mut wrong, mut same, mut in_words) = (Vec::new(), 0, 0);
    for (name, data, size) in pages {
        let file = folder.join(format!("{name}.pdf"));
        std::fs::write(&file, data).unwrap();
        let want = opened(&file, size, 32 << 30).unwrap();
        for (ram, room) in [(120, 4096), (200, 4096), (260, 4096), (350, 64), (460, 4096), (700, 4096), (1500, 64), (4096, 4096)] {
            ROOM.store(room << 20, Ordering::Relaxed);
            let got = opened(&file, size, ram << 20);
            ROOM.store(u64::MAX, Ordering::Relaxed);
            match got {
                Ok(got) => match other(&got, &want) {
                    Some(how) => wrong.push(format!("{name} with {ram} MB free, {room} at once: {how}")),
                    None => same += 1,
                },
                Err(e) if matches!(e.kind, ErrorKind::Memory | ErrorKind::TooBig) => {
                    assert!(ram < 460, "{name} with {ram} MB: {e:?}");
                    in_words += 1;
                }
                Err(e) => panic!("{name} with {ram} MB: {e:?}"),
            }
        }
    }
    std::fs::remove_dir_all(&folder).unwrap();
    println!("{same} the same, {in_words} in words");
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

/// Pages that are opened with little memory because a part of them takes less of it: a hundred soft
/// masks, of which only the drawn rows are kept, tiles that are more than is drawn at once
/// with any memory, so that the page has halves of its own, the same ones with much and with little,
/// and a mask of groups that have masks, each of which is looked through once for a half without it.
#[test]
fn what_is_large_opens_with_little_memory_too() {
    let _here = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let folder = std::env::temp_dir().join(format!("dfv_pdf_large_{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut wrong = Vec::new();
    let large = Some((4000, 5176));
    for (name, data, size, ram) in [
        ("masks", pages::masks(100), Some((2000, 2588)), 400),
        ("tiles", pages::full_tiles(30_000), large, 700),
        ("masks in masks", pages::deep_masks(3, 300), Some((1500, 1941)), 700),
    ] {
        let file = folder.join(format!("{name}.pdf"));
        std::fs::write(&file, data).unwrap();
        let from = std::time::Instant::now();
        let want = opened(&file, size, 32 << 30).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        match opened(&file, size, ram << 20) {
            Ok(got) => wrong.extend(other(&got, &want).map(|how| format!("{name} with {ram} MB free: {how}"))),
            Err(e) => wrong.push(format!("{name} with {ram} MB free: {e:?}")),
        }
        println!("{name}: {:.1} s", from.elapsed().as_secs_f64());
    }
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
}
