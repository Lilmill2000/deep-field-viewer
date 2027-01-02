//! macOS' words and its layer, without a window: the words are drawn into back
//! buffers, the layer by Core Animation into a bitmap. What needs a window and the
//! main thread (how long a change takes to hand over, the menu bar) is
//! `examples/mac_window.rs`. `native/ci/mac_window.py` runs all of it on GitHub's Macs.

use std::ffi::{c_void, CStr};
use std::ptr::null_mut;
use std::time::Instant;

use dfv_engine::export::formats::SAVE;

use super::mac_present::{Layer, Surface};
use super::mac_sys::{class, dictionary, send, CgRect, Id, Owned, Pool};
use super::mac_text::{srgb, Font, Painter, BGRX, LINES};
use crate::viewer::app_start::{tiff, Viewer};
use crate::viewer::chrome::{Chrome, Texts, TEXT};
use crate::viewer::render::{BackBuffer, Layout, Rect, WINDOW};
use crate::viewer::steps::alone;
use crate::viewer::text::Align;
use crate::viewer::tools::{close, dialog::Dialog, options};
use crate::viewer::ui::tests::{check_places, write_png};
use crate::viewer::ui::{host::Host, layout, paint, style::Style, Control};
use crate::viewer::{words, App};

const WHITE: [u8; 3] = [255; 3];

/// What this process has of the memory for itself, as Activity Monitor counts.
fn footprint() -> u64 {
    // SAFETY: numbers only; one of version 2 to write, as asked for.
    unsafe {
        let mut r: libc::rusage_info_v2 = std::mem::zeroed();
        let to = (&mut r as *mut libc::rusage_info_v2).cast();
        assert_eq!(libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, to), 0);
        r.ri_phys_footprint
    }
}

/// `s` in the middle of a black buffer: the pixels, blue first.
fn drawn(font: &Font, s: &str, w: i32, h: i32, colour: [u8; 3], align: Align) -> Vec<u8> {
    let mut b = BackBuffer::new(w, h).unwrap();
    Painter::new(&mut b, font).unwrap().text(Rect { x: 0, y: 0, w, h }, s, colour, align);
    b.pixels().to_vec()
}

fn lit(px: &[u8]) -> usize {
    px.chunks_exact(4).filter(|p| p[..3] != [0; 3]).count()
}

// ------------------------------------------------------------------ words

#[test]
fn widths_and_eliding() {
    let f = Font::new(96).expect("the system's font");
    assert_eq!(f.width(""), 0);
    let (a, b) = (f.width("Fit"), f.width("Crop / export"));
    // (Loosely: another macOS may have another San Francisco.)
    assert!((12..=20).contains(&a) && (60..=90).contains(&b), "{a} {b}");
    assert!((14..=18).contains(&f.height()), "{}", f.height());
    assert!(f.width("  100%  ") > f.width("100%") + 6, "the spaces at the end count");
    let long = "Scroll to zoom  \u{b7}  drag to pan  \u{b7}  double-click for 100% / fit";
    assert_eq!(f.elided(long, 10_000), long);
    let cut = f.elided(long, 120);
    let start = cut.trim_end_matches('\u{2026}');
    assert!(cut.ends_with('\u{2026}') && long.starts_with(start) && f.width(&cut) <= 120, "{cut}");
    let more: String = long.chars().take(start.chars().count() + 1).chain(Some('\u{2026}')).collect();
    assert!(f.width(&more) > 120, "{more}");
    // Twice the scaling, twice as wide: the same letters, not another size's.
    for (dpi, times) in [(144, 1.5), (192, 2.0), (288, 3.0)] {
        let g = Font::new(dpi).unwrap();
        for s in ["Fit", "Crop / export", long] {
            let (one, more) = (f.width(s) as f64, g.width(s) as f64);
            assert!(more <= (one * times).ceil() && more >= (one - 1.0) * times, "{s} at {dpi} dpi: {more}, {one} at 96");
        }
    }
}

/// Every letter comes from some font: none is left out, none is the box of a
/// letter that no font has.
#[test]
fn other_scripts_and_signs() {
    let f = Font::new(96).unwrap();
    let missing = drawn(&f, "\u{378}", 40, 32, WHITE, Align::Centre);
    let all = [
        ("arrows", "\u{25c0} \u{25b6} \u{2715} \u{26a0} \u{2212} \u{d7} \u{b7} \u{2026}"),
        ("Greek, Cyrillic", "\u{3a9} \u{436} \u{419}"),
        ("Hebrew", "\u{5d0} \u{5e9} \u{5dd}"),
        ("Arabic", "\u{635} \u{648} \u{631}"),
        ("Chinese, Japanese, Korean", "\u{56fe} \u{3042} \u{d55c}"),
        ("Thai, Hindi", "\u{e20} \u{939}"),
        ("emoji", "\u{1f30c} \u{1f408}"),
    ];
    for (what, letters) in all {
        for s in letters.split(' ') {
            let px = drawn(&f, s, 40, 32, WHITE, Align::Centre);
            assert!(lit(&px) > 3 && px != missing && f.width(s) > 0, "{what}: {s:?}, {} px", lit(&px));
        }
    }
    // The toolbar's signs are signs in the words' colour, no coloured pictures.
    for s in ["\u{25c0}", "\u{25b6}", "\u{2715}", "\u{26a0}", "\u{2212}"] {
        let px = drawn(&f, s, 40, 32, WHITE, Align::Centre);
        assert!(px.chunks_exact(4).all(|p| p[0] == p[1] && p[1] == p[2]), "{s} has a colour of its own");
    }
    let px = drawn(&f, "\u{1f30c}", 40, 32, WHITE, Align::Centre);
    assert!(px.chunks_exact(4).any(|p| p[0] != p[1]), "an emoji has its own");
}

