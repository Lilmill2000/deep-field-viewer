//! The words with every font that is there. `DFV_FONTS` names more folders
//! with fonts in them (`a:b`), for a system that has few.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use dfv_engine::export::formats::SAVE;

use super::find::tests::{asked_anew, by_walking, folders_now, guessed};
use super::find::{Found, Slot};
use super::shape::BUILT_IN;
use super::*;
use crate::viewer::app_start::Viewer;
use crate::viewer::os::{Key, Mods};
use crate::viewer::tools::dialog::Dialog;
use crate::viewer::tools::{close, options};
use crate::viewer::ui::host::Host;
use crate::viewer::ui::paint::SystemFont;
use crate::viewer::ui::style::Style;
use crate::viewer::ui::{self, layout, paint, Control};
use crate::viewer::{words, App};

const NONE: Mods = Mods { shift: false, ctrl: false };
const SCALES: [u32; 3] = [96, 144, 192];

thread_local! {
    static INSTEAD: RefCell<Option<Arc<Found>>> = const { RefCell::new(None) };
    static STUMBLE: Cell<u32> = const { Cell::new(0) };
}

/// The fonts a test has chosen for this thread.
pub fn instead() -> Option<Arc<Found>> {
    INSTEAD.with_borrow(|i| i.clone())
}

/// A letter over which a font's rules stumble, for a test (`shape`).
pub fn stumble(letters: &[u32]) {
    let over = STUMBLE.get();
    assert!(over == 0 || !letters.contains(&over), "over U+{over:04X}, as a test wishes");
}

/// `work` with `found` for every font made on this thread.
fn with<T>(found: &Arc<Found>, work: impl FnOnce() -> T) -> T {
    INSTEAD.set(Some(found.clone()));
    let done = work();
    INSTEAD.set(None);
    done
}

fn only(files: &[&Path]) -> Arc<Found> {
    Arc::new(Found::new(files.iter().map(|f| Slot::at(f.to_path_buf())).collect()))
}

/// Every font that is fit for the window and is no bold or slanted one, by its file.
fn at_hand() -> Vec<PathBuf> {
    let more = std::env::var("DFV_FONTS").unwrap_or_default();
    let all = by_walking(&more.split(':').map(PathBuf::from).chain(folders_now()).collect::<Vec<_>>());
    let mut fonts: BTreeMap<String, PathBuf> = BTreeMap::new();
    for s in all.slots.iter().filter(|s| s.plain()) {
        if only(&[s.file()]).first().is_some() {
            fonts.entry(s.name()).or_insert(s.file().to_path_buf());
        }
    }
    // (Ubuntu's old names lead to its one new file.)
    let mut files: Vec<PathBuf> = fonts.into_values().filter_map(|f| f.canonicalize().ok()).collect();
    files.sort();
    files.dedup();
    files
}

fn file_name(file: &Path) -> String {
    file.file_name().unwrap().to_string_lossy().into_owned()
}

/// How much of `s` is seen when it is drawn in `r`, and in what is `more` wider and higher around it.
fn ink(font: &Font, r: (i32, i32), s: &str, align: Align, more: i32) -> u64 {
    let (w, h) = (r.0 + 2 * more, r.1 + 2 * more);
    let mut buf = BackBuffer::new(w, h).unwrap();
    buf.fill(Rect { x: 0, y: 0, w, h }, [0; 3]);
    // On the left it begins at the same place, in the middle it has the same middle.
    let at = if align == Align::Left { Rect { x: more, y: 0, w: r.0 + more, h } } else { Rect { x: 0, y: 0, w, h } };
    Painter::new(&mut buf, font).unwrap().text(at, s, [255; 3], align);
    buf.pixels().chunks_exact(4).map(|p| p[1] as u64).sum()
}

/// `s` has its place in `r`: nothing of it is cut.
fn fits(font: &Font, r: Rect, s: &str, align: Align, what: &str) {
    if s.trim().is_empty() {
        return;
    }
    assert!(font.width(s) <= r.w && font.height() <= r.h, "{what}: {s:?} is {} x {} in {r:?}", font.width(s), font.height());
    let (here, all) = (ink(font, (r.w, r.h), s, align, 0), ink(font, (r.w, r.h), s, align, 40));
    assert_eq!(here, all, "{what}: {s:?} is cut in {r:?}");
    assert!(all > 500, "{what}: {s:?} isn't seen");
}

/// The words of the bars as they are now, each in its place; in full screen
/// there is one bar, and the others have no place.
fn check_bars(a: &App, what: &str) {
    let font = a.chrome.font.as_ref().expect("a font");
    for (i, r) in a.bar.items.iter().enumerate().filter(|_| a.bar.visible) {
        fits(font, *r, a.bar.shown(i).unwrap_or(""), Align::Centre, what);
    }
    if a.chrome.hidden {
        return assert!(a.bar.visible);
    }
    for (r, tool) in a.chrome.buttons.iter().zip(&words::TOOLBAR) {
        let s = words::shown(tool.text.unwrap_or(""));
        fits(font, *r, s, Align::Centre, what);
        assert!(s.is_empty() || r.w >= font.width(s) + 8, "{what}: no room around {s:?}");
    }
    fits(font, a.chrome.switch, a.chrome.texts.smooth.map_or("", words::smoothing), Align::Centre, what);
    let (r, t) = (&a.chrome.status, &a.chrome.texts);
    fits(font, r.warn.unwrap_or_default(), &a.chrome.warn_shown, Align::Left, what);
    fits(font, r.msg, &a.chrome.msg_shown, Align::Left, what);
    fits(font, r.pixel, &t.pixel, Align::Left, what);
    fits(font, r.zoom, &t.zoom, Align::Left, what);
    fits(font, r.pages.unwrap_or_default(), &t.pages, Align::Left, what);
}

/// The boxes over the window: the options of "Save as" for each format that has
/// some, and what is asked at its close during a save.
fn boxes() -> Vec<(String, Dialog)> {
    let name = "carina-nebula-complex (3840 x 2160).tif";
    let mut all = Vec::new();
    for f in &SAVE {
        for lossless in [false, true].into_iter().filter(|l| f.quality > 0 && (!l || f.lossless)) {
            let summary = crate::viewer::tools::words::options(name, (12_345, 6_789), &[dfv_engine::export::Lost::Bits(16)]);
            all.push((format!("options_{}{}", f.key, if lossless { "_lossless" } else { "" }), options::dialog(f, &summary, (100, lossless), Host::new)));
        }
        all.push((format!("question_{}", f.key), close::dialog(name, f, Host::new)));
    }
    all
}

/// All words of the boxes have their places.
fn check_boxes(dpi: u32, what: &str) {
    let (style, font) = (Style::dark(dpi), Font::new(dpi).unwrap());
    let letters = SystemFont::new(&style).expect("a font");
    for (name, mut b) in boxes() {
        let what = format!("{what}, {name}");
        let (w, h) = b.size(dpi, (20_000, 20_000));
        let t = b.tree();
        ui::tests::check_places(t, Rect { x: 0, y: 0, w, h }, &style, &letters, &what);
        for n in t.nodes.iter().filter(|n| n.shown) {
            match n.control {
                Control::Button => fits(&font, n.hit, &n.words, Align::Centre, &what),
                Control::Label => {
                    let lines = layout::wrap(&letters, &n.words, n.hit.w);
                    lines.iter().for_each(|l| fits(&font, Rect { h: font.height(), ..n.hit }, l, Align::Left, &what));
                }
                _ => {}
            }
        }
    }
}

const PICTURE: &str = "carina-nebula-complex.png";

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv_text_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let px: Vec<u8> = (0..300 * 200).flat_map(|i| [(i % 300) as u8, (i / 300) as u8, 90]).collect();
    let mut png = Vec::new();
    dfv_core::api::png_write(&mut png, &px, 900, 300, 200, None, 0.0, 0, 3, 0, 200, 1, &AtomicI32::new(0)).unwrap();
    // Its checksum is wrong: shown, with a warning.
    let end = png.len() - 16;
    png[end] ^= 1;
    std::fs::write(dir.join(PICTURE), png).unwrap();
    dir
}

