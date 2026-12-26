//! The pages of a file in the viewer itself, on the null window. What is saved of
//! them is tested in `../crop/pages.rs`.

use std::path::{Path, PathBuf};

use dfv_engine::Kind;

use super::*;
use crate::viewer::app_events::{double_clicked, key, moved, pressed, released};
use crate::viewer::app_start::{pictures, Viewer};
use crate::viewer::cache::Cache;
use crate::viewer::os::{Ask, Key, Mods};
use crate::viewer::words::{self, TOOLBAR};

pub const NONE: Mods = Mods { shift: false, ctrl: false };
pub const CTRL: Mods = Mods { shift: false, ctrl: true };
const SHIFT: Mods = Mods { shift: true, ctrl: false };

const RED: [u8; 3] = [200, 30, 40];
const GREEN: [u8; 3] = [20, 180, 60];
const BLUE: [u8; 3] = [10, 60, 220];
const GREY: [u8; 3] = [90, 90, 90];

/// A TIFF file with a page of `size` for each of `sizes`, "Artist: page 1" and so on
/// among its details; `pixel` is asked with the page (from 0).
pub fn tiff(sizes: &[(u32, u32)], pixel: impl Fn(u32, u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut t = b"II*\0\x08\0\0\0".to_vec();
    for (n, &(w, h)) in sizes.iter().enumerate() {
        let at = t.len() as u32;
        let after = at + 2 + 10 * 12 + 4;
        let (bits, artist, rows) = (after, after + 6, after + 6 + 14);
        let next = if n + 1 < sizes.len() { (rows + w * h * 3).next_multiple_of(2) } else { 0 };
        t.extend(10u16.to_le_bytes());
        for (id, kind, count, v) in [
            (256u16, 4u16, 1u32, w),
            (257, 4, 1, h),
            (258, 3, 3, bits),
            (259, 3, 1, 1),
            (262, 3, 1, 2),
            (273, 4, 1, rows),
            (277, 3, 1, 3),
            (278, 4, 1, h),
            (279, 4, 1, w * h * 3),
            (315, 2, 14, artist),
        ] {
            t.extend([id.to_le_bytes(), kind.to_le_bytes()].concat());
            t.extend([count.to_le_bytes(), v.to_le_bytes()].concat());
        }
        t.extend(next.to_le_bytes());
        t.extend([8, 0, 8, 0, 8, 0]);
        t.extend(format!("this is page {}", n + 1).as_bytes());
        t.extend((0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| pixel(n as u32, x, y)));
        if next > 0 {
            t.resize(next as usize, 0);
        }
    }
    t
}

/// `n` pages of 8 x 8, all with the same pixels.
fn many(n: u32) -> Vec<u8> {
    let mut t = b"II*\0\xc8\0\0\0".to_vec();
    t.resize(200, 120);
    for i in 0..n {
        t.extend(8u16.to_le_bytes());
        for (id, v) in [(256u16, 8u32), (257, 8), (258, 8), (259, 1), (262, 1), (273, 8), (278, 8), (279, 64)] {
            t.extend([id.to_le_bytes(), 4u16.to_le_bytes()].concat());
            t.extend([1u32.to_le_bytes(), v.to_le_bytes()].concat());
        }
        let next = if i + 1 < n { t.len() as u32 + 4 } else { 0 };
        t.extend(next.to_le_bytes());
    }
    t
}

/// A folder with `1.tif`, `2.tif` of three pages, and `3.tif`.
fn folder(test: &str) -> PathBuf {
    let dir = pictures(&format!("pages-{test}"), &[("1.tif", 300, 200, GREY), ("3.tif", 200, 300, GREY)]);
    std::fs::write(dir.join("2.tif"), three()).unwrap();
    dir
}

fn three() -> Vec<u8> {
    tiff(&[(300, 200), (200, 300), (400, 100)], |n, _, _| [RED, GREEN, BLUE][n as usize])
}

fn open(dir: &Path, name: &str) -> Viewer {
    let v = Viewer::open(Some(dir.join(name)), (900, 641));
    v.until_shown(name);
    v
}

/// The page on the screen, from 1, once nothing waits; and it is that page's picture.
fn page(v: &Viewer) -> u32 {
    v.until("the page", |a| a.pending_path.is_none() && a.loaded.is_some() && a.complete && a.hit_after.is_none());
    assert!(v.win.run(std::time::Duration::from_secs(20), || v.win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())));
    let page = v.app(|a| a.picture.as_ref().unwrap().store.header().asked.page);
    page + 1
}