/// The line runs from left to right whatever it begins with: the picture's size
/// stays at the right of a name in Hebrew, and the name itself runs from right to left.
#[test]
fn hebrew_and_arabic_in_a_line() {
    let f = Font::new(96).unwrap();
    let columns = |s: &str| -> Vec<bool> {
        let px = drawn(&f, s, 200, 32, WHITE, Align::Left);
        (0..200).map(|x| (0..32).any(|y| px[(y * 200 + x) * 4] > 60)).collect()
    };
    let first = |c: &[bool]| c.iter().position(|c| *c).unwrap();
    let last = |c: &[bool]| c.iter().rposition(|c| *c).unwrap();
    for name in ["\u{5ea}\u{5de}\u{5d5}\u{5e0}\u{5d4}", "\u{635}\u{648}\u{631}\u{629}"] {
        let (both, alone) = (columns(&format!("{name}  |||||")), columns(name));
        assert_eq!(both[..=last(&alone)], alone[..=last(&alone)], "{name:?} is not at the left");
        assert!(last(&both) > last(&alone) + 8 && first(&both) < 4, "{name:?}");
    }
    // Two letters the other way round: the first one is at the right.
    let (two, one) = (columns("\u{5d0}\u{5d5}"), columns("\u{5d5}"));
    let (w, left) = (last(&one) + 1, first(&one));
    assert_eq!(two[left..w], one[left..w], "the second letter isn't at the left");
}

/// Names no other program would write: nothing of them is lost, nothing stops.
#[test]
fn names_that_are_not_valid() {
    let f = Font::new(96).unwrap();
    let lossy = String::from_utf8_lossy(b"caf\xe9 \xff\xfe.jpg").into_owned();
    let (a, b) = (f.width("ab"), f.width("cd"));
    for odd in [&lossy, "ab\ncd", "ab\0cd", "ab\u{2028}cd", "ab\r\ncd", "ab\u{1b}cd", "ab\u{85}cd", "ab\u{fffd}cd", "ab\u{200b}cd"] {
        assert!(f.width(odd) >= a + b - 1, "{odd:?}: {}", f.width(odd));
        assert!(lit(&drawn(&f, odd, 200, 32, WHITE, Align::Left)) >= 60, "{odd:?}");
    }
    let end = |s: &str| {
        let px = drawn(&f, s, 200, 32, WHITE, Align::Left);
        (0..200).rfind(|x| (0..32).any(|y| px[(y * 200 + x) * 4] > 60)).unwrap() as i32
    };
    assert!(end("ab\ncd") >= f.width("ab") + 5, "what follows a new line is drawn, too");
    assert!(end("\u{202e}ab\u{fffd}cd") > 20, "a mark that turns the line round");
    // As long as a name can be, and longer.
    for s in ["\u{e9}".repeat(255), "x".repeat(200_000)] {
        let cut = f.elided(&s, 300);
        assert!(cut.ends_with('\u{2026}') && f.width(&cut) <= 300, "{} letters", cut.chars().count());
        assert!(lit(&drawn(&f, &s, 300, 32, WHITE, Align::Left)) > 0);
    }
    // Accents without a letter are as wide as nothing: there is nothing to cut.
    let accents = "\u{301}".repeat(5000);
    assert!(f.elided(&accents, 300) == accents || f.width(&accents) > 300);
    drawn(&f, &accents, 300, 32, WHITE, Align::Left);
}

/// Grey edges: every pixel is between the paper and the words, all three
/// channels alike; and where a letter covers a pixel whole, the words' very colour.
#[test]
fn the_edges_have_no_colours() {
    let f = Font::new(96).unwrap();
    for (paper, ink) in [([37, 37, 40], TEXT), ([16, 16, 18], [120, 120, 128]), (WINDOW, [227, 179, 65]), ([255; 3], [0; 3])] {
        let mut b = BackBuffer::new(400, 32).unwrap();
        let r = Rect { x: 0, y: 0, w: 400, h: 32 };
        b.fill(r, paper);
        Painter::new(&mut b, &f).unwrap().text(r, "I |||| Crop / export \u{2588} \u{2212} \u{25b6}", ink, Align::Left);
        let mut whole = 0;
        for p in b.pixels().chunks_exact(4) {
            let at: Vec<f64> = (0..3).filter(|c| ink[*c] != paper[*c]).map(|c| (p[2 - c] as f64 - paper[c] as f64) / (ink[c] as f64 - paper[c] as f64)).collect();
            let (low, high) = (at.iter().copied().fold(2.0, f64::min), at.iter().copied().fold(-1.0, f64::max));
            assert!(low > -0.02 && high < 1.02 && high - low < 0.06, "{p:?} between {paper:?} and {ink:?}");
            whole += (p[..3] == [ink[2], ink[1], ink[0]]) as usize;
        }
        assert!(whole > 20, "only {whole} pixels are {ink:?}");
    }
}