/// The window with a picture, a warning beside it, and its bar in full screen.
fn check_window(dir: &Path, dpi: u32, what: &str) {
    let of = |v: i32| v * dpi as i32 / 96;
    let v = Viewer::open_at(Some(dir.join(PICTURE)), (of(900), of(300)), dpi);
    v.until_shown(PICTURE);
    v.app(|a| {
        a.chrome.texts.pixel = words::pixel_label(Some((12_345, 6_789)), Some([1, 20, 255]), None);
        a.refresh_chrome(true);
        assert!(!a.chrome.warn_shown.is_empty(), "{what}: no warning");
        check_bars(a, what);
    });
    v.win.seen(|s| s.screen = (of(960), of(300)));
    assert!(crate::viewer::app_events::key(v.win, Key::F11, NONE, false));
    v.win.seen(|s| (s.in_front, s.pointer) = (true, Some((40, 0))));
    v.until("the bar down", |a| a.bar.down() && !a.bar.sliding());
    v.app(|a| check_bars(a, what));
}

fn everywhere(found: &Arc<Found>, dir: &Path, name: &str) {
    with(found, || {
        for dpi in SCALES {
            let what = format!("{name} at {dpi} dpi");
            check_window(dir, dpi, &what);
            check_boxes(dpi, &what);
        }
        ui::tests::everything_has_its_place();
        crate::viewer::tools::panel::tests::its_words_have_their_places();
    });
}

/// Every font there is, four at a time.
#[test]
fn words_have_their_places_in_every_font() {
    let dir = scratch("places");
    let fonts = at_hand();
    let names: Vec<String> = fonts.iter().map(|f| file_name(f)).collect();
    println!("{} fonts: {}", names.len(), names.join(", "));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        while let Some(file) = fonts.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
            everywhere(&only(&[file]), &dir, &file_name(file));
        }
    };
    std::thread::scope(|s| (0..4).for_each(|_| drop(s.spawn(work))));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn words_without_any_font() {
    let dir = scratch("none");
    everywhere(&Arc::new(Found::default()), &dir, "no font");
    std::fs::remove_dir_all(dir).unwrap();
}

/// What the system answers, and what is found without fontconfig.
#[test]
fn words_of_the_system() {
    let dir = scratch("system");
    let (asked, walked) = (find::found(), Arc::new(by_walking(&folders_now())));
    for (how, found) in [("fontconfig", &asked), ("the folders", &walked)] {
        let first = found.first().map(|i| found.slots[i].name());
        println!("by {how}: {first:?} and {} more", found.slots.len().saturating_sub(1));
        everywhere(found, &dir, how);
    }
    // A guess is a stopgap: the answer that came later is asked for.
    let guess = Arc::new(guessed());
    println!("the guess: {:?}", guess.first().map(|i| guess.slots[i].name()));
    assert!(!Font::with(guess, 96).is_current() && Font::new(96).unwrap().is_current());
    std::fs::remove_dir_all(dir).unwrap();
}

