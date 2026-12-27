//! Of a file with pages the one that is shown is cropped, saved and previewed, and the
//! file itself keeps all of them.

use dfv_engine::{Budget, How, Store};

use super::super::pages::tests::{tiff, CTRL};
use super::super::panel::id;
use super::super::player::tests::{gif, part};
use super::super::save::tests::{converted, photo};
use super::super::words;
use super::saves::options;
use super::tests::Rig;
use super::*;
use crate::viewer::os::{Answer, Ask};

const SIZES: [(u32, u32); 3] = [(300, 200), (240, 320), (400, 100)];

fn rig(test: &str) -> Rig {
    let dir = crate::viewer::app_start::pictures(&format!("crop-pages-{test}"), &[]);
    std::fs::write(dir.join("scan.tif"), tiff(&SIZES, |n, x, y| photo(x * 3 + n * 700, y * 5 + n * 300))).unwrap();
    Rig::of(dir, "scan.tif", (1257, 1000), 96)
}

fn turn(rig: &Rig, key: Key, page: u32) {
    assert!(rig.key(key, CTRL));
    rig.until_there();
    let now = rig.v.app(|a| {
        let h = a.picture.as_ref().unwrap().store.header();
        (h.asked.page + 1, h.width, h.height)
    });
    let (w, h) = SIZES[page as usize - 1];
    assert_eq!(now, (page, w, h));
}

/// The name that was offered.
fn offered_name(rig: &Rig) -> String {
    let asked = rig.asked();
    let [Ask::Save { start, .. }] = &asked[..] else { panic!("{asked:?}") };
    start.file_name().unwrap().to_string_lossy().into_owned()
}

/// Crop, export and "Save as" of each page give the bytes of `convert --page N`.
#[test]
fn the_page_shown_is_saved() {
    let rig = rig("save");
    let from = rig.dir.join("scan.tif");
    rig.c();
    for page in [1, 2, 3, 2] {
        if page != 1 {
            // (The panel has the keyboard: a click was there last.)
            turn(&rig, if page == 2 && rig.v.app(|a| a.page_asked) == 2 { Key::PageUp } else { Key::PageDown }, page);
        }
        for (n, key) in ["png", "jpeg", "tiff", "webp"].into_iter().enumerate() {
            rig.format(key);
            if rig.panel(|p| p.model.cropping) != (n % 2 == 1) {
                rig.click(id::CROP);
            }
            if n % 2 == 1 {
                rig.click(id::FREEFORM);
                rig.click(id::LARGEST);
                rig.put(id::ANGLE, "3.5");
            }
            let options = format!("{} --page {page}", options(&rig).0);
            assert_eq!(options.contains("--angle 3.5"), n % 2 == 1, "{options}");
            let name = format!("made{}", rig.panel(|p| p.model.format.ext));
            rig.answer(Answer::File { path: rig.dir.join(&name), filter: 0 });
            rig.click(id::EXPORT_NOW);
            rig.wait();
            assert!(offered_name(&rig).starts_with(&format!("scan_page{page}")));
            let made = std::fs::read(rig.dir.join(&name)).unwrap_or_else(|e| panic!("{options}: {e}, {}", rig.line()));
            assert!(made == converted(&from, &name, &options), "{options}: other bytes");
            if key == "tiff" {
                let artist = format!("this is page {page}");
                assert!(made.windows(artist.len()).any(|w| w == artist.as_bytes()), "the details are the page's");
            }
            std::fs::remove_file(rig.dir.join(&name)).unwrap();
        }
        let png = offered().iter().position(|f| f.key == "png").unwrap();
        rig.answer(Answer::File { path: rig.dir.join("all.png"), filter: png });
        assert!(rig.key(Key::Char('s'), CTRL));
        rig.wait();
        assert!(offered_name(&rig).starts_with(&format!("scan_page{page}.")));
        assert!(std::fs::read(rig.dir.join("all.png")).unwrap() == converted(&from, "all.png", &format!("--page {page}")), "page {page}");
        std::fs::remove_file(rig.dir.join("all.png")).unwrap();
    }
    rig.has(&["scan.tif"]);
    rig.end();
}