/// Nothing is drawn outside the rectangle, and what is in it is drawn from its left
/// or in its middle, at the same height at any place.
#[test]
fn words_stay_in_their_place() {
    let f = Font::new(144).unwrap();
    let whole = drawn(&f, "Wg\u{c5}\u{fdfd}", 200, 60, WHITE, Align::Left);
    for r in [Rect { x: 31, y: 7, w: 50, h: 40 }, Rect { x: 180, y: 41, w: 61, h: 9 }, Rect { x: -20, y: -9, w: 60, h: 30 }, Rect { x: 230, y: 80, w: 60, h: 40 }] {
        for align in [Align::Left, Align::Centre] {
            let mut b = BackBuffer::new(241, 97).unwrap();
            Painter::new(&mut b, &f).unwrap().text(r, "Wg\u{c5}\u{fdfd}", WHITE, align);
            for (i, p) in b.pixels().chunks_exact(4).enumerate() {
                let (x, y) = (i as i32 % 241, i as i32 / 241);
                let inside = x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
                assert!(inside || p[..3] == [0; 3], "{r:?} {align:?}: a pixel at {x}, {y}");
            }
        }
    }
    let mut b = BackBuffer::new(300, 200).unwrap();
    Painter::new(&mut b, &f).unwrap().text(Rect { x: 83, y: 71, w: 200, h: 60 }, "Wg\u{c5}\u{fdfd}", WHITE, Align::Left);
    assert!(b.copy_rect(Rect { x: 83, y: 71, w: 200, h: 60 }) == whole, "the same at another place");
    // In the middle: as much room at the left as at the right.
    let px = drawn(&f, "HHHH", 200, 60, WHITE, Align::Centre);
    let lit = |x: &i32| (0..60).any(|y| px[(y * 200 + *x as usize) * 4] > 60);
    let (l, r) = ((0..200).find(lit).unwrap(), 199 - (0..200).rfind(lit).unwrap());
    assert!((l - r).abs() <= 3, "{l} {r}");
    for r in [Rect { w: 0, ..Rect::default() }, Rect { x: 5, y: 5, w: -3, h: 9 }] {
        Painter::new(&mut b, &f).unwrap().text(r, "nothing", WHITE, Align::Left);
    }
}