/// The answer comes when the window has words already: it takes them up.
#[test]
fn a_late_answer() {
    let dir = scratch("late");
    INSTEAD.set(Some(Arc::default()));
    let v = Viewer::open_at(Some(dir.join(PICTURE)), (900, 300), 96);
    v.until_shown(PICTURE);
    let now = |a: &mut App| {
        a.font_came();
        check_bars(a, "late");
        (a.chrome.font.as_ref().unwrap().pen.borrow().first, a.buf.as_mut().unwrap().pixels().to_vec())
    };
    let before = v.app(now);
    assert!(before.0 == BUILT_IN && v.app(now) == before);
    INSTEAD.set(Some(find::found()));
    let after = v.app(now);
    INSTEAD.set(None);
    if find::found().first().is_some() {
        assert!(after.0 != BUILT_IN && after.1 != before.1);
    }
    drop(v);
    // And the words of an empty window.
    INSTEAD.set(Some(Arc::default()));
    let v = Viewer::open_at(None, (900, 300), 96);
    v.until("the empty window's words", |a| a.empty_text.is_some());
    let hint = |a: &mut App| {
        a.font_came();
        let (r, b) = (a.empty_text.unwrap(), a.buf.as_mut().unwrap());
        let (wide, pixels) = (b.w, b.pixels());
        let row = |y: i32| &pixels[((y * wide + r.x) * 4) as usize..][..r.w as usize * 4];
        let all: Vec<u8> = (r.y..r.y + r.h).flat_map(row).copied().collect();
        assert!(all.chunks_exact(4).any(|p| p[0] > 100), "no words in {r:?}");
        all
    };
    let before = v.app(hint);
    INSTEAD.set(Some(find::found()));
    let after = v.app(hint);
    INSTEAD.set(None);
    assert!(find::found().first().is_none() || after != before);
    drop(v);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The pixels of `s`, from the first column that has some to the last.
fn drawn(font: &Font, s: &str) -> Vec<Vec<u8>> {
    let (w, h) = (font.width(s) + 40, 3 * font.height());
    let mut buf = BackBuffer::new(w, h).unwrap();
    buf.fill(Rect { x: 0, y: 0, w, h }, [0; 3]);
    Painter::new(&mut buf, font).unwrap().text(Rect { x: 20, y: 0, w: w - 20, h }, s, [255; 3], Align::Left);
    let px = buf.pixels();
    let column = |x: i32| (0..h).map(|y| px[((y * w + x) * 4 + 1) as usize]).collect::<Vec<u8>>();
    let all: Vec<Vec<u8>> = (0..w).map(column).collect();
    let lit = |c: &Vec<u8>| c.iter().any(|v| *v > 0);
    let from = all.iter().position(lit).unwrap_or(0);
    let to = all.iter().rposition(lit).map_or(0, |i| i + 1);
    all[from..to].to_vec()
}

/// Letters no font has are boxes, never nothing; what is never seen is nothing.
#[test]
fn every_letter_is_seen() {
    let walked = Arc::new(by_walking(&folders_now()));
    for (how, found) in [("asked", find::found()), ("walked", walked), ("no font", Arc::default())] {
        let font = Font::with(found, 96);
        let names = [
            "\u{56fe}\u{7247}", "\u{635}\u{648}\u{631}\u{629}", "\u{91a}\u{93f}\u{924}\u{94d}\u{930}", "\u{e23}\u{e39}\u{e1b}",
            "\u{5ea}\u{5de}\u{5d5}\u{5e0}\u{5d4}", "\u{1f30c}", "\u{1f469}\u{200d}\u{1f680}", "\u{2764}\u{fe0f}", "\u{378}", "\u{e0fff}",
            "\u{fffd}", "\n", "\u{7f}", "\u{85}", "\u{25c0}", "\u{25b6}", "\u{2715}", "\u{26a0}", "\u{2212}", "x\u{301}", "q\u{378}\u{20dd}",
        ];
        for s in names {
            assert!(!drawn(&font, s).is_empty(), "{how}: {s:?} isn't seen");
            assert!(font.width(s) > 0 && font.width(s) < 120, "{how}: {s:?} is {} wide", font.width(s));
        }
        for s in ["\u{200e}", "\u{feff}", "\u{202e}\u{202c}", "\u{ad}", "\u{200b}"] {
            assert_eq!((font.width(s), drawn(&font, s).len()), (0, 0), "{how}: {s:?}");
        }
        // A name can't be turned round by a character that isn't seen.
        assert_eq!(drawn(&font, "a\u{202e}gpj.exe"), drawn(&font, "agpj.exe"), "{how}");
        assert_eq!(drawn(&font, "a\tb"), drawn(&font, "a b"), "{how}");
        // One that isn't UTF-8 is shown with the usual sign for that.
        assert_ne!(drawn(&font, &String::from_utf8_lossy(b"caf\xe9.jpg")), drawn(&font, "caf.jpg"), "{how}");
        // A very long one.
        assert!(font.width(&"\u{56fe}a".repeat(3000)) > 3000);
    }
}

/// The font with all these letters that is asked first, or None (then there is nothing to test, and it says so).
fn font_with(letters: &str) -> Option<Font> {
    let has = |f: &PathBuf| {
        let found = only(&[f]);
        let map = found.slots[0].face().unwrap().font().charmap();
        letters.chars().all(|c| map.map(c) != 0)
    };
    let mut fonts = at_hand();
    fonts.sort_by_key(|f| !file_name(f).starts_with("DejaVuSans"));
    let file = fonts.into_iter().find(has);
    match &file {
        Some(f) => println!("{letters:?}: {f:?}"),
        None => println!("no font has {letters:?}: skipped"),
    }
    file.map(|f| Font::with(only(&[&f]), 192))
}

#[test]
fn from_the_right() {
    // Three Hebrew letters that look different: the first is on the right.
    let Some(font) = font_with("\u{5d0}\u{5d9}\u{5dd}") else { return };
    let [a, b, c] = ["\u{5d0}", "\u{5d9}", "\u{5dd}"].map(|s| drawn(&font, s));
    let all = drawn(&font, "\u{5d0}\u{5d9}\u{5dd}");
    assert_eq!((&all[..c.len()], &all[all.len() - a.len()..]), (&c[..], &a[..]));
    assert!(b != a && b != c);
    // In a line from the left, with a number: "ab", the number, the word, "c".
    let runs = |s: &str| -> Vec<u16> { font.pen.borrow_mut().line(s).glyphs.iter().map(|p| p.id).collect() };
    let digit = |s: &str| runs(s)[0];
    let line = runs("ab \u{5d0}\u{5d9} 12 c");
    let ids: Vec<u16> = line.iter().copied().filter(|i| *i != digit(" ")).collect();
    assert_eq!(ids, ["a", "b", "1", "2", "\u{5d9}", "\u{5d0}", "c"].map(digit));
    // What opens a bracket on the right closes it.
    assert_eq!(runs("\u{5d0}(\u{5d9})\u{5d0}"), ["\u{5d0}", "(", "\u{5d9}", ")", "\u{5d0}"].map(digit));
}

#[test]
fn arabic_letters_join() {
    let Some(font) = font_with("\u{628}\u{628}") else { return };
    let ids = |s: &str| -> Vec<u16> { font.pen.borrow_mut().line(s).glyphs.iter().map(|p| p.id).collect() };
    let alone = ids("\u{628}")[0];
    let word = ids("\u{628}\u{628}\u{628}");
    assert!(word.len() == 3 && !word.contains(&alone) && word[0] != word[1] && word[1] != word[2], "{alone}: {word:?}");
}

#[test]
fn marks_stand_on_their_letters() {
    let Some(font) = font_with("\u{e9}e\u{301}x") else { return };
    assert_eq!(font.width("e\u{301}"), font.width("e"));
    assert_eq!(drawn(&font, "e\u{301}"), drawn(&font, "\u{e9}"));
    let (x, marked) = (drawn(&font, "x"), drawn(&font, "x\u{301}"));
    assert!(marked.len() <= x.len() + 2 && marked != x);
}

/// Letters that reach over their edge aren't cut, and the same words are the
/// same pixels wherever they are drawn.
#[test]
fn edges_and_places() {
    for found in [find::found(), Arc::default()] {
        let font = Font::with(found, 96);
        for s in ["j", "f", "jf", "Wf", "\u{2026}", "fjord j", "(j)"] {
            let w = font.width(s);
            assert_eq!(ink(&font, (w, 30), s, Align::Left, 0), ink(&font, (w, 30), s, Align::Left, 40), "{s:?}");
        }
        let mut buf = BackBuffer::new(200, 60).unwrap();
        let mut at = |x: i32, y: i32, clip: i32| {
            buf.fill(Rect { x: 0, y: 0, w: 200, h: 60 }, [9, 9, 9]);
            Painter::new(&mut buf, &font).unwrap().text(Rect { x, y, w: clip, h: 24 }, "Fit 100%", [225, 225, 230], Align::Left);
            buf.copy_rect(Rect { x, y, w: 60, h: 24 })
        };
        let one = at(10, 5, 100);
        assert_eq!(one, at(77, 30, 100));
        // Over the edges, and no room at all: nothing outside, no panic.
        for (x, y, w) in [(-30, -10, 100), (180, 50, 100), (10, 10, 0), (300, 10, 50), (i32::MAX - 60, 0, 40)] {
            buf.fill(Rect { x: 0, y: 0, w: 200, h: 60 }, [0; 3]);
            let mut p = Painter::new(&mut buf, &font).unwrap();
            p.text(Rect { x, y, w, h: 24 }, "Fit 100%", [255; 3], Align::Left);
            p.text(Rect { x, y, w, h: 24 }, "Fit 100%", [255; 3], Align::Centre);
        }
        // Too long: it ends with the dots, whole.
        buf.fill(Rect { x: 0, y: 0, w: 200, h: 60 }, [0; 3]);
        Painter::new(&mut buf, &font).unwrap().text(Rect { x: 0, y: 0, w: 60, h: 24 }, "carina-nebula-complex.tif", [255; 3], Align::Left);
        let cut = font.elided("carina-nebula-complex.tif", 60);
        assert_eq!(buf.pixels().chunks_exact(4).map(|p| p[1] as u64).sum::<u64>(), ink(&font, (60, 24), &cut, Align::Left, 0));
    }
}

/// How dark words are: full in the middle of a stroke, and in all about what
/// FreeType makes of them (measured with it: see the design's note).
#[test]
fn words_have_their_colour() {
    for found in [find::found(), Arc::default()] {
        for dpi in SCALES {
            let font = Font::with(found.clone(), dpi);
            let most = drawn(&font, "Hill 114").into_iter().flatten().max().unwrap();
            assert!(most >= 200, "{dpi} dpi: {most}");
        }
    }
}

/// The caches don't grow without end, and what is thrown away comes again.
#[test]
fn what_is_kept_is_bounded() {
    let font = Font::with(find::found(), 288);
    let first = drawn(&font, "carina");
    for i in 0..4000u32 {
        let s: String = (0..6).filter_map(|k| char::from_u32(0x20 + (i * 7 + k * 131) % 0x3000)).collect();
        font.width(&s);
        drawn(&font, &s);
        let pen = font.pen.borrow();
        assert!(pen.pool.len() <= GLYPHS && pen.held <= LINES && pen.lines.len() <= LINES / 8);
    }
    assert_eq!(first, drawn(&font, "carina"));
}

// -- Names in many scripts ------------------------------------------------------------

/// Ordinary names, script by script; the marks that swash's rules lost, doubled
/// or set aside among them (PHASE6_DESIGN 4.2).
#[rustfmt::skip]
const NAMES: [&str; 60] = [
    "carina-nebula-complex (3840 x 2160).jpg",
    "AVATAR Ta Te To Wa We P. F, LT Ly fjord office affluent",
    "Caf\u{e9} \u{c5} \u{c7} \u{f1} \u{df} \u{e9} x\u{301} \u{1ec7} \u{1ed9} \u{1eef} \u{1eb5}",
    "\u{427}\u{451}\u{440}\u{43d}\u{43e}\u{435} \u{43c}\u{43e}\u{440}\u{435} \u{457} \u{490}",
    "\u{39f}\u{3c5}\u{3c1}\u{3b1}\u{3bd}\u{3cc}\u{3c2} \u{3ac}",
    "\u{935}\u{930}\u{94d}\u{937}\u{93e} 2023",
    "\u{938}\u{930}\u{94d}\u{926}\u{940} \u{915}\u{940} \u{936}\u{93e}\u{926}\u{940}",
    "\u{917}\u{930}\u{94d}\u{92e}\u{940} \u{915}\u{940} \u{91b}\u{941}\u{91f}\u{94d}\u{91f}\u{93f}\u{92f}\u{93e}\u{901}",
    "\u{915}\u{930}\u{94d}\u{92e} \u{914}\u{930} \u{927}\u{930}\u{94d}\u{92e}",
    "\u{91a}\u{93f}\u{924}\u{94d}\u{930} \u{915}\u{94d}\u{937}\u{947}\u{924}\u{94d}\u{930} \u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}",
    "\u{91c}\u{928}\u{94d}\u{92e}\u{926}\u{93f}\u{928} \u{915}\u{940} \u{92a}\u{93e}\u{930}\u{94d}\u{91f}\u{940}",
    "\u{930}\u{93e}\u{937}\u{94d}\u{91f}\u{94d}\u{930} \u{915}\u{94d}\u{937}\u{93f}\u{924}\u{93f}\u{91c} \u{935}\u{93f}\u{936}\u{94d}\u{935} \u{915}\u{93e}\u{930}\u{94d}\u{92f} \u{938}\u{942}\u{930}\u{94d}\u{92f}",
    "\u{935}\u{930}\u{94d}\u{937}\u{917}\u{93e}\u{901}\u{920} \u{92e}\u{93e}\u{930}\u{94d}\u{91a}",
    "\u{9b8}\u{9c2}\u{9b0}\u{9cd}\u{9af} \u{9a7}\u{9b0}\u{9cd}\u{9ae} \u{9aa}\u{9b0}\u{9cd}\u{9ac}\u{9a4} \u{9ae}\u{9be}\u{9b0}\u{9cd}\u{99a}",
    "\u{9ac}\u{9b0}\u{9cd}\u{9b7}\u{9be} \u{995}\u{9be}\u{9b0}\u{9cd}\u{9af} \u{9b8}\u{9cc}\u{9a8}\u{9cd}\u{9a6}\u{9b0}\u{9cd}\u{9af}",
    "\u{9ac}\u{9be}\u{982}\u{9b2}\u{9be} \u{995}\u{9c7}\u{9a8} \u{9ad}\u{9be}\u{9b2}\u{9cb} \u{995}\u{9cb} \u{995}\u{9cc}",
    "\u{995}\u{9cd}\u{9b7}\u{9c7}\u{9a4}\u{9cd}\u{9b0} \u{99c}\u{9a8}\u{9cd}\u{9ae}\u{9a6}\u{9bf}\u{9a8}",
    "\u{ab8}\u{ac2}\u{ab0}\u{acd}\u{aaf} \u{ab5}\u{ab0}\u{acd}\u{ab7} \u{aa7}\u{ab0}\u{acd}\u{aae} \u{aae}\u{abe}\u{ab0}\u{acd}\u{a9a}",
    "\u{a9a}\u{abf}\u{aa4}\u{acd}\u{ab0} \u{a97}\u{ac1}\u{a9c}\u{ab0}\u{abe}\u{aa4}\u{ac0}",
    "\u{a1a}\u{a3f}\u{a71}\u{a24}\u{a30} \u{a2a}\u{a70}\u{a1c}\u{a3e}\u{a2c}\u{a40}",
    "\u{b1a}\u{b3f}\u{b24}\u{b4d}\u{b30} \u{b38}\u{b42}\u{b30}\u{b4d}\u{b2f}\u{b4d}\u{b5f} \u{b13}\u{b21}\u{b3c}\u{b3f}\u{b06}",
    "\u{ba4}\u{bae}\u{bbf}\u{bb4}\u{bcd} \u{baa}\u{b9f}\u{bae}\u{bcd} \u{b95}\u{bcb}\u{baf}\u{bbf}\u{bb2}\u{bcd}",
    "\u{baa}\u{bc6}\u{b99}\u{bcd}\u{b95}\u{bb3}\u{bc2}\u{bb0}\u{bcd} \u{b95}\u{bca} \u{b95}\u{bcc} \u{b9a}\u{bc6}\u{ba9}\u{bcd}\u{ba9}\u{bc8}",
    "\u{c24}\u{c46}\u{c32}\u{c41}\u{c17}\u{c41} \u{c1a}\u{c3f}\u{c24}\u{c4d}\u{c30}\u{c02}",
    "\u{c38}\u{c42}\u{c30}\u{c4d}\u{c2f} \u{c39}\u{c48}\u{c26}\u{c30}\u{c3e}\u{c2c}\u{c3e}\u{c26}\u{c4d}",
    "\u{c2a}\u{c46}\u{c33}\u{c4d}\u{c32}\u{c3f} \u{c2b}\u{c4b}\u{c1f}\u{c4b}",
    "\u{c95}\u{ca8}\u{ccd}\u{ca8}\u{ca1} \u{c9a}\u{cbf}\u{ca4}\u{ccd}\u{cb0}",
    "\u{cb8}\u{cc2}\u{cb0}\u{ccd}\u{caf} \u{cb5}\u{cb0}\u{ccd}\u{cb7} \u{c95}\u{cbe}\u{cb0}\u{ccd}\u{caf} \u{cae}\u{cbe}\u{cb0}\u{ccd}\u{c9a}\u{ccd}",
    "\u{d2e}\u{d32}\u{d2f}\u{d3e}\u{d33}\u{d02} \u{d1a}\u{d3f}\u{d24}\u{d4d}\u{d30}\u{d02}",
    "\u{d15}\u{d4a}\u{d1a}\u{d4d}\u{d1a}\u{d3f} \u{d15}\u{d47}\u{d30}\u{d33}\u{d02} \u{d38}\u{d42}\u{d30}\u{d4d}\u{d2f}",
    "\u{dc3}\u{dd2}\u{d82}\u{dc4}\u{dbd} \u{db4}\u{dd2}\u{db1}\u{dca}\u{dad}\u{dd6}\u{dbb}\u{dba}",
    "\u{dc3}\u{dd6}\u{dbb}\u{dca}\u{dba} \u{d9a}\u{ddc}\u{dc5}\u{db9}",
    "\u{1797}\u{17b6}\u{179f}\u{17b6}\u{1781}\u{17d2}\u{1798}\u{17c2}\u{179a} \u{179a}\u{17bc}\u{1794}\u{1797}\u{17b6}\u{1796}",
    "\u{1796}\u{17d2}\u{179a}\u{17c7} \u{179f}\u{17d2}\u{179a}\u{17b8} \u{1780}\u{17be}\u{178f}",
    "\u{1019}\u{103c}\u{1014}\u{103a}\u{1019}\u{102c} \u{1013}\u{102c}\u{1010}\u{103a}\u{1015}\u{102f}\u{1036}",
    "\u{1000}\u{103c}\u{1031}\u{102c}\u{1004}\u{103a}",
    "\u{e9e}\u{eb2}\u{eaa}\u{eb2}\u{ea5}\u{eb2}\u{ea7} \u{eae}\u{eb9}\u{e9a}\u{e9e}\u{eb2}\u{e9a}",
    "\u{e99}\u{ec9}\u{eb3}",
    "\u{e20}\u{e32}\u{e1e}\u{e16}\u{e48}\u{e32}\u{e22} \u{e17}\u{e35}\u{e48} \u{e40}\u{e17}\u{e35}\u{e48}\u{e22}\u{e27}",
    "\u{e19}\u{e49}\u{e33} \u{e19}\u{e49}\u{e33}\u{e15}\u{e01} \u{e01}\u{e47}",
    "\u{f56}\u{f7c}\u{f51}\u{f0b}\u{f61}\u{f72}\u{f42}",
    "\u{635}\u{648}\u{631}\u{629} \u{627}\u{644}\u{639}\u{627}\u{626}\u{644}\u{629}",
    "\u{645}\u{62d}\u{645}\u{62f} \u{644}\u{627} \u{625}\u{644}\u{647}",
    "\u{639}\u{6a9}\u{633} \u{62e}\u{627}\u{646}\u{648}\u{627}\u{62f}\u{647} \u{6af}\u{686}\u{67e}\u{698}",
    "\u{5ea}\u{5de}\u{5d5}\u{5e0}\u{5d4} \u{5de}\u{5d4}\u{5d9}\u{5dd}",
    "\u{5e9}\u{5b8}\u{5c1}\u{5dc}\u{5d5}\u{5b9}\u{5dd}",
    "\u{72b}\u{720}\u{721}\u{710}",
    "\u{78b}\u{7a8}\u{788}\u{7ac}\u{780}\u{7a8}",
    "\u{12a0}\u{121b}\u{122d}\u{129b} \u{134e}\u{1276}",
    "\u{10e5}\u{10d0}\u{10e0}\u{10d7}\u{10e3}\u{10da}\u{10d8}",
    "\u{540}\u{561}\u{575}\u{565}\u{580}\u{565}\u{576}",
    "\u{56fe}\u{7247} \u{6d4b}\u{8bd5}",
    "\u{5199}\u{771f} \u{30a2}\u{30eb}\u{30d0}\u{30e0} \u{30ac}\u{30ae}\u{30b0}",
    "\u{d55c}\u{ad6d}\u{c5b4}\u{c0ac}\u{c9c4}",
    "\u{1f30c} \u{1f469}\u{1f680} \u{2764} \u{1f1e9}\u{1f1ea}",
    "\u{928}\u{908} \u{915}\u{93f}\u{924}\u{93e}\u{92c} \u{92e}\u{947}\u{902}",
    "\u{92e}\u{902}\u{926}\u{93f}\u{930} \u{926}\u{93f}\u{932}\u{94d}\u{932}\u{940}",
    "\u{b95}\u{bcd}\u{bb7} \u{bb8}\u{bcd}\u{bb0}\u{bc0}",
    "\u{e1c}\u{e39}\u{e49}\u{e43}\u{e2b}\u{e0d}\u{e48} \u{e1b}\u{e35}\u{e48} \u{e10}\u{e32}\u{e19}\u{e30}",
    "\u{938}\u{902}\u{938}\u{94d}\u{915}\u{943}\u{924}\u{92e}\u{94d} \u{950}",
];

/// Every font file that can be opened, those for one script alone too.
fn all_files() -> Vec<PathBuf> {
    let more = std::env::var("DFV_FONTS").unwrap_or_default();
    let all = by_walking(&more.split(':').map(PathBuf::from).chain(folders_now()).collect::<Vec<_>>());
    all.slots.iter().filter(|s| s.face().is_some()).map(|s| s.file().to_path_buf()).collect()
}

fn laid(font: &Font, s: &str) -> Vec<super::shape::Placed> {
    font.pen.borrow_mut().line(s).glyphs.clone()
}

/// HarfBuzz itself, where the system has it, to hold ours against.
struct HarfBuzz(*mut libc::c_void);

impl HarfBuzz {
    fn load() -> Option<HarfBuzz> {
        // SAFETY: the system's own library by its name; it stays loaded.
        let lib = unsafe { libc::dlopen(c"libharfbuzz.so.0".as_ptr(), libc::RTLD_NOW) };
        (!lib.is_null()).then_some(HarfBuzz(lib))
    }

    /// The glyphs of `s` and where they are, in units of the font.
    fn shape(&self, file: &Path, s: &str) -> Vec<(u16, i32, i32)> {
        type P = *mut libc::c_void;
        macro_rules! ask {
            ($name:literal ($($v:expr => $t:ty),*) $(-> $r:ty)?) => {{
                // SAFETY: a function of HarfBuzz by its name, in the shape its
                // header gives, called with what the calls before it returned.
                unsafe {
                    let f = libc::dlsym(self.0, concat!($name, "\0").as_ptr().cast());
                    assert!(!f.is_null(), $name);
                    std::mem::transmute::<P, unsafe extern "C" fn($($t),*) $(-> $r)?>(f)($($v),*)
                }
            }};
        }
        let name = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
        let blob = ask!("hb_blob_create_from_file"(name.as_ptr() => *const libc::c_char) -> P);
        let face = ask!("hb_face_create"(blob => P, 0 => u32) -> P);
        let font = ask!("hb_font_create"(face => P) -> P);
        let regular: [(u32, f32); 2] = [(u32::from_be_bytes(*b"wght"), 400.0), (u32::from_be_bytes(*b"wdth"), 100.0)];
        ask!("hb_font_set_variations"(font => P, regular.as_ptr().cast() => *const libc::c_void, 2 => u32));
        let buffer = ask!("hb_buffer_create"() -> P);
        ask!("hb_buffer_add_utf8"(buffer => P, s.as_ptr() => *const u8, s.len() as i32 => i32, 0 => u32, s.len() as i32 => i32));
        ask!("hb_buffer_guess_segment_properties"(buffer => P));
        ask!("hb_buffer_set_flags"(buffer => P, 1 | 2 | 8 => u32));
        ask!("hb_shape"(font => P, buffer => P, std::ptr::null() => *const libc::c_void, 0 => u32));
        let (mut n, mut m) = (0u32, 0u32);
        let infos = ask!("hb_buffer_get_glyph_infos"(buffer => P, &mut n => &mut u32) -> *const [u32; 5]);
        let places = ask!("hb_buffer_get_glyph_positions"(buffer => P, &mut m => &mut u32) -> *const [i32; 5]);
        let mut pen = 0;
        let glyphs = (0..n as usize).map(|i| {
            // SAFETY: `n` of each, which live as long as the buffer.
            let (g, p) = unsafe { (*infos.add(i), *places.add(i)) };
            pen += p[0];
            (g[0] as u16, pen - p[0] + p[2], p[3])
        });
        let glyphs = glyphs.collect();
        ask!("hb_buffer_destroy"(buffer => P));
        ask!("hb_font_destroy"(font => P));
        ask!("hb_face_destroy"(face => P));
        ask!("hb_blob_destroy"(blob => P));
        glyphs
    }
}

/// Each name's glyphs are HarfBuzz's own, at their places, in every font that
/// has its letters. (Another version of HarfBuzz may differ in a glyph: look at
/// what is printed before you look at the code.)
#[test]
fn names_in_many_scripts() {
    let Some(harfbuzz) = HarfBuzz::load() else { return println!("no HarfBuzz here: skipped") };
    let (mut same, mut seen, mut other) = (0, std::collections::BTreeSet::new(), Vec::new());
    for file in all_files() {
        let font = Font::with(only(&[&file]), 192);
        let face = font.found.slots[0].face().unwrap();
        // A space of 65 ems isn't taken as it is (a game's copy of Noto Sans CJK).
        let space = face.font().glyph_metrics(&face.coords).scale(1.0).advance_width(face.font().charmap().map(' '));
        for s in NAMES.iter().filter(|s| space < 8.0 || !s.contains(' ')) {
            let ours = laid(&font, s);
            if ours.iter().any(|g| g.font != 0) {
                continue; // It hasn't all letters.
            }
            let by = face.em / 24.0;
            let ours: Vec<(u16, i32, i32)> = ours.iter().map(|g| (g.id, (g.x * by).round() as i32, (g.y * by).round() as i32)).collect();
            let theirs = harfbuzz.shape(&file, s);
            let near = |(a, b): (&(u16, i32, i32), &(u16, i32, i32))| a.0 == b.0 && (a.1 - b.1).abs() < 3 && (a.2 - b.2).abs() < 3;
            if ours.len() == theirs.len() && ours.iter().zip(&theirs).all(near) {
                same += 1;
                seen.insert(*s);
            } else {
                other.push(format!("{} {s}:\n  {ours:?}\n  HarfBuzz {theirs:?}", file_name(&file)));
            }
        }
    }
    let never: Vec<_> = NAMES.iter().filter(|n| !seen.contains(*n)).collect();
    println!("{same} lines as HarfBuzz has them, {} of {} names; in no font here: {never:?}", seen.len(), NAMES.len());
    assert!(other.is_empty(), "{} lines are not as HarfBuzz has them:\n{}", other.len(), other.join("\n"));
}

/// A name is set the same way whatever was set before it: once the r over a
/// letter became another letter, one of the name before.
#[test]
fn names_one_after_another() {
    for file in all_files().iter().map(|f| only(&[f])).chain([find::found()]) {
        let all = Font::with(file.clone(), 144);
        for s in NAMES.iter().chain(NAMES.iter().rev()) {
            assert_eq!(laid(&all, s), laid(&Font::with(file.clone(), 144), s), "{s} in {}", file.slots[0].name());
        }
        assert_eq!(all.pen.borrow().left_out, 0);
        // A k, an m and the r over it: each once, and the same r over another letter.
        let ids = |s: &str| laid(&all, s).iter().filter(|g| g.font == 0).map(|g| g.id).collect::<Vec<u16>>();
        let [ka, ma, kam, karma] = ["\u{915}", "\u{92e}", "\u{915}\u{92e}", "\u{915}\u{930}\u{94d}\u{92e}"].map(ids);
        if kam.len() == 2 && file.slots.len() == 1 {
            assert_eq!((karma.len(), &karma[..2]), (3, &[ka[0], ma[0]][..]), "{}", file.slots[0].name());
            assert!(karma[2] != ka[0] && karma[2] != ma[0]);
        }
    }
}

/// A name over which the rules stumble has its letters all the same, one by
/// one, and the font stays for all others.
#[test]
fn a_name_is_no_reason_to_leave_a_font_out() {
    let files = all_files();
    for file in &files {
        let found = only(&[file]);
        let font = Font::with(found.clone(), 144);
        let first = font.pen.borrow().first;
        let before = NAMES.map(|s| laid(&font, s));
        for (letter, s) in [('a', "f(a)!"), ('\u{92e}', "\u{915}\u{930}\u{94d}\u{92e}"), ('\u{5d0}', "\u{5d0}(\u{5d1}"), ('\u{9b0}', "\u{9b8}\u{9c2}\u{9b0}\u{9cd}\u{9af}")] {
            STUMBLE.set(letter as u32);
            let plain = laid(&font, s);
            STUMBLE.set(0);
            assert_eq!(plain.len(), s.chars().count(), "{s} in {}: {plain:?}", file_name(file));
            assert!(plain.windows(2).all(|p| p[0].x <= p[1].x) && plain[0].x < plain[plain.len() - 1].x, "{plain:?}");
            // (It is kept as a line; the next one goes by the rules again.)
            font.pen.borrow_mut().lines.clear();
        }
        assert_eq!(NAMES.map(|s| laid(&font, s)), before, "{}", file_name(file));
        assert_eq!((font.pen.borrow().left_out, font.pen.borrow().first), (0, first));
        assert!(found.slots[0].face().is_some());
    }
}

/// The names of pictures as they are found: a name in pieces, marks without
/// their letters, letters of one script with the marks of another.
#[test]
fn odd_names() {
    let mut dice = Dice(0x1234_5678_9abc_def1);
    let letters: Vec<char> = NAMES.concat().chars().chain("\u{200d}\u{200c}\u{fe0f}\u{25cc}\u{34f}\u{2013}\u{0}\u{378}\u{e0061}".chars()).collect();
    for found in [find::found(), Arc::new(by_walking(&folders_now())), Arc::new(Found::new(all_files().into_iter().map(Slot::at).collect()))] {
        let font = Font::with(found, 96);
        let first = font.pen.borrow().first;
        // Over each of these swash's rules panicked.
        for s in ["\u{9b8}\u{9c2}\u{9b0}\u{9cd}\u{9af} \u{9a7}\u{9b0}\u{9cd}\u{9ae} \u{9aa}\u{9b0}\u{9cd}\u{9ac}\u{9a4} \u{9ae}\u{9be}\u{9b0}\u{9cd}\u{99a}.jpg", "\u{915}\u{930}\u{94d}\u{92e}", "\u{917}\u{930}\u{94d}\u{92e}\u{940}", "\u{2013}\u{94d}\u{915}\u{93f} \u{2013}\u{93f}\u{93f}.jpg"] {
            assert!(!drawn(&font, s).is_empty());
            assert_eq!((font.pen.borrow().left_out, font.pen.borrow().first), (0, first), "{s}");
        }
        for n in 0..3000 {
            let near = dice.next(letters.len());
            let pick = |dice: &mut Dice| letters[if dice.next(4) == 0 { dice.next(letters.len()) } else { (near + dice.next(30)) % letters.len() }];
            let s: String = (0..1 + dice.next(if n % 50 == 0 { 300 } else { 12 })).map(|_| pick(&mut dice)).collect();
            let w = font.width(&s);
            assert!((0..40 * s.len() as i32).contains(&w), "{s:?}: {w}");
            drawn(&font, &s);
        }
        assert_eq!((font.pen.borrow().left_out, font.pen.borrow().first), (0, first));
    }
}

/// A letter that no font has is asked for once, and by fontconfig's lists alone where there are some.
#[test]
fn a_letter_that_no_font_has() {
    // Old Egyptian with a mark: a syllable of two.
    let s = "\u{13000}\u{301}";
    let walked = Arc::new(by_walking(&folders_now()));
    // (Fonts of its own: other tests open those of `found()`.)
    for (how, found) in [("asked", Arc::new(asked_anew())), ("walked", walked), ("no font", Arc::default())] {
        let font = Font::with(found.clone(), 96);
        let open = |found: &Found| found.slots.iter().filter(|s| s.is_open()).count();
        let before = open(&found);
        let lists = !found.slots.is_empty() && found.slots.iter().all(|s| !s.may_have('\u{13000}'));
        let width = font.width(s);
        let kept = font.pen.borrow().kept.font_of('\u{13000}');
        if kept == Some(super::shape::BOX) {
            assert!(width > 0);
            assert!(!lists || open(&found) == before, "{how}: {} fonts were opened for it", open(&found) - before);
        }
        assert!(kept.is_some(), "{how}: it would be asked for again");
    }
}

/// The wide space of Chinese and Japanese is a space, not a box.
#[test]
fn a_wide_space() {
    for found in [find::found(), Arc::default()] {
        let font = Font::with(found, 96);
        assert!(drawn(&font, "\u{3000}").is_empty());
        assert!(font.width("a\u{3000}b") > font.width("ab") + 4);
    }
}

// -- Damaged fonts ----------------------------------------------------------------

/// Google's own Roboto states a wrong sum in its head: a font is no worse for that.
#[test]
fn a_wrong_sum_is_no_damage() {
    let file = std::env::temp_dir().join(format!("dfv_sum_{}.ttf", std::process::id()));
    let mut n = 0;
    for font in at_hand() {
        let mut data = std::fs::read(&font).unwrap();
        if data.starts_with(b"ttcf") {
            continue; // Its tables are elsewhere.
        }
        let tables = u16::from_be_bytes([data[4], data[5]]) as usize;
        for i in 0..tables {
            data[12 + 16 * i + 4] ^= 0x5a;
        }
        std::fs::write(&file, &data).unwrap();
        let (changed, whole) = (Font::with(only(&[&file]), 96), Font::with(only(&[&font]), 96));
        assert_eq!(changed.pen.borrow().first, 0, "{}", file_name(&font));
        assert_eq!(drawn(&changed, "carina-nebula"), drawn(&whole, "carina-nebula"));
        n += 1;
    }
    println!("{n} fonts");
    let _ = std::fs::remove_file(file);
}

/// A row of numbers that looks random and is the same each time.
struct Dice(u64);

impl Dice {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below.max(1) as u64) as usize
    }
}