fn label(v: &Viewer) -> String {
    v.app(|a| a.chrome.texts.pages.clone())
}

fn name(v: &Viewer) -> String {
    v.app(|a| a.picture.as_ref().unwrap().store.header().path.file_name().unwrap().to_string_lossy().into_owned())
}

/// Where the arrow `i` is in the status bar.
fn arrow(v: &Viewer, i: usize) -> (i32, i32) {
    let r = v.app(|a| a.chrome.turns().expect("the arrows")[i]);
    (r.x + r.w / 2, r.y + r.h / 2)
}

fn click(v: &Viewer, (x, y): (i32, i32)) {
    moved(v.win, x, y, false, NONE);
    pressed(v.win, x, y, true, NONE);
    released(v.win, x, y, true, NONE);
}

#[test]
fn the_count() {
    let mut h = Header::new(Path::new("scan.tif"), Kind::Tiff);
    let of = |pages, more| Count { pages, more };
    assert_eq!((h.pages, Pages::in_file(&h, of(1, false))), (1, None));
    h.asked.page = 1;
    assert_eq!(Pages::in_file(&h, of(12, false)).unwrap().words(), "Page 2 of 12");
    assert_eq!(Pages::in_file(&h, of(12, true)).unwrap().words(), "Page 2 of 12 or more");
    // Nothing leads beyond the ends, nor to a last page nobody knows yet.
    let turns = |page, more| [Turn::Back, Turn::On, Turn::First, Turn::Last].map(|t| Pages { page, of: of(12, more) }.turn(t));
    assert_eq!(turns(0, false), [None, Some(1), None, Some(11)]);
    assert_eq!(turns(5, false), [Some(4), Some(6), Some(0), Some(11)]);
    assert_eq!(turns(11, false), [Some(10), None, Some(0), None]);
    assert_eq!(turns(5, true), [Some(4), Some(6), Some(0), None]);
}

#[test]
fn the_keys_go_through_the_pages() {
    let dir = folder("keys");
    let v = open(&dir, "2.tif");
    let middle = |v: &Viewer| v.colour_at(450, 325);
    assert_eq!((page(&v), label(&v), middle(&v)), (1, "Page 1 of 3".into(), RED));
    assert!(v.app(|a| a.chrome.texts.msg.starts_with("Loaded 300 ") && a.chrome.texts.msg.ends_with(words::PAGE_KEYS)));
    let steps = [
        (Key::PageDown, CTRL, 2, GREEN),
        (Key::PageDown, SHIFT, 3, BLUE),
        (Key::PageDown, CTRL, 3, BLUE), // (the end: it stays there)
        (Key::End, CTRL, 3, BLUE),
        (Key::PageUp, SHIFT, 2, GREEN),
        (Key::PageUp, CTRL, 1, RED),
        (Key::PageUp, CTRL, 1, RED),
        (Key::Home, CTRL, 1, RED),
        (Key::End, CTRL, 3, BLUE),
        (Key::Home, CTRL, 1, RED),
    ];
    for (n, (k, mods, want, colour)) in steps.into_iter().enumerate() {
        let (opens, was) = (v.app(|a| a.opener.counts().opens), page(&v));
        assert!(key(v.win, k, mods, false), "{n}");
        assert_eq!((page(&v), label(&v), middle(&v)), (want, format!("Page {want} of 3"), colour), "{n}");
        assert_eq!(v.app(|a| a.opener.counts().opens) - opens, (want != was) as u64, "{n}: opened once, or not at all");
        assert_eq!(name(&v), "2.tif");
        assert!(v.app(|a| a.view.fitted), "fitted, as another file is");
    }
    // Two presses, the second before the first page is there: two pages on.
    v.app(|a| a.opener.set_hold(true));
    for _ in 0..2 {
        assert!(key(v.win, Key::PageDown, CTRL, true));
    }
    v.app(|a| a.opener.set_hold(false));
    assert_eq!(page(&v), 3);
    // PgDn and PgUp go to other files from any page, and come back to the first.
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("3.tif");
    assert_eq!(label(&v), "");
    // A file with one page: these keys do what they did.
    assert!(!key(v.win, Key::End, CTRL, false) && !key(v.win, Key::Home, NONE, false));
    assert!(key(v.win, Key::PageUp, CTRL, false));
    v.until_shown("2.tif");
    assert_eq!((page(&v), label(&v)), (1, "Page 1 of 3".into()));
    // With another file on its way there is no page to go to.
    v.app(|a| a.opener.set_hold(true));
    assert!(key(v.win, Key::PageUp, NONE, false) && key(v.win, Key::PageDown, CTRL, false));
    v.app(|a| a.opener.set_hold(false));
    v.until_shown("1.tif");
    assert!(v.win.seen(|s| s.asked.is_empty()), "no box");
    v.end(dir);
}