/// How much of `s` is seen when it is drawn in a place as large as `r`, and in one
/// that is `more` wider and higher around it.
fn ink(font: &Font, r: (i32, i32), s: &str, align: Align, more: i32) -> u64 {
    let (w, h) = (r.0 + 2 * more, r.1 + 2 * more);
    let mut b = BackBuffer::new(w, h).unwrap();
    // On the left it begins at the same place, in the middle it has the same middle.
    let at = if align == Align::Left { Rect { x: more, y: 0, w: r.0 + more, h } } else { Rect { x: 0, y: 0, w, h } };
    Painter::new(&mut b, font).unwrap().text(at, s, WHITE, align);
    b.pixels().chunks_exact(4).map(|p| p[1] as u64).sum()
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

/// The words of the bars as they are now, each in its place; in full screen there is
/// one bar, and the others have no place.
fn check_bars(a: &App, what: &str) {
    let font = a.chrome.font.as_ref().expect("a font");
    for (i, r) in a.bar.items.iter().enumerate().filter(|_| a.bar.visible) {
        fits(font, *r, a.bar.shown(i).unwrap_or(""), Align::Centre, what);
    }
    if a.chrome.hidden {
        return assert!(a.bar.visible);
    }
    for (r, tool) in a.chrome.buttons.iter().zip(&words::TOOLBAR) {
        fits(font, *r, words::shown(tool.text.unwrap_or("")), Align::Centre, what);
    }
    fits(font, a.chrome.switch, a.chrome.texts.smooth.map_or("", words::smoothing), Align::Centre, what);
    let (r, t) = (&a.chrome.status, &a.chrome.texts);
    assert_eq!((&a.chrome.warn_shown, &a.chrome.msg_shown), (&t.warn, &t.msg), "{what}: cut");
    for (r, s) in [(r.warn, &t.warn), (Some(r.msg), &t.msg), (Some(r.pixel), &t.pixel), (Some(r.zoom), &t.zoom), (r.pages, &t.pages)] {
        fits(font, r.unwrap_or_default(), s, Align::Left, what);
    }
}

/// The boxes over the window: the options of "Save as" for each format that has some,
/// and what is asked when the window is closed during a save.
fn boxes() -> Vec<(String, Dialog)> {
    let name = "carina-nebula-complex (3840 x 2160).tif";
    let mut all = Vec::new();
    for f in &SAVE {
        for lossless in [false, true].into_iter().filter(|l| f.quality > 0 && (!l || f.lossless)) {
            let summary = crate::viewer::tools::words::options(name, (12_345, 6_789), &[dfv_engine::export::Lost::Bits(16)]);
            all.push((format!("options of {}, lossless {lossless}", f.key), options::dialog(f, &summary, (100, lossless), Host::new)));
        }
        all.push((format!("question of {}", f.key), close::dialog(name, f, Host::new)));
    }
    all
}

/// All words of the window have their places: both bars with a warning, the one of full
/// screen, the boxes. (The panel's: `tools::panel::tests::its_words_have_their_places`.)
#[test]
fn every_word_has_its_place() {
    let dir = std::env::temp_dir().join(format!("dfv-mac-places-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("carina.tif"), tiff(300, 200, |x, y| [x as u8, y as u8, 90])).unwrap();
    for dpi in [96, 120, 144, 192, 288] {
        let what = format!("at {dpi} dpi");
        let of = |v: i32| v * dpi as i32 / 96;
        let v = Viewer::open_at(Some(dir.join("carina.tif")), (of(1100), of(300)), dpi);
        v.until_shown("carina.tif");
        v.app(|a| {
            a.chrome.texts.warn = words::warning("carina.tif", "The file is damaged.");
            a.chrome.texts.pages = "Page 2 of 5  ".into();
            a.chrome.texts.pixel = words::pixel_label(Some((45_679, 28_405)), Some([255, 128, 200]), None);
            let l = &a.layout;
            a.chrome.update(a.buf.as_mut().unwrap(), l.toolbar, l.status, true);
            check_bars(a, &what);
        });
        v.win.seen(|s| s.screen = (of(960), of(300)));
        assert!(crate::viewer::app_events::key(v.win, super::Key::F11, super::Mods::default(), false));
        v.win.seen(|s| (s.in_front, s.pointer) = (true, Some((40, 0))));
        v.until("the bar down", |a| a.bar.down() && !a.bar.sliding());
        v.app(|a| check_bars(a, &what));
        drop(v);

        let (style, font) = (Style::dark(dpi), Font::new(dpi).unwrap());
        let letters = paint::SystemFont::new(&style).unwrap();
        for (name, mut b) in boxes() {
            let what = format!("{what}, {name}");
            let (w, h) = b.size(dpi, (20_000, 20_000));
            check_places(b.tree(), Rect { x: 0, y: 0, w, h }, &style, &letters, &what);
            for n in b.tree().nodes.iter().filter(|n| n.shown) {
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
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The bars and other scripts with the system's font as PNG files, to
/// look at: `DFV_LOOK=folder`.
#[test]
#[ignore = "writes pictures to look at"]
fn to_look_at() {
    let Some(dir) = std::env::var_os("DFV_LOOK").map(std::path::PathBuf::from) else { return };
    let save = |name: String, b: &BackBuffer, r: Rect| {
        let rgb: Vec<u8> = b.copy_rect(r).chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
        write_png(&dir.join(name), (r.w as usize, r.h as usize), &rgb);
    };
    for dpi in [96, 144, 192] {
        let s = |v: i32| v * dpi as i32 / 96;
        let mut c = Chrome::new();
        assert!(c.ensure_font(dpi));
        c.texts = Texts {
            msg: "\u{5ea}\u{5de}\u{5d5}\u{5e0}\u{5d4} \u{56fe}\u{7247} \u{1f30c}.tif  45,680 \u{d7} 28,406 px in 0.42 s".into(),
            warn: words::warning("carina.tif", "The file is damaged."),
            pages: "Page 2 of 5  ".into(),
            pixel: words::pixel_label(Some((45_679, 28_405)), Some([255, 128, 200]), None),
            zoom: words::zoom_label(Some(1.0)),
            ..Texts::default()
        };
        let high = 100;
        let l = Layout::new(s(1200), s(high), dpi);
        let mut b = BackBuffer::new(s(1200), s(high)).unwrap();
        c.update(&mut b, l.toolbar, l.status, true);
        save(format!("bars_{dpi}.png"), &b, Rect { x: 0, y: 0, w: s(1200), h: s(high) });
    }
}

/// Warmed up on another thread, words are the same as without, and nothing waits for it.
#[test]
fn warmed_up() {
    let before = drawn(&Font::new(96).unwrap(), "Open", 64, 32, WHITE, Align::Left);
    let all: Vec<_> = (0..8).map(|_| super::mac_text::warming().unwrap()).collect();
    assert!(drawn(&Font::new(96).unwrap(), "Open", 64, 32, WHITE, Align::Left) == before);
    all.into_iter().for_each(|t| t.join().unwrap());
}

/// A font keeps so many lines and no more, the ones last used; and draws the same with them.
#[test]
fn the_lines_kept() {
    let f = Font::new(96).unwrap();
    let first = drawn(&f, "Full screen", 100, 30, WHITE, Align::Left);
    for i in 0..3 * LINES {
        f.width(&i.to_string());
        f.width("Full screen");
        assert!(f.lines_kept() <= LINES);
    }
    assert_eq!(f.lines_kept(), LINES);
    assert!(drawn(&f, "Full screen", 100, 30, WHITE, Align::Left) == first);
    assert_eq!(f.lines_kept(), LINES);
}

/// Windows on two threads, each with a font of its own: the same pixels as alone.
#[test]
fn threads_with_fonts_of_their_own() {
    let draw = || {
        let mut all = Vec::new();
        for dpi in [96, 144] {
            let f = Font::new(dpi).unwrap();
            for i in 0..40 {
                all.extend(drawn(&f, &format!("{i},  RGB {} \u{5d0}\u{56fe}\u{1f30c} \u{25b6}", i * 7), 220, 40, WHITE, Align::Left));
            }
        }
        all
    };
    let alone = draw();
    std::thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|_| s.spawn(draw)).collect();
        assert!(all.into_iter().all(|t| t.join().unwrap() == alone));
    });
}

/// 10,000 times the bars with other words, a font made anew now and then. What a redraw
/// keeps is kept by each one; the caches of Core Text and of the allocator fill up once,
/// on an Intel Mac later than in the first 2,000 (3.9 MB more by the 10,000th, 2026-12-25).
/// So where 8,000 redraws took more, the next 8,000 are looked at too, up to four times.
#[test]
fn ten_thousand_redraws_keep_nothing() {
    // (What is counted is the whole process's.)
    if !alone("viewer::os::mac_tests::ten_thousand_redraws_keep_nothing") {
        return;
    }
    let l = Layout::new(900, 200, 96);
    let mut b = BackBuffer::new(900, 200).unwrap();
    let mut c = Chrome::new();
    c.ensure_font(96);
    const MOST: u64 = 3 << 20;
    let (mut before, mut said) = (0, Vec::new());
    for i in 0..=34_000u64 {
        if i % 8000 == 2000 {
            let (now, was) = (footprint(), before);
            before = now;
            said.push(format!("{} KB after {i} redraws", now >> 10));
            if i > 2000 && now.saturating_sub(was) < MOST {
                return println!("{}\n8,000 redraws later: {} KB more", said.join(", "), now.saturating_sub(was) >> 10);
            }
        }
        if i % 100 == 0 {
            c.font = Font::new(if i % 200 == 0 { 96 } else { 120 });
        }
        c.texts.pixel = words::pixel_label(Some((i, i * 31 % 9999)), Some([i as u8, 3, 7]), None);
        c.texts.msg = format!("picture {i} \u{5d0}\u{56fe}.tif  1,920 \u{d7} 1,080 px");
        c.update(&mut b, l.toolbar, l.status, true);
    }
    panic!("8,000 redraws take more than {} KB each time: {}", MOST >> 10, said.join(", "));
}

/// How long the first words take in a fresh process, and later ones. Run alone.
#[test]
#[ignore = "a measurement: bench it in fresh processes"]
fn the_first_words() {
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let mut b = BackBuffer::new(1920, 1080).unwrap();
    b.pixels().fill(1);
    let l = Layout::new(1920, 1080, 96);
    let t = Instant::now();
    if std::env::var_os("DFV_WARM").is_some() {
        super::mac_text::warming().unwrap().join().unwrap();
    }
    let warm = ms(t);
    let t = Instant::now();
    let f = Font::new(96).unwrap();
    let made = ms(t);
    f.width("Open");
    let measured = ms(t);
    Painter::new(&mut b, &f).unwrap().text(l.toolbar, "Open", TEXT, Align::Left);
    let first = ms(t);
    let mut c = Chrome::new();
    c.ensure_font(96);
    c.texts.msg = "carina.tif  45,680 \u{d7} 28,406 px in 0.42 s".into();
    c.texts.zoom = words::zoom_label(Some(1.0));
    c.update(&mut b, l.toolbar, l.status, true);
    let bars = ms(t) - first;
    let mut again = [Vec::new(), Vec::new()];
    for i in 0..400 {
        let t = Instant::now();
        c.texts.pixel = words::pixel_label(Some((i, i * 31)), Some([i as u8, 3, 7]), None);
        c.update(&mut b, l.toolbar, l.status, i % 2 == 0);
        again[i as usize % 2].push(ms(t));
    }
    let [both, status] = again.map(|mut v| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    });
    let t = Instant::now();
    Painter::new(&mut b, &f).unwrap().text(l.toolbar, "\u{1f30c}\u{56fe}\u{5d0}", TEXT, Align::Left);
    println!("FIRST warm {warm:.3} font {made:.3} measured {measured:.3} drawn {first:.3} bars {bars:.3} again {both:.4} status {status:.4} others {:.3}", ms(t));
}

// ------------------------------------------------------------------ the layer

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static kCGColorSpaceDisplayP3: Id;
    fn CGColorSpaceCreateWithName(name: Id) -> Id;
    fn CGColorCreate(space: Id, parts: *const f64) -> Id;
    fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bits: usize, stride: usize, space: Id, layout: u32) -> Id;
}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {
    static kCARendererColorSpace: Id;
    static kCARendererMetalCommandQueue: Id;
}

/// A function or a number of a framework that is loaded for the test alone.
unsafe fn of(framework: &str, name: &CStr) -> *mut c_void {
    let path = std::ffi::CString::new(format!("/System/Library/Frameworks/{framework}.framework/{framework}")).unwrap();
    let library = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
    assert!(!library.is_null(), "{framework}");
    libc::dlsym(library, name.as_ptr())
}

/// `layer` as Core Animation draws it for the screen, but into a texture in the
/// colours of `space`: pixels, blue first. None: this machine has no Metal.
unsafe fn by_renderer(layer: Id, w: usize, h: usize, space: Id) -> Option<Vec<u8>> {
    #[repr(C)]
    struct Region {
        origin: [usize; 3],
        size: [usize; 3],
    }
    let make = of("Metal", c"MTLCreateSystemDefaultDevice");
    let make: unsafe extern "C" fn() -> Id = std::mem::transmute(make);
    let device = Owned::new(make())?;
    let d = device.id();
    const BGRA8: usize = 80;
    let about = send!(class(c"MTLTextureDescriptor"), c"texture2DDescriptorWithPixelFormat:width:height:mipmapped:",
        BGRA8 => usize, w => usize, h => usize, false => bool; Id);
    send!(about, c"setUsage:", 1 | 4 => usize; ()); // read, drawn into
    let managed = cfg!(target_arch = "x86_64");
    send!(about, c"setStorageMode:", managed as usize => usize; ());
    let texture = Owned::new(send!(d, c"newTextureWithDescriptor:", about => Id; Id))?;
    let queue = Owned::new(send!(d, c"newCommandQueue"; Id))?;
    let options = dictionary(&[(kCARendererColorSpace, space), (kCARendererMetalCommandQueue, queue.id())])?;
    let r = send!(class(c"CARenderer"), c"rendererWithMTLTexture:options:", texture.id() => Id, options.id() => Id; Id);
    let bounds = CgRect { x: 0.0, y: 0.0, w: w as f64, h: h as f64 };
    send!(r, c"setLayer:", layer => Id; ());
    send!(r, c"setBounds:", bounds => CgRect; ());
    send!(class(c"CATransaction"), c"flush"; ());
    send!(r, c"beginFrameAtTime:timeStamp:", 0.0 => f64, null_mut() => Id; ());
    send!(r, c"addUpdateRect:", bounds => CgRect; ());
    send!(r, c"render"; ());
    send!(r, c"endFrame"; ());
    let commands = send!(queue.id(), c"commandBuffer"; Id);
    if managed {
        let blit = send!(commands, c"blitCommandEncoder"; Id);
        send!(blit, c"synchronizeResource:", texture.id() => Id; ());
        send!(blit, c"endEncoding"; ());
    }
    send!(commands, c"commit"; ());
    send!(commands, c"waitUntilCompleted"; ());
    let mut px = vec![0u8; w * h * 4];
    let all = Region { origin: [0; 3], size: [w, h, 1] };
    send!(texture.id(), c"getBytes:bytesPerRow:fromRegion:mipmapLevel:", px.as_mut_ptr() => *mut u8, w * 4 => usize, all => Region, 0 => usize; ());
    send!(r, c"setLayer:", null_mut() => Id; ());
    Some(px)
}

/// The same by `renderInContext:`, which needs no graphics card.
unsafe fn in_context(layer: Id, w: usize, h: usize, space: Id) -> Vec<u8> {
    let mut px = vec![0u8; w * h * 4];
    let c = Owned::new(CGBitmapContextCreate(px.as_mut_ptr().cast(), w, h, 8, w * 4, space, BGRX)).unwrap();
    send!(layer, c"renderInContext:", c.id() => Id; ());
    drop(c);
    px
}

/// A layer like a view's own, `w` x `h` points.
fn root(w: f64, h: f64, turned_over: bool) -> Owned {
    // SAFETY: a new layer, ours.
    unsafe {
        let l = Owned::new(send!(class(c"CALayer"), c"new"; Id)).unwrap();
        send!(l.id(), c"setFrame:", CgRect { x: 0.0, y: 0.0, w, h } => CgRect; ());
        send!(l.id(), c"setGeometryFlipped:", turned_over => bool; ());
        l
    }
}

/// How many pixels of `a` are not `b`'s, and the furthest a channel is off.
fn off(a: &[u8], b: &[u8]) -> (usize, u8) {
    let mut worst = 0;
    let n = a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(a, b)| {
        let d = (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap();
        worst = worst.max(d);
        d > 0
    });
    (n.count(), worst)
}

/// Every pixel another colour: each channel goes through all of its values.
fn chart(w: i32, h: i32) -> BackBuffer {
    let mut b = BackBuffer::new(w, h).unwrap();
    for (i, p) in b.pixels().chunks_exact_mut(4).enumerate() {
        p.copy_from_slice(&[(i * 7) as u8, (i / 256) as u8, (i * 31 / 11) as u8, 0]);
    }
    b
}

/// Drawn without the graphics card (thumbnails, printing) it is the same picture.
#[test]
fn drawn_in_a_context() {
    let _pool = Pool::new();
    let b = chart(256, 200);
    let root = root(256.0, 200.0, false);
    // SAFETY: a layer of ours, and as many pixels as are said.
    unsafe {
        let mut layer = Layer::within(root.id()).unwrap();
        assert!(layer.present(&b, &[], &[], 96));
        assert_eq!(off(&in_context(root.id(), 256, 200, srgb().unwrap().id()), b.bytes()), (0, 0));
    }
}

/// What the layers in `root` show in sRGB, by Core Animation's own drawing for the
/// screen; the top row first.
fn shown(root: &Owned, w: i32, h: i32) -> Vec<u8> {
    let _pool = Pool::new();
    let space = srgb().unwrap();
    let (w, h) = (w as usize, h as usize);
    // SAFETY: a layer of ours, and as many pixels as are said.
    let px = unsafe { by_renderer(root.id(), w, h, space.id()) }.expect("Metal");
    if first_row_is_the_top() {
        return px;
    }
    px.chunks_exact(w * 4).rev().flatten().copied().collect()
}

/// Whether that way gives the top row first: asked of a layer with nothing of ours
/// in it but a red corner, which by Core Animation's rule is at the top left.
fn first_row_is_the_top() -> bool {
    static IS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS.get_or_init(|| {
        let _pool = Pool::new();
        let space = srgb().unwrap();
        let (all, corner) = (root(64.0, 64.0, false), root(16.0, 16.0, false));
        // SAFETY: layers of ours; a colour of the space's three parts and how opaque it is.
        let px = unsafe {
            let red = Owned::new(CGColorCreate(space.id(), [1.0, 0.0, 0.0, 1.0].as_ptr())).unwrap();
            send!(corner.id(), c"setFrame:", CgRect { x: 0.0, y: 48.0, w: 16.0, h: 16.0 } => CgRect; ());
            send!(corner.id(), c"setBackgroundColor:", red.id() => Id; ());
            send!(all.id(), c"addSublayer:", corner.id() => Id; ());
            by_renderer(all.id(), 64, 64, space.id()).expect("Metal")
        };
        let red = |x: usize, y: usize| px[(y * 64 + x) * 4..][..3] == [0, 0, 255];
        assert!(red(8, 8) != red(8, 56) && !red(56, 8) && !red(56, 56), "the corner is nowhere, or in both");
        red(8, 8)
    })
}

/// Numbers that only look like chance: the same in every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: i32) -> i32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % n.max(1) as u64) as i32
    }

    fn rect(&mut self, w: i32, h: i32) -> Rect {
        let (x, y) = (self.below(w), self.below(h));
        Rect { x, y, w: 1 + self.below(w - x), h: 1 + self.below(h - y) }
    }

    fn colours(&mut self, n: usize) -> Vec<u8> {
        (0..n * 4).map(|_| self.below(256) as u8).collect()
    }
}