/// A copy of `font` that is cut or changed: anywhere, or in one of its tables.
fn damaged(font: &[u8], dice: &mut Dice) -> Vec<u8> {
    let mut out = font.to_vec();
    let u32_of = |at: usize| font.get(at..at + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let head = if font.starts_with(b"ttcf") { u32_of(12) } else { 0 };
    let tables = font.get(head + 5).map_or(0, |n| *n as usize);
    let entry = |i: usize| head + 12 + 16 * i;
    // Every other time one with the rules for the glyphs, where there is most to go wrong.
    let rules: Vec<usize> = (0..tables).filter(|i| font.get(entry(*i)..).is_some_and(|t| t.starts_with(b"GSUB") || t.starts_with(b"GPOS"))).collect();
    let which = |dice: &mut Dice| if dice.next(2) == 0 && !rules.is_empty() { rules[dice.next(rules.len())] } else { dice.next(tables) };
    let table = |i: usize| (u32_of(entry(i) + 8), u32_of(entry(i) + 12));
    let odd = [0u8, 1, 0x7f, 0x80, 0xff];
    let way = dice.next(8);
    match way {
        0 => out.truncate(dice.next(font.len())),
        1 => {
            // From somewhere on: zeros, as a file whose end hasn't been written.
            let at = dice.next(font.len());
            out[at..].fill(0);
        }
        2 => {
            let at = head + dice.next(12 + 16 * tables);
            out[at] = odd[dice.next(5)];
        }
        3..=5 => {
            let (at, len) = table(which(dice));
            for _ in 0..1 + dice.next(6) {
                // Its first bytes say how much there is of everything.
                let i = at + if dice.next(2) == 0 { dice.next(len.min(64)) } else { dice.next(len) };
                if let Some(b) = out.get_mut(i) {
                    *b = if dice.next(2) == 0 { odd[dice.next(5)] } else { dice.next(256) as u8 };
                }
            }
        }
        6 => {
            let (at, len) = table(which(dice));
            let from = at + dice.next(len);
            let to = (from + 1 + dice.next(400)).min(font.len());
            if from < to {
                (from..to).for_each(|i| out[i] = dice.next(256) as u8);
            }
        }
        _ => {
            for _ in 0..1 + dice.next(200) {
                let at = dice.next(font.len());
                out[at] = dice.next(256) as u8;
            }
        }
    }
    out
}

/// No damaged font ends the program or keeps it waiting, and the words are
/// there all the same, from it or from another. `DFV_DAMAGED` sets how many.
#[test]
fn damaged_fonts() {
    let many = std::env::var("DFV_DAMAGED").ok().and_then(|n| n.parse().ok()).unwrap_or(1200usize);
    let from = std::env::var("DFV_DAMAGED_FROM").ok().and_then(|n| n.parse().ok()).unwrap_or(0usize);
    let walked = by_walking(&std::env::var("DFV_FONTS").unwrap_or_default().split(':').map(PathBuf::from).chain(folders_now()).collect::<Vec<_>>());
    let sources: Vec<PathBuf> = walked.slots.iter().map(|s| s.file().to_path_buf()).filter(|f| f.metadata().is_ok_and(|m| m.len() < 12 << 20)).collect();
    if sources.is_empty() {
        return println!("no font to damage: skipped");
    }
    let dir = std::env::temp_dir().join(format!("dfv_damaged_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (say, hear) = mpsc::channel();
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(from));
    for _ in 0..4 {
        let (say, next, sources, dir) = (say.clone(), next.clone(), sources.clone(), dir.clone());
        std::thread::spawn(move || loop {
            let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n >= from + many {
                return;
            }
            let mut dice = Dice(0x9e37_79b9_7f4a_7c15 ^ (n as u64 + 1).wrapping_mul(0x2545_f491_4f6c_dd1d));
            let source = &sources[n % sources.len()];
            let file = dir.join(format!("{n}.ttf"));
            std::fs::write(&file, damaged(&std::fs::read(source).unwrap(), &mut dice)).unwrap();
            let _ = say.send((n, source.clone(), None));
            let t = Instant::now();
            let found = only(&[&file, source]);
            let size = [96, 144, 192][n % 3];
            let mut bad = false;
            for first in [true, false] {
                // As the window's font, and as the one for a letter the first hasn't.
                let found = if first { found.clone() } else { only(&[Path::new("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"), &file]) };
                let font = Font::with(found, size);
                for s in ["Open\u{2026} Fit 100% \u{25c0} \u{2715}", "carina-nebula-complex.tif, fjord Ta VA", "\u{635}\u{648}\u{631}\u{629} \u{5ea}\u{5de}", "\u{91a}\u{93f}\u{924}\u{94d}\u{930} \u{e23}\u{e39}\u{e1b}", "\u{56fe}\u{7247} \u{1f30c}\u{1f469}\u{200d}\u{1f680}\u{2764}\u{fe0f}", "\u{1000}\u{1039}\u{1010}\u{1031} \u{110b}\u{1161}\u{11ab} \u{d55c}"] {
                    assert!(font.width(s) >= 0 && font.width(s) < 100_000);
                    assert!(!drawn(&font, s).is_empty(), "{n}: {s:?} of {source:?} isn't seen");
                }
                bad |= font.pen.borrow().left_out > 0;
            }
            std::fs::remove_file(&file).unwrap();
            let _ = say.send((n, source.clone(), Some((t.elapsed(), found.slots[0].face().is_some(), bad))));
        });
    }
    drop(say);
    let mut open: BTreeMap<usize, (PathBuf, Instant)> = BTreeMap::new();
    let (mut done, mut taken, mut bad, mut longest) = (0, 0, 0, (Duration::ZERO, 0));
    loop {
        match hear.recv_timeout(Duration::from_secs(1)) {
            Ok((n, source, None)) => drop(open.insert(n, (source, Instant::now()))),
            Ok((n, _, Some((took, sound, left_out)))) => {
                open.remove(&n);
                (done, taken, bad) = (done + 1, taken + sound as usize, bad + left_out as usize);
                longest = longest.max((took, n));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if let Some((n, (source, _))) = open.iter().find(|(_, (_, since))| since.elapsed() > Duration::from_secs(20)) {
            panic!("number {n}, a damaged {source:?}, takes more than 20 s ({done} done)");
        }
    }
    println!("{done} damaged fonts made of {}: {taken} used all the same, {bad} made swash panic; the longest took {:?} (number {})", sources.len(), longest.0, longest.1);
    assert_eq!((done, open.len()), (many, 0), "a thread ended: {:?}", open.keys());
    let _ = std::fs::remove_dir_all(dir);
}

/// The window's font is cut short or taken away while it is in use (an update
/// writes over it): new words come from the next one, else from the letters built in.
#[test]
fn a_font_cut_short_while_in_use() {
    let fonts = at_hand();
    let Some(font) = fonts.iter().find(|f| file_name(f).starts_with("DejaVuSans.")).or(fonts.first()) else { return println!("no font to cut: skipped") };
    let next = fonts.iter().find(|f| *f != font);
    let file = std::env::temp_dir().join(format!("dfv_cut_{}.ttf", std::process::id()));
    let long = std::fs::read(font).unwrap().len() as u64;
    for keep in [None, Some(0), Some(4096), Some(100_000), Some(400_000), Some(long / 2)] {
        for next in [next, None] {
            let last = Font::with(next.map_or(Arc::default(), |n| only(&[n])), 96);
            std::fs::copy(font, &file).unwrap();
            let found = only(&[Some(&file), next].into_iter().flatten().map(|f| &**f).collect::<Vec<_>>());
            let all = Font::with(found, 96);
            drawn(&all, "carina");
            match keep {
                Some(keep) => std::fs::File::options().write(true).open(&file).unwrap().set_len(keep.min(long - 1)).unwrap(),
                None => std::fs::remove_file(&file).unwrap(),
            }
            let what = format!("{keep:?} of {long} bytes, then {next:?}");
            for s in ["carina-nebula fjord.tif", "Zqx \u{416}\u{3a9} 12%", "carina"] {
                let ours = drawn(&all, s);
                // As if the file were whole, if what it takes is there still, or as the next one has it.
                let whole = ours == drawn(&Font::with(only(&[font]), 96), s);
                assert!(whole || ours == drawn(&last, s), "{what}: {s:?} is {} px wide", ours.len());
            }
        }
    }
    let _ = std::fs::remove_file(file);
}

// -- Measurements and pictures ------------------------------------------------------

fn private_kb() -> usize {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let of = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)?.trim().strip_suffix(" kB")?.trim().parse::<usize>().ok()).unwrap_or(0);
    of("Private_Dirty:")
}

/// The first words of a process: alone and by hand, a fresh process each time
/// (`-- --ignored measure_the_first_words --nocapture`). `DFV_WARM` waits that
/// many ms after `warm`, as the program does before its first frame is up;
/// `DFV_PATIENCE` ms, instead of 5, is what a font waits for the answer.
#[test]
#[ignore = "a measurement"]
fn measure_the_first_words() {
    let before = private_kb();
    let number = |name: &str| std::env::var(name).ok().and_then(|n| n.parse().ok()).map(Duration::from_millis);
    if let Some(time) = number("DFV_WARM") {
        warm(|| ());
        std::thread::sleep(time);
    }
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let mut buf = BackBuffer::new(1920, 64).unwrap();
    buf.fill(Rect { x: 0, y: 0, w: 1920, h: 64 }, [30; 3]);
    let t = Instant::now();
    let font = Font::with(find::found_within(number("DFV_PATIENCE").unwrap_or(Duration::from_millis(5))), 96);
    let made = ms(t);
    let mut p = Painter::new(&mut buf, &font).unwrap();
    p.text(Rect { x: 0, y: 0, w: 1920, h: 32 }, "Open\u{2026}", [225; 3], Align::Left);
    let first = ms(t);
    for tool in words::TOOLBAR.iter().filter_map(|t| t.text) {
        font.width(words::shown(tool));
        p.text(Rect { x: 0, y: 0, w: 1920, h: 32 }, words::shown(tool), [225; 3], Align::Left);
    }
    p.text(Rect { x: 0, y: 32, w: 1920, h: 32 }, words::VIEW_HINT, [225; 3], Align::Left);
    let bars = ms(t);
    let late = !font.is_current();
    let chinese = Instant::now();
    font.width("\u{56fe}\u{7247}");
    p.text(Rect { x: 0, y: 32, w: 1920, h: 32 }, "\u{56fe}\u{7247} \u{1f30c}", [225; 3], Align::Left);
    println!("Font::new {made:.2} ms, first words {first:.2} ms, the bars' {bars:.2} ms, a Chinese name {:.2} ms; memory {} KB; guessed: {late}", ms(chinese), private_kb() - before);
}

/// What a name costs whose letters the window's font hasn't, with fontconfig
/// and without it, when it is the first of its script and when it isn't.
#[test]
#[ignore = "a measurement"]
fn measure_names_in_many_scripts() {
    let more = std::env::var("DFV_FONTS").unwrap_or_default();
    let walked = by_walking(&more.split(':').map(PathBuf::from).chain(folders_now()).collect::<Vec<_>>());
    for (how, found) in [("fontconfig", find::found()), ("the folders", Arc::new(walked))] {
        let fonts = found.slots.len();
        let font = Font::with(found, 96);
        let all = |ending: &str| {
            let time = |s: &str| {
                let t = Instant::now();
                font.width(&format!("{s}{ending}"));
                t.elapsed().as_secs_f64() * 1e6
            };
            // The first ones: old Egyptian, which no font here has.
            let mut us: Vec<(f64, &str)> = ["\u{13000}\u{13001}"].iter().chain(&NAMES).map(|s| (time(s), *s)).collect();
            us.sort_by(|a, b| b.0.total_cmp(&a.0));
            us
        };
        for (what, us) in [("the first", all("")), ("the next", all(" (2).jpg"))] {
            let longest: Vec<String> = us[..4].iter().map(|(t, s)| format!("{t:.0} us {s}")).collect();
            println!("by {how}, {fonts} fonts, {what} {}: median {:.0} us, longest {}", us.len(), us[us.len() / 2].0, longest.join(", "));
        }
    }
}

/// What the words cost once they have been drawn, and with 60 names of files.
#[test]
#[ignore = "a measurement"]
fn measure_the_words() {
    let before = private_kb();
    let fonts = SCALES.map(|dpi| Font::new(dpi).unwrap());
    let mut buf = BackBuffer::new(3840, 100).unwrap();
    buf.fill(Rect { x: 0, y: 0, w: 3840, h: 100 }, [30; 3]);
    let base = private_kb();
    for (font, dpi) in fonts.iter().zip(SCALES) {
        let mut times = [Vec::new(), Vec::new(), Vec::new()];
        for k in 0..60 {
            let name = format!("carina-nebula-complex-{k:04}-\u{e9}\u{fc} (final {}).tif", k * 37);
            let t = Instant::now();
            let cut = font.elided(&words::opening(&name), 200);
            times[0].push(t.elapsed().as_secs_f64() * 1e6);
            let t = Instant::now();
            Painter::new(&mut buf, font).unwrap().text(Rect { x: 0, y: 0, w: 3840, h: 60 }, &cut, [225; 3], Align::Left);
            times[1].push(t.elapsed().as_secs_f64() * 1e6);
            let t = Instant::now();
            Painter::new(&mut buf, font).unwrap().text(Rect { x: 0, y: 0, w: 3840, h: 60 }, words::VIEW_HINT, [225; 3], Align::Left);
            times[2].push(t.elapsed().as_secs_f64() * 1e6);
        }
        let [cut, name, hint] = times.map(|mut v| {
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[v.len() - 1])
        });
        println!("{dpi} dpi, median and longest in us: a new name shortened {cut:.0?}, drawn {name:.0?}; the long line again {hint:.0?}");
    }
    println!("memory: {} KB with the fonts, {} KB with all words drawn", base - before, private_kb() - before);
    let dir = scratch("redraw");
    for dpi in SCALES {
        let of = |v: i32| v * dpi as i32 / 96;
        let v = Viewer::open_at(Some(dir.join(PICTURE)), (of(1920), of(600)), dpi);
        v.until_shown(PICTURE);
        let once = |_| {
            let t = Instant::now();
            v.app(|a| a.refresh_chrome(true));
            t.elapsed().as_secs_f64() * 1e3
        };
        let mut ms: Vec<f64> = (0..300).map(once).collect();
        ms.sort_by(f64::total_cmp);
        println!("{dpi} dpi, both bars drawn anew, {} px wide: median {:.3} ms, one in ten over {:.3}", of(1920), ms[150], ms[270]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn write_png(file: &Path, buf: &mut BackBuffer) {
    write_px(file, (buf.w as usize, buf.h as usize), buf.pixels());
}

fn write_px(file: &Path, (w, h): (usize, usize), px: &[u8]) {
    let rgb: Vec<u8> = px.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
    let mut out = Vec::new();
    dfv_core::api::png_write(&mut out, &rgb, w * 3, w as u32, h as u32, None, 0.0, 0, 2, 6, h as u32, 1, &AtomicI32::new(0)).unwrap();
    std::fs::write(file, out).unwrap();
}

/// Pictures of the bars and of the boxes, and of names in many scripts, into
/// the folder `DFV_PICTURES`, with the font `DFV_FONT` (a file) or the system's.
#[test]
#[ignore = "pictures to be looked at"]
fn pictures() {
    let Some(to) = std::env::var_os("DFV_PICTURES").map(PathBuf::from) else { return };
    let font = std::env::var("DFV_FONT").unwrap_or_default();
    let found = match &font[..] {
        "" => find::found(),
        "none" => Arc::default(),
        "walked" => Arc::new(by_walking(&folders_now())),
        file => {
            let more = std::env::var("DFV_FONTS").unwrap_or_default();
            let more = by_walking(&more.split(':').map(PathBuf::from).chain(folders_now()).collect::<Vec<_>>());
            Arc::new(Found::new(std::iter::once(Slot::at(file.into())).chain(more.slots).collect()))
        }
    };
    let name = Path::new(&font).file_stem().map_or("system".into(), |n| n.to_string_lossy().into_owned());
    let dir = scratch("pictures");
    with(&found, || {
        for dpi in SCALES {
            let of = |v: i32| v * dpi as i32 / 96;
            let v = Viewer::open_at(Some(dir.join(PICTURE)), (of(900), of(140)), dpi);
            v.until_shown(PICTURE);
            v.app(|a| {
                a.chrome.texts.pixel = words::pixel_label(Some((12_345, 6_789)), Some([1, 20, 255]), None);
                a.refresh_chrome(true);
                write_png(&to.join(format!("{name}_bars_{dpi}.png")), a.buf.as_mut().unwrap());
            });
            v.win.seen(|s| s.screen = (of(960), of(140)));
            assert!(crate::viewer::app_events::key(v.win, Key::F11, NONE, false));
            v.win.seen(|s| (s.in_front, s.pointer) = (true, Some((40, 0))));
            v.until("the bar down", |a| a.bar.down() && !a.bar.sliding());
            let (r, px) = v.app(|a| a.overlays().into_iter().max_by_key(|(r, _)| r.w).unwrap());
            write_px(&to.join(format!("{name}_full_{dpi}.png")), (r.w as usize, r.h as usize), &px);
            for (what, mut b) in boxes().into_iter().filter(|(what, _)| ["options_jxl", "options_jpeg", "question_jxl", "question_png"].contains(&&what[..])) {
                let (w, h) = b.size(dpi, (20_000, 20_000));
                let (style, mut buf) = (Style::dark(dpi), BackBuffer::new(w, h).unwrap());
                paint::draw(b.tree(), Rect { x: 0, y: 0, w, h }, &style, &mut SystemFont::new(&style).unwrap(), &mut buf);
                write_png(&to.join(format!("{name}_{what}_{dpi}.png")), &mut buf);
            }
            let names = [
                "\u{56fe}\u{7247} \u{6d4b}\u{8bd5} \u{5199}\u{771f}.jpg   \u{d55c}\u{ad6d}\u{c5b4} \u{110b}\u{1161}\u{11ab}.png",
                "\u{635}\u{648}\u{631}\u{629} 12 \u{645}\u{646} 34.jpg   \u{5ea}\u{5de}\u{5d5}\u{5e0}\u{5d4} (3).png",
                "\u{91a}\u{93f}\u{924}\u{94d}\u{930} \u{915}\u{94d}\u{937}\u{93f}.tif   \u{e23}\u{e39}\u{e1b}\u{e20}\u{e32}\u{e1e}\u{e17}\u{e35}\u{e48}.gif",
                "\u{1f30c} \u{1f469}\u{200d}\u{1f680} \u{2764}\u{fe0f} \u{1f1e9}\u{1f1ea}.webp  \u{25c0} \u{25b6} \u{2715} \u{26a0} \u{2212} \u{2026} \u{b7} \u{d7}",
                "Tr\u{e0}\u{301}n e\u{301}\u{323} x\u{301} caf\u{fffd}.jpg \u{378}\n\u{7f} \u{427}\u{435}\u{440}\u{43d}\u{43e}\u{435} \u{39f}\u{3c5}\u{3c1}",
                words::VIEW_HINT,
            ];
            let font = Font::new(dpi).unwrap();
            let high = font.height() + 4;
            let mut buf = BackBuffer::new(of(760), high * names.len() as i32).unwrap();
            buf.fill(Rect { x: 0, y: 0, w: of(760), h: high * names.len() as i32 }, [30, 30, 34]);
            for (i, s) in names.iter().enumerate() {
                Painter::new(&mut buf, &font).unwrap().text(Rect { x: 4, y: i as i32 * high, w: of(752), h: high }, s, [225, 225, 230], Align::Left);
            }
            write_png(&to.join(format!("{name}_names_{dpi}.png")), &mut buf);
            let mut buf = BackBuffer::new(of(500), high * NAMES.len() as i32).unwrap();
            buf.fill(Rect { x: 0, y: 0, w: of(500), h: high * NAMES.len() as i32 }, [30, 30, 34]);
            for (i, s) in NAMES.iter().enumerate() {
                Painter::new(&mut buf, &font).unwrap().text(Rect { x: 4, y: i as i32 * high, w: of(492), h: high }, s, [225, 225, 230], Align::Left);
            }
            write_png(&to.join(format!("{name}_scripts_{dpi}.png")), &mut buf);
        }
    });
    std::fs::remove_dir_all(dir).unwrap();
}

/// How much each letter covers, to be held against FreeType's.
#[test]
#[ignore = "a measurement"]
fn measure_the_weight() {
    for file in std::env::var("DFV_FONT").unwrap_or_default().split(':').filter(|f| !f.is_empty()) {
        for (dpi, px) in SCALES.into_iter().zip([12, 18, 24]) {
            let font = Font::with(only(&[Path::new(file)]), dpi);
            for c in '!'..='~' {
                let columns = drawn(&font, &c.to_string());
                let sum: u64 = columns.iter().flatten().map(|v| *v as u64).sum();
                let rows = (0..columns[0].len()).filter(|y| columns.iter().any(|c| c[*y] > 0)).count();
                println!("weight\t{file}\t{px}\t{c}\t{sum}\t{rows}");
            }
        }
    }
}