/// The photos beside the file are read ahead once, however many pages are turned.
#[test]
fn turning_pages_keeps_what_was_read_ahead() {
    if super::super::super::cache::weak_pc() {
        return; // Nothing is read ahead there.
    }
    let dir = folder("kept-ahead");
    let v = Viewer::open_ahead(dir.join("2.tif"), (900, 641));
    v.until_shown("2.tif");
    let ahead = |v: &Viewer| {
        v.until("both read ahead", |a| a.cache.report().entries.len() == 2);
        v.app(|a| a.cache.report().stats)
    };
    let first = ahead(&v);
    for want in [2, 3, 2, 1, 2] {
        let turn = if want > page(&v) { Key::PageDown } else { Key::PageUp };
        assert!(key(v.win, turn, CTRL, false));
        // (Kept from the key on: not thrown away and read once more.)
        assert_eq!(v.app(|a| a.cache.report().entries.len()), 2);
        assert_eq!(page(&v), want);
    }
    let now = ahead(&v);
    assert_eq!((now.made, now.drops, now.cancelled), (first.made, first.drops, first.cancelled));
    // They are what the keys for another file show, at once, and what was turned
    // away from is read again from its first page.
    // (Whether that was read ahead again by the time it is asked for is the machine's affair:
    // it was, on GitHub's, and this counted both.)
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("3.tif");
    assert_eq!(v.app(|a| a.cache.report().stats.hits) - first.hits, 1);
    assert!(key(v.win, Key::PageUp, NONE, false));
    v.until_shown("2.tif");
    assert_eq!(page(&v), 1);
    // Another file opened lets go of them.
    v.until("read ahead", |a| !a.cache.report().entries.is_empty());
    let path = dir.join("1.tif");
    v.app(|a| a.open_path(path, super::super::super::opener::Trigger::Open));
    assert!(v.app(|a| a.cache.report().entries.is_empty()));
    v.until_shown("1.tif");
    v.end(dir);
}