/// The preview shows the page's pixels, and out of the file those of `convert --page 2`.
#[test]
fn the_page_shown_is_previewed() {
    let rig = rig("preview");
    rig.c();
    turn(&rig, Key::PageDown, 2);
    for key in ["png", "jpeg"] {
        rig.format(key);
        let options = format!("{} --page 2", options(&rig).0);
        rig.click(id::PREVIEW);
        rig.until("the preview", |t| t.previewer.second().is_some() && !t.previewer.state().busy);
        let ext = rig.panel(|p| p.model.format.ext);
        let pixels = |bytes: Option<Vec<u8>>, how: How| {
            let file = rig.dir.join(format!("look{ext}"));
            if let Some(bytes) = &bytes {
                std::fs::write(&file, bytes).unwrap();
            }
            let scan = from(&rig);
            let store = Store::open_how(if bytes.is_some() { &file } else { &scan }, Budget::now(), how).unwrap();
            store.load_frame().unwrap().0.into_vec()
        };
        let page = pixels(None, How { page: 1, ..How::default() });
        let file = pixels(Some(converted(&from(&rig), &format!("made{ext}"), &options)), How::default());
        std::fs::remove_file(rig.dir.join(format!("look{ext}"))).unwrap();
        let shown = rig.tool(|t| t.previewer.pixels());
        assert!(shown == [page, file], "{key}");
    }
    rig.end();
}

/// Whether one picture is saved or all is said before, in the panel, and after; an
/// animation is saved whole where the format has one, as `convert` does it.
#[test]
fn it_says_how_many_are_saved() {
    let rig = rig("said");
    std::fs::write(rig.dir.join("film.gif"), film()).unwrap();
    // (A PNG whose still picture is none of its frames.)
    let apart = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/moving_default.png");
    std::fs::copy(apart, rig.dir.join("apart.png")).expect("dfv_engine/tests/fixtures/make.py makes it");
    rig.c();
    turn(&rig, Key::PageDown, 2);
    let save = |name: &str, want: &str| {
        let before = rig.panel(|p| p.now.loses.clone());
        assert!(before.starts_with(want), "{before}");
        let as_convert = options(&rig).0;
        let file = match &name[..1] {
            "p" => "scan.tif",
            "f" => "film.gif",
            _ => "apart.png",
        };
        let page = if file == "scan.tif" { " --page 2" } else { "" };
        // The button, and "Save as" with the format's own settings.
        for save_as in [false, true] {
            let kind = offered().iter().position(|f| f.key == rig.panel(|p| p.model.format.key)).unwrap();
            rig.answer(Answer::File { path: rig.dir.join(name), filter: if save_as { kind } else { 0 } });
            if save_as { assert!(rig.key(Key::Char('s'), CTRL)) } else { rig.click(id::EXPORT_NOW) }
            rig.wait();
            let made = std::fs::read(rig.dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}, {}", rig.line()));
            assert!(save_as || made == converted(&rig.dir.join(file), name, &format!("{as_convert}{page}")), "{name}: other bytes");
            std::fs::remove_file(rig.dir.join(name)).unwrap();
        }
        rig.line()
    };
    rig.format("png");
    assert!(save("page.png", "Only this page (2 of 3) is saved.").ends_with("  \u{b7}  page 2 of 3"), "{}", rig.line());
    rig.v.app(|a| a.open_path(rig.dir.join("film.gif"), crate::viewer::opener::Trigger::Open));
    rig.until_there();
    for (key, name, before, after) in [
        ("gif", "f.gif", "All frames of the animation are saved.", "3 frames"),
        ("png", "f.png", "All frames of the animation are saved.", "3 frames"),
        ("bmp", "f.bmp", "Only the animation's first frame is saved.", "only the first frame"),
        ("tiff", "f.tif", "Only the animation's first frame is saved.", "only the first frame"),
    ] {
        rig.format(key);
        assert!(save(name, before).ends_with(&format!("  \u{b7}  {after}")), "{name}: {}", rig.line());
    }
    // What the preview says is the first frame's.
    for (key, all) in [("gif", true), ("bmp", false)] {
        rig.format(key);
        rig.click(id::PREVIEW);
        rig.until("the preview", |t| t.previewer.second().is_some() && !t.previewer.state().busy);
        let says = rig.tool(|t| t.previewer.text());
        assert_eq!(says.starts_with(words::FIRST_OF_FILM), all, "{key}: {says}");
        // (And so is the size told: not the file's, P6-L10.)
        assert_eq!((says.contains("Saved file: "), says.contains(words::SIZE_OF_FILM)), (!all, all), "{key}: {says}");
    }
    rig.v.app(|a| a.open_path(rig.dir.join("apart.png"), crate::viewer::opener::Trigger::Open));
    rig.until_there();
    rig.format("bmp");
    let line = save("a.bmp", "Only the still picture beside the animation is saved.");
    assert!(line.ends_with("  \u{b7}  only the still picture"), "{line}");
    rig.format("gif");
    rig.click(id::PREVIEW);
    rig.until("the preview", |t| t.previewer.second().is_some() && !t.previewer.state().busy);
    let says = rig.tool(|t| t.previewer.text());
    assert!(says.starts_with("This is the still picture beside the animation; the saved file has the animation's frames instead.  "), "{says}");
    assert!(!says.contains("Saved file: ") && says.contains(words::SIZE_OF_FILM), "{says}");
    rig.has(&["apart.png", "film.gif", "scan.tif"]);
    rig.end();
}