fn put(px: &mut [u8], w: i32, r: Rect, new: &[u8]) {
    for y in 0..r.h {
        let at = (((r.y + y) * w + r.x) * 4) as usize;
        let n = r.w as usize * 4;
        px[at..at + n].copy_from_slice(&new[y as usize * n..][..n]);
    }
}

/// All of it once, then parts at odd places, with things on top that come, move and go:
/// after each the layer shows the buffer to the pixel, and what is on top.
#[test]
fn the_layer_shows_what_the_buffer_has() {
    // (The last is so large that an Intel Mac writes it past its caches.)
    for (w, h, turned_over) in [(257, 131, true), (64, 300, false), (701, 499, true)] {
        let mut dice = Dice(7 + w as u64);
        let root = root(w as f64, h as f64, turned_over);
        // SAFETY: a layer of ours.
        let mut layer = unsafe { Layer::within(root.id()) }.unwrap();
        let mut b = chart(w, h);
        let mut over: Vec<(Rect, Vec<u8>)> = Vec::new();
        assert!(layer.present(&b, &over, &[], 96), "a new size is drawn whole, whatever is said");
        assert_eq!(off(&shown(&root, w, h), b.bytes()), (0, 0));
        for step in 0..60 {
            let mut parts = Vec::new();
            for _ in 0..1 + dice.below(12) {
                let r = dice.rect(w, h);
                let new = dice.colours((r.w * r.h) as usize);
                put(b.pixels(), w, r, &new);
                parts.push(r);
            }
            if step % 3 == 1 {
                parts.extend(over.iter().map(|(r, _)| *r));
                over.clear();
                for _ in 0..dice.below(3) {
                    let r = dice.rect(w, h);
                    over.push((r, dice.colours((r.w * r.h) as usize)));
                }
                parts.extend(over.iter().map(|(r, _)| *r));
            }
            parts.push(Rect { x: w - 3, y: h - 2, w: 50, h: 50 }); // (over the edge)
            assert!(layer.present(&b, &over, &parts, 96));
            let mut wanted = b.bytes().to_vec();
            over.iter().for_each(|(r, px)| put(&mut wanted, w, *r, px));
            assert_eq!(off(&shown(&root, w, h), &wanted), (0, 0), "step {step}, {parts:?}, {} on top", over.len());
        }
        assert!(layer.surfaces.len() <= 3);
        drop(layer);
        assert!(shown(&root, w, h).chunks_exact(4).all(|p| p[..3] == [0; 3]), "it goes with its window");
    }
}