#[test]
fn the_mouse_goes_through_the_pages() {
    let dir = folder("mouse");
    let v = open(&dir, "2.tif");
    let leads = |v: &Viewer| [0, 1].map(|i| arrow(v, i)).map(|(x, y)| v.app(|a| a.chrome.button_at(x, y)));
    let (back, on) = (Some(TOOLBAR.len()), Some(TOOLBAR.len() + 1));
    assert_eq!(leads(&v), [None, on]);
    for (i, want, now) in [(0, 1, [None, on]), (1, 2, [back, on]), (1, 3, [back, None]), (1, 3, [back, None]), (0, 2, [back, on]), (0, 1, [None, on])] {
        click(&v, arrow(&v, i));
        assert_eq!((page(&v), label(&v), leads(&v)), (want, format!("Page {want} of 3"), now));
    }
    // A double-click is two presses; one let go elsewhere is none.
    let (x, y) = arrow(&v, 1);
    pressed(v.win, x, y, true, NONE);
    released(v.win, x, y - 60, true, NONE);
    assert_eq!(page(&v), 1);
    pressed(v.win, x, y, true, NONE);
    released(v.win, x, y, true, NONE);
    double_clicked(v.win, x, y, NONE);
    released(v.win, x, y, true, NONE);
    assert_eq!(page(&v), 3);
    // Its words and arrows are drawn: other pixels than without them.
    let strip = |v: &Viewer| v.app(|a| a.buf.as_ref().unwrap().copy_rect(a.chrome.status.pages.unwrap()));
    let last = strip(&v);
    click(&v, arrow(&v, 0));
    assert_eq!(page(&v), 2);
    assert_ne!(strip(&v), last);
    // Full screen has no status bar: they are in the bar that slides down.
    assert!(key(v.win, Key::F11, NONE, false));
    assert!(v.app(|a| a.chrome.turns().is_none() && a.chrome.status.pages.is_none()));
    v.win.seen(|s| (s.in_front, s.pointer) = (true, Some((900, 0))));
    v.until("the bar down", |a| a.bar.down() && !a.bar.sliding());
    let at = |v: &Viewer, i: usize| v.app(|a| a.bar.items[TOOLBAR.len() + i]);
    let entry = |v: &Viewer, i: usize| {
        let r = at(v, i);
        (r.x + r.w / 2, r.y + r.h / 2)
    };
    for (i, want) in [(1, 3), (1, 3), (0, 2), (0, 1), (0, 1), (1, 2)] {
        let (x, y) = entry(&v, i);
        let was = v.app(|a| a.bar.at(x, y).is_some());
        assert_eq!(was, page(&v) != want);
        click(&v, entry(&v, i));
        assert_eq!(page(&v), want);
    }
    assert!(v.app(|a| a.bar.tips().iter().filter(|r| r.w > 0).count()) == 12, "ten entries and two arrows");
    // Another file there: the bar is as without pages.
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("3.tif");
    assert_eq!(v.app(|a| a.bar.items.len()), TOOLBAR.len());
    assert!(key(v.win, Key::F11, NONE, false));
    v.end(dir);
}

/// A page that can't be opened: a box says so, and the next press goes past it.
#[test]
fn past_a_page_that_will_not_open() {
    let dir = folder("bad");
    let mut t = three();
    // (The second page's Compression is one that nobody has.)
    let second = u32::from_le_bytes(t[130..134].try_into().unwrap()) as usize;
    let entry = second + 2 + 3 * 12;
    assert_eq!(t[entry..entry + 2], 259u16.to_le_bytes());
    t[entry + 8..entry + 10].copy_from_slice(&47_000u16.to_le_bytes());
    std::fs::write(dir.join("2.tif"), t).unwrap();
    let v = open(&dir, "2.tif");
    assert!(key(v.win, Key::PageDown, CTRL, false));
    assert_eq!(page(&v), 1);
    let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
    assert!(matches!(&asked[..], [Ask::Message { text, .. }] if text.starts_with("Can't open 2.tif")), "{asked:?}");
    assert_eq!(label(&v), "Page 1 of 3");
    assert!(key(v.win, Key::PageDown, CTRL, false));
    assert_eq!((page(&v), label(&v)), (3, "Page 3 of 3".into()));
    v.end(dir);
}

/// With reading ahead: another page is not what is kept of a file, and the first
/// one comes from what was kept. (A weak PC reads ahead after a page key only, and
/// keeps nothing, `Cache`'s P4-11: there each is opened anew, and shown as well.)
#[test]
fn pages_and_the_pictures_read_ahead() {
    let dir = folder("ahead");
    let v = open(&dir, "1.tif");
    v.app(|a| a.cache = Box::leak(Box::new(Cache::new(a.opener, true))));
    let ready = |v: &Viewer, name: &'static str| {
        v.until(name, move |a| {
            let r = a.cache.report();
            r.weak || r.entries.iter().any(|e| e.0.ends_with(name) && e.2.is_some())
        })
    };
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("2.tif");
    ready(&v, "3.tif");
    assert!(key(v.win, Key::PageDown, CTRL, false));
    assert_eq!(page(&v), 2);
    ready(&v, "3.tif");
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("3.tif");
    let r = v.app(|a| a.cache.report());
    if r.weak {
        println!("what comes from the cache, on a PC of so few processors or so little free memory: skipped");
    }
    assert!(r.weak || r.stats.hits >= 1);
    ready(&v, "2.tif");
    assert!(key(v.win, Key::PageUp, NONE, false));
    v.until_shown("2.tif");
    assert_eq!((page(&v), label(&v), v.colour_at(450, 325)), (1, "Page 1 of 3".into(), RED));
    assert!(v.app(|a| a.loaded_note.ends_with(words::PAGE_KEYS)));
    // From a picture that came that way.
    assert!(key(v.win, Key::PageDown, CTRL, false));
    assert_eq!((page(&v), v.colour_at(450, 325)), (2, GREEN));
    v.end(dir);
}

