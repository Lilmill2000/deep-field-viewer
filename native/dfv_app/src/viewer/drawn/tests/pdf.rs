//! PDF pages on a null window (P6-F18).

use super::*;
use crate::tries;
use crate::viewer::opener::Trigger;

const CTRL: Mods = Mods { shift: false, ctrl: true };

/// The files that `dfv_engine/tests/fixtures/make_pdf.py` makes.
fn made(names: &[&str]) -> Vec<(String, Vec<u8>)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/pdf");
    let read = |name: &&str| (name.to_string(), std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name}: {e}: run fixtures/make.py")));
    names.iter().map(read).collect()
}

fn folder_of(test: &str, names: &[&str]) -> PathBuf {
    let files = made(names);
    folder(test, &files.iter().map(|(name, data)| (&name[..], data.clone())).collect::<Vec<_>>())
}

/// The page shown, from 1, once it is there whole.
fn page(v: &Viewer) -> u32 {
    v.until("the page", |a| a.pending_path.is_none() && a.loaded.is_some() && a.complete && a.hit_after.is_none());
    v.app(|a| a.picture.as_ref().unwrap().store.header().asked.page + 1)
}

#[test]
fn a_page_is_sharp_at_any_zoom() {
    let names = ["drawing.pdf", "text_standard.pdf"];
    let dir = folder_of("pdf-sharp", &names);
    for name in names {
        let file = dir.join(name);
        let v = Viewer::open(Some(file.clone()), (1000, 741));
        v.until_shown(name);
        assert!(v.app(|a| a.view.fitted && a.regions.asked().is_none() && a.regions.have.is_none()));
        is_the_drawing(&v, &file, false);
        for step in 0..5 {
            v.app(|a| {
                a.change_view(|v, g| match step {
                    0 => v.set_zoom(1.0, None, g),
                    1 => v.set_zoom(8.0, Some((400.0, 300.0)), g),
                    2 => v.pan_by(-400.0, 350.0, g),
                    3 => v.wheel(240.0, (10.0, 20.0), g),
                    _ => *v = View::fitted(g),
                })
            });
            until_sharp(&v);
            is_the_drawing(&v, &file, true);
        }
        drop(v);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_keys_go_through_the_pages_of_a_pdf() {
    let dir = folder_of("pdf-pages", &["pages500.pdf", "scan_jpeg.pdf", "sizes.pdf"]);
    let v = Viewer::open(Some(dir.join("sizes.pdf")), (1000, 741));
    v.until_shown("sizes.pdf");
    let label = |v: &Viewer| v.app(|a| a.chrome.texts.pages.clone());
    let size = |v: &Viewer| v.app(|a| a.picture.as_ref().map(|p| (p.store.header().width, p.store.header().height)).unwrap());
    let mut seen = vec![(page(&v), size(&v))];
    for _ in 0..4 {
        assert!(key(v.win, Key::PageDown, CTRL, false));
        seen.push((page(&v), size(&v)));
        assert!(v.app(|a| a.view.fitted));
    }
    assert_eq!(seen, [(1, (1275, 1650)), (2, (417, 417)), (3, (2481, 1754)), (4, (625, 1875)), (5, (188, 83))]);
    assert_eq!(label(&v), "Page 5 of 5");
    // The page before the folder's next file, a scan: a picture with its own pixels.
    assert!(key(v.win, Key::PageUp, NONE, false));
    v.until_shown("scan_jpeg.pdf");
    assert_eq!((size(&v), label(&v)), ((1600, 1200), String::new()));
    assert!(key(v.win, Key::PageUp, NONE, false));
    v.until_shown("pages500.pdf");
    assert_eq!(label(&v), "Page 1 of 500");
    assert!(key(v.win, Key::End, CTRL, false));
    assert_eq!((page(&v), label(&v)), (500, "Page 500 of 500".into()));
    // Zoomed in on that page the sharp part is of that page.
    v.app(|a| a.change_view(|v, g| v.set_zoom(3.0, None, g)));
    until_sharp(&v);
    assert_eq!(page(&v), 500);
    v.end(dir);
}

/// The marks of the item: the first page of a text is seen within 60 ms of asking for
/// it, and the next page within 40 ms of the key.
#[test]
fn a_page_is_there_soon() {
    let names = ["text_embedded.pdf", "text_standard.pdf"];
    let dir = folder_of("pdf-soon", &names);
    let mut n = 0;
    let v = Viewer::open(None, (1920, 1080));
    for name in names {
        let first = tries::within("the first page", Duration::from_millis(60), 4, || {
            // (Another file each time: nothing is kept of the last.)
            n += 1;
            let fresh = format!("{n}.pdf");
            let file = dir.join(&fresh);
            std::fs::copy(dir.join(name), &file).unwrap();
            let began = Instant::now();
            v.app(|a| a.open_path(file, Trigger::Open));
            v.until_shown(&fresh);
            Some(began.elapsed())
        });
        println!("{name}: the first page after {first:?}");
        if name == "text_embedded.pdf" {
            let mut on = true;
            let next = tries::within("the next page", Duration::from_millis(40), 4, || {
                on = !on || page(&v) < 3;
                on &= page(&v) < 3;
                let began = Instant::now();
                assert!(key(v.win, if on { Key::PageDown } else { Key::PageUp }, CTRL, false));
                page(&v);
                Some(began.elapsed())
            });
            println!("the next page: {next:?}");
        }
    }
    v.end(dir);
}