/// Of a window whose size or scaling changes: every pixel of ours is one of the
/// screen's, from the top left corner, also until the new size is drawn.
#[test]
fn the_layer_follows_its_window() {
    for turned_over in [true, false] {
        let root = root(100.0, 60.0, turned_over);
        // SAFETY: layers of ours, and AppKit isn't asked for anything.
        unsafe {
            let mut layer = Layer::within(root.id()).unwrap();
            let b = chart(100, 60);
            assert!(layer.present(&b, &[], &[], 96));
            assert_eq!(off(&shown(&root, 100, 60), b.bytes()), (0, 0));
            // It has grown, and isn't drawn yet. (At once, as a view's own layer does.)
            let transaction = class(c"CATransaction");
            send!(transaction, c"begin"; ());
            send!(transaction, c"setDisableActions:", true => bool; ());
            send!(root.id(), c"setFrame:", CgRect { x: 0.0, y: 0.0, w: 130.0, h: 90.0 } => CgRect; ());
            send!(transaction, c"commit"; ());
            let mut wanted = chart(130, 90);
            let r = Rect { x: 0, y: 0, w: 130, h: 90 };
            wanted.fill(r, crate::viewer::render::CANVAS);
            put(wanted.pixels(), 130, Rect { x: 0, y: 0, w: 100, h: 60 }, b.bytes());
            assert_eq!(off(&shown(&root, 130, 90), wanted.bytes()), (0, 0), "turned over: {turned_over}");
            let b = chart(130, 90);
            assert!(layer.present(&b, &[], &[], 96));
            assert_eq!(off(&shown(&root, 130, 90), b.bytes()), (0, 0));
            // At 200% two of ours are a point of the window's.
            let b = chart(260, 180);
            assert!(layer.present(&b, &[], &[], 192));
            assert_eq!(super::mac_sys::rect_of(layer.layer.id(), c"frame"), CgRect { x: 0.0, y: 0.0, w: 130.0, h: 90.0 });
            assert_eq!(send!(layer.layer.id(), c"contentsScale"; f64), 2.0);
        }
    }
}