/// 100,000 pages: the first is shown before they are counted, the count is right in
/// the end, and isn't made again for the next page.
#[test]
fn a_count_that_grows() {
    const N: u32 = 100_000;
    let dir = folder("many");
    std::fs::write(dir.join("many.tif"), many(N)).unwrap();
    let v = open(&dir, "many.tif");
    let (header, first) = v.app(|a| {
        let s = &a.picture.as_ref().unwrap().store;
        (Count { pages: s.header().pages, more: s.header().more_pages }, a.chrome.texts.pages.clone())
    });
    assert!(header.more && header.pages < N, "opened before the count: {header:?}");
    println!("when it was opened: {header}, when it was shown: {first:?}");
    // While it is counted the keys of the pages are not those of the files.
    assert!(key(v.win, Key::PageDown, CTRL, false));
    assert_eq!(name(&v), "many.tif");
    v.until("the count", |a| a.chrome.texts.pages.ends_with(" of 100000"));
    assert!(v.app(|a| a.loaded_note.matches(words::PAGE_KEYS).count()) == 1);
    let end = std::time::Instant::now();
    assert!(key(v.win, Key::End, CTRL, false));
    assert_eq!((page(&v), label(&v)), (N, "Page 100000 of 100000".into()));
    println!("the last page: {:.0} ms", end.elapsed().as_secs_f64() * 1e3);
    assert!(key(v.win, Key::Home, CTRL, false));
    v.until("the first", |a| a.pending_path.is_none());
    let store = v.app(|a| a.picture.as_ref().unwrap().store.clone());
    assert!(store.header().more_pages);
    assert_eq!(store.pages(), Count { pages: N, more: false }, "known at once");
    assert_eq!((page(&v), label(&v)), (1, "Page 1 of 100000".into()));
    drop(store);
    v.end(dir);
}

/// The file has become another one since its pages were counted: they are counted anew.
#[test]
fn a_count_of_another_file() {
    let dir = folder("another");
    std::fs::write(dir.join("many.tif"), many(20_000)).unwrap();
    let v = open(&dir, "many.tif");
    v.until("the count", |a| a.chrome.texts.pages.ends_with(" of 20000"));
    std::fs::write(dir.join("many.tif"), many(10_000)).unwrap();
    assert!(key(v.win, Key::PageDown, CTRL, false));
    v.until("the new count", |a| a.chrome.texts.pages == "Page 2 of 10000");
    v.end(dir);
}

/// Not only TIFF: a fax in PCX pictures and the frames of an .im file.
#[test]
fn the_pages_of_old_kinds() {
    let dir = pictures("pages-old", &[("1.tif", 300, 200, GREY)]);
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/old");
    for (name, pages) in [("dcx_3.dcx", 3), ("im_frames.im", 2)] {
        std::fs::copy(from.join(name), dir.join(name)).unwrap();
        let v = open(&dir, name);
        assert_eq!((page(&v), label(&v)), (1, format!("Page 1 of {pages}")));
        assert!(key(v.win, Key::End, CTRL, false));
        assert_eq!((page(&v), label(&v)), (pages, format!("Page {pages} of {pages}")));
    }
    let v = open(&dir, "1.tif");
    v.end(dir);
}

/// What a file of one page costs is what it did: nothing is drawn or laid out for pages.
#[test]
fn one_page_has_nothing_of_it() {
    let dir = pictures("pages-one", &[("1.tif", 300, 200, GREY)]);
    let v = open(&dir, "1.tif");
    v.app(|a| {
        assert!(a.chrome.status.pages.is_none() && a.chrome.turns().is_none() && a.chrome.texts.pages.is_empty());
        assert!(!a.loaded_note.contains("pages") && a.tools.open.is_empty() && a.pages_here().is_none());
    });
    assert_eq!(super::name(&v.app(|a| a.picture.as_ref().unwrap().store.clone())), dir.join("1.tif"));
    v.end(dir);
}