/// "Save as" asks about the quality first: its box says so too, and nothing that the file
/// then belies.
#[test]
fn the_box_says_how_many_are_saved() {
    let rig = rig("box");
    std::fs::write(rig.dir.join("film.gif"), film()).unwrap();
    turn(&rig, Key::PageDown, 2);
    let save = |name: &str, key: &str| {
        let filter = offered().iter().position(|f| f.key == key).unwrap();
        rig.answer(Answer::File { path: rig.dir.join(name), filter });
        assert!(rig.key(Key::Char('s'), CTRL));
        let says = rig.tool(|t| t.saver.box_words());
        rig.press(super::super::options::id::SAVE);
        rig.wait();
        let made = std::fs::read(rig.dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}, {}", rig.line()));
        std::fs::remove_file(rig.dir.join(name)).unwrap();
        (says, made)
    };
    let (says, made) = save("out.pdf", "pdf");
    let pages = made.windows(12).filter(|w| w == b"/Type /Page ").count();
    assert_eq!(pages, 1);
    assert!(says[0].ends_with("\nOnly this page (2 of 3) is saved."), "{says:?}");
    assert!(says.iter().any(|w| w == "At the size and PPI chosen."), "{says:?}");
    rig.v.app(|a| a.open_path(rig.dir.join("film.gif"), crate::viewer::opener::Trigger::Open));
    rig.until_there();
    for (name, key, want) in [
        ("f.webp", "webp", "\nAll frames of the animation are saved."),
        ("f.jpg", "jpeg", "\nOnly the animation's first frame is saved."),
    ] {
        let (says, made) = save(name, key);
        assert!(says[0].ends_with(want), "{says:?}");
        assert_eq!(made.windows(4).filter(|w| w == b"ANMF").count(), if key == "webp" { 3 } else { 0 }, "{name}");
    }
    rig.has(&["film.gif", "scan.tif"]);
    rig.end();
}

/// Three frames of 40 x 30.
fn film() -> Vec<u8> {
    let frame = |n: u32| part((0, 0, 40, 30), 5, move |x, y| (x + y * n) as u8);
    gif(40, 30, Some(2), &[frame(1), frame(3), frame(5)])
}

fn from(rig: &Rig) -> std::path::PathBuf {
    rig.dir.join("scan.tif")
}

/// Saved over the file itself, by its own name or another one of it, it would keep one
/// page: refused, with a reason, and the file is as it was.
#[test]
fn the_other_pages_are_never_lost() {
    let rig = rig("keep");
    let before = std::fs::read(from(&rig)).unwrap();
    std::fs::hard_link(from(&rig), rig.dir.join("link.tif")).unwrap();
    rig.c();
    rig.format("tiff");
    for page in [1, 2] {
        if page == 2 {
            turn(&rig, Key::PageDown, 2);
        }
        for (name, save_as) in [("scan.tif", true), ("scan.tif", false), ("SCAN.TIF", false), ("link.tif", true), ("link.tif", false)] {
            if name == "SCAN.TIF" && !cfg!(windows) {
                continue; // (another file there, but for a disk that says otherwise)
            }
            let kind = offered().iter().position(|f| f.key == "tiff").unwrap();
            rig.answer(Answer::File { path: rig.dir.join(name), filter: if save_as { kind } else { 0 } });
            if save_as {
                assert!(rig.key(Key::Char('s'), CTRL));
            } else {
                rig.click(id::EXPORT_NOW);
            }
            rig.wait();
            let asked = rig.asked();
            let said: Vec<&String> = asked.iter().filter_map(|a| if let Ask::Message { text, .. } = a { Some(text) } else { None }).collect();
            println!("page {page}, {name}: {said:?} {}", rig.line());
            assert!(said.iter().any(|t| t.contains(words::OVERWRITE)), "page {page}, {name}: {asked:?} {}", rig.line());
            assert!(std::fs::read(from(&rig)).unwrap() == before, "page {page}, {name}");
        }
    }
    rig.has(&["scan.tif", "link.tif"]);
    rig.end();
}