/// A picture of colours, opened as a file and shown at 100%: the window's layer has the
/// file's own numbers. And they are tagged: on a screen with other colours they come out changed.
#[test]
fn the_colours_are_the_files() {
    let (w, h) = (256u32, 256u32);
    let colour = |x: u32, y: u32| [(x * 5 + y) as u8, y as u8, (x ^ y.wrapping_mul(37)) as u8];
    let dir = std::env::temp_dir().join(format!("dfv-mac-chart-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("chart.tif"), tiff(w, h, colour)).unwrap();
    let v = Viewer::open_at(Some(dir.join("chart.tif")), (400, 400), 96);
    v.until_shown("chart.tif");
    assert!(crate::viewer::app_events::key(v.win, super::Key::Char('1'), super::Mods::default(), false));
    v.until("the levels drawn from", |a| a.complete && !a.fallback.iter().any(|f| *f));
    let root = root(400.0, 400.0, true);
    let (px, c) = v.app(|a| {
        let b = a.front().unwrap();
        // SAFETY: a layer of ours.
        let mut layer = unsafe { Layer::within(root.id()) }.unwrap();
        assert!(layer.present(b, &[], &[], 96));
        let px = shown(&root, 400, 400);
        assert_eq!(off(&px, b.bytes()), (0, 0));
        (px, a.layout.canvas)
    });
    let (x0, y0) = (c.x + (c.w - w as i32) / 2, c.y + (c.h - h as i32) / 2);
    for y in 0..h {
        for x in 0..w {
            let at = ((y0 as u32 + y) * 400 + x0 as u32 + x) as usize * 4;
            let [r, g, b] = colour(x, y);
            assert_eq!(px[at..at + 3], [b, g, r], "at {x}, {y}");
        }
    }
    v.end(dir);
}

/// The colours carry their name: a screen with stronger ones gets other numbers for
/// the same colours. (sRGB's pure red is 234, 51, 35 in Display P3.)
#[test]
fn a_screen_with_other_colours() {
    let _pool = Pool::new();
    let root = root(40.0, 30.0, true);
    // SAFETY: a layer of ours; the space's name is the system's.
    unsafe {
        let mut layer = Layer::within(root.id()).unwrap();
        let mut b = BackBuffer::new(40, 30).unwrap();
        b.fill(Rect { x: 0, y: 0, w: 40, h: 30 }, [255, 0, 0]);
        assert!(layer.present(&b, &[], &[], 96));
        let p3 = Owned::new(CGColorSpaceCreateWithName(kCGColorSpaceDisplayP3)).unwrap();
        let px = by_renderer(root.id(), 40, 30, p3.id()).expect("Metal");
        let is = [px[2], px[1], px[0]];
        assert!((0..3).all(|i| is[i].abs_diff([234, 51, 35][i]) <= 2), "{is:?}");
    }
}

/// What is shown isn't written into, nor what the window server still reads; three
/// at most, and a new size starts anew.
#[test]
fn the_surfaces_take_turns() {
    #[link(name = "IOSurface", kind = "framework")]
    extern "C" {
        fn IOSurfaceIncrementUseCount(surface: Id);
        fn IOSurfaceDecrementUseCount(surface: Id);
    }
    let root = root(50.0, 40.0, false);
    // SAFETY: a layer of ours; what is counted up is counted down.
    unsafe {
        let mut layer = Layer::within(root.id()).unwrap();
        let b = chart(50, 40);
        let part = [Rect { x: 3, y: 4, w: 5, h: 6 }];
        let turn = |layer: &mut Layer| {
            assert!(layer.present(&b, &[], &part, 96));
            layer.shown.unwrap()
        };
        assert_eq!([0; 4].map(|_| turn(&mut layer)), [0, 1, 0, 1]);
        assert_eq!(layer.surfaces.len(), 2);
        // The server is late with the first one.
        IOSurfaceIncrementUseCount(layer.surfaces[0].id());
        assert_eq!([0; 3].map(|_| turn(&mut layer)), [2, 1, 2]);
        // And with the second.
        IOSurfaceIncrementUseCount(layer.surfaces[1].id());
        assert!(turn(&mut layer) != 2 && layer.surfaces.len() == 3);
        IOSurfaceDecrementUseCount(layer.surfaces[0].id());
        IOSurfaceDecrementUseCount(layer.surfaces[1].id());
        assert!(layer.present(&chart(51, 40), &[], &[], 96) && layer.surfaces.len() == 1);
        // Nothing has changed: nothing is handed over.
        assert!(layer.present(&chart(51, 40), &[], &[], 96) && layer.surfaces.len() == 1);
    }
}

/// 10,000 pictures handed over, and 300 windows that come and go.
#[test]
fn ten_thousand_presents_keep_nothing() {
    if !alone("viewer::os::mac_tests::ten_thousand_presents_keep_nothing") {
        return;
    }
    let root = root(600.0, 400.0, true);
    let mut b = chart(600, 400);
    let mut before = 0;
    // SAFETY: layers of ours.
    unsafe {
        let mut layer = Layer::within(root.id()).unwrap();
        for i in 0..10_000 {
            if i == 2000 {
                before = footprint();
            }
            b.pixels()[(i * 4) as usize] ^= 1;
            let part = Rect { x: i % 600, y: i % 400, w: 9, h: 9 };
            assert!(layer.present(&b, &[(part, vec![7; 9 * 9 * 4])][..(i % 2) as usize * (i % 600 < 590 && i % 400 < 390) as usize], &[part], 96));
        }
        let more = footprint().saturating_sub(before);
        println!("8,000 presents later: {} KB more", more >> 10);
        assert!(more < 3 << 20, "{more} bytes more");
        for i in 0..300 {
            let mut other = Layer::within(root.id()).unwrap();
            assert!(other.present(&chart(600 - i % 7, 400), &[], &[], 96));
        }
        let more = footprint().saturating_sub(before);
        println!("300 layers later: {} KB more", more >> 10);
        // (One surface is 960 KB.)
        assert!(more < 12 << 20, "{more} bytes more");
    }
}

/// Both ways to write a row do the same, wherever it begins and however long it is.
#[cfg(target_arch = "x86_64")]
#[test]
fn rows_past_the_caches() {
    use super::mac_present::{opaque, opaque_uncached};
    let from = Dice(3).colours(80);
    for begin in 0..5 {
        for n in 0..70 {
            let [mut a, mut b] = [(); 2].map(|_| Dice(4).colours(80));
            let (at, end) = (begin * 4, (begin + n) * 4);
            opaque(&from[4..][..n * 4], &mut a[at..end]);
            opaque_uncached(&from[4..][..n * 4], &mut b[at..end]);
            assert!(a == b && a[at..end].chunks_exact(4).all(|p| p[3] == 255), "{n} at {begin}");
        }
    }
}

#[test]
fn parts_that_changed() {
    let r = |x, y, w, h| Rect { x, y, w, h };
    let mut all = Vec::new();
    for (new, then) in [
        (r(5, 5, 10, 10), vec![r(5, 5, 10, 10)]),
        (r(6, 6, 2, 2), vec![r(5, 5, 10, 10)]), // within
        (r(9, 9, 0, 4), vec![r(5, 5, 10, 10)]), // nothing
        (r(14, 5, 10, 10), vec![r(5, 5, 10, 10), r(14, 5, 10, 10)]),
        (r(0, 0, 15, 15), vec![r(14, 5, 10, 10), r(0, 0, 15, 15)]), // around one of them
    ] {
        super::mac_present::add(&mut all, new);
        assert_eq!(all, then);
    }
    (0..7).for_each(|i| super::mac_present::add(&mut all, r(100 + i * 10, 50, 5, 5)));
    assert_eq!(all, [r(0, 0, 165, 55)], "too many: one around them all");
}

/// The folders are where macOS wants them, in the user's own.
#[test]
fn folders() {
    let d = super::mac::dirs().unwrap();
    let home = std::env::home_dir().unwrap();
    assert_eq!(d.settings, home.join("Library/Application Support/Deep Field Viewer"));
    assert!(d.cache.starts_with(home.join("Library/Caches")) && d.temp.is_dir());
}
