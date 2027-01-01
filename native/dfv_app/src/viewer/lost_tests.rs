//! P6-S6: the viewer while drives go away, on the null window. Each picture whose
//! file can't be read to its end has a box that says so, the picture before it stays,
//! and the next one opens. (`dfv_engine::drives::pretend`.)

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;
use std::time::Duration;

use dfv_engine::export::{self, formats, Request};
use dfv_engine::{drives, Budget, Store};

use super::app_start::{tiff, Viewer};
use super::opener::Trigger;
use super::os::Ask;

const WORDS: &str = "its drive or network folder went away meanwhile";

/// A noisy picture, a kind for each name, in `dir`.
fn make(dir: &Path, names: &[&str]) {
    std::fs::create_dir_all(dir).unwrap();
    let raw = dir.join("raw.tif");
    std::fs::write(&raw, tiff(1000, 800, |x, y| [(x * 31 ^ y * 17) as u8, (x / 5) as u8, 90])).unwrap();
    for name in names {
        let store = Arc::new(Store::open(&raw, Budget { ram: 4 << 30, workers: 4 }).unwrap());
        let key = match name.rsplit('.').next().unwrap() {
            "jpg" => "jpeg",
            "tif" => "tiff",
            other => other,
        };
        export::save(&store, &Request { threads: 4, ..Request::new(formats::save(key).unwrap()) }, &dir.join(name), &AtomicI32::new(0)).unwrap();
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-viewer-lost-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn put(from: &Path, folder: PathBuf) -> PathBuf {
    std::fs::create_dir_all(&folder).unwrap();
    let to = folder.join(from.file_name().unwrap());
    std::fs::copy(from, &to).unwrap();
    to
}

/// JPEG, one that libjpeg-turbo reads (`f.jpg`), PNG, a TIFF of strips, one shown straight from its file
/// (`raw.tif`), and others; mapped, and read from a stick.
#[cfg(windows)]
#[test]
fn the_window_outlives_a_drive() {
    drives::pretend();
    let dir = scratch("window");
    let names = ["a.jpg", "b.png", "c.tif", "d.webp", "e.jp2"];
    make(&dir, &names);
    let deep = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures/jpeg_12bit.jpg");
    std::fs::copy(deep, dir.join("f.jpg")).expect("run make.py first");
    std::fs::write(dir.join("first.tif"), tiff(60, 40, |_, _| [200, 30, 40])).unwrap();
    let v = Viewer::open(Some(dir.join("first.tif")), (900, 641));
    v.until_shown("first.tif");
    for name in names.iter().chain(&["f.jpg", "raw.tif"]) {
        for road in ["lost4096", "lost65536", "stick/lost4096"] {
            // (Of a TIFF shown from its file a stick gives the rows, read one by one.)
            let lost = put(&dir.join(name), dir.join(road));
            v.app(|a| a.open_path(lost, Trigger::Open));
            v.until("the answer", |a| a.pending_path.is_none() && a.loaded.is_some() && a.pending_boxes.is_empty() && a.late_boxes.is_empty());
            let win = v.win;
            assert!(win.run(Duration::from_secs(20), || win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())), "{name}: never quiet");
            let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
            match &asked[..] {
                [Ask::Message { text, .. }] => assert!(text.contains(WORDS) && !text.contains("damaged"), "{road}/{name}: {text}"),
                more => panic!("{road}/{name}: {more:?}"),
            }
            assert!(v.win.seen(|s| !s.closed && s.shown.is_some()));
            // The whole one opens after it, without a word.
            v.app(|a| a.open_path(dir.join(name), Trigger::Open));
            v.until_shown(name);
            assert!(v.win.seen(|s| s.asked.is_empty()), "{name}");
        }
    }
    v.end(dir);
}

/// The preview kept for the next opening: not of a picture shown from a file whose drive
/// went away, which is black by then. (The load is told to have been a long one.)
#[cfg(windows)]
#[test]
fn no_preview_of_a_lost_picture() {
    let dir = scratch("preview");
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["lost.tif", "sound.tif"] {
        std::fs::write(dir.join(name), tiff(1000, 800, |x, y| [(x * 31 ^ y * 17) as u8, (x / 5) as u8, 90])).unwrap();
    }
    let v = Viewer::open(Some(dir.join("lost.tif")), (900, 641));
    for name in ["lost.tif", "sound.tif"] {
        v.app(|a| a.open_path(dir.join(name), Trigger::Open));
        v.until_shown(name);
        let frame = v.app(|a| {
            let p = a.picture.as_mut().unwrap();
            assert!(p.frame.is_view());
            let frame = p.frame.clone();
            if name == "lost.tif" {
                dfv_engine::sys::views::lose(frame.as_ptr(), frame.stride() * 800);
            }
            (p.asked_at, p.preview_asked) = (p.asked_at - 10.0, false);
            a.write_preview();
            frame
        });
        if name == "lost.tif" {
            // (Its writer has read the rows.)
            v.until("the loss", |_| frame.kept().is_err());
        }
    }
    let kept = |name: &str| super::previews::kept(&dir.join(name)).is_some();
    v.until("the preview", |_| kept("sound.tif"));
    // (Time for one that is written all the same, begun before this one.)
    std::thread::sleep(Duration::from_millis(500));
    assert!(!kept("lost.tif"));
    v.end(dir);
}

/// The same picture from a stick as from the disk, and nothing of it is mapped once it is
/// there: the window never reads a drive that can go.
#[test]
fn a_picture_from_a_stick() {
    drives::pretend();
    let dir = scratch("stick");
    let names = ["a.jpg", "b.png", "c.tif", "raw.tif"];
    make(&dir, &names);
    let v = Viewer::open(Some(dir.join("a.jpg")), (900, 641));
    for name in names {
        let seen: Vec<Vec<u8>> = [dir.clone(), dir.join("stick")]
            .map(|folder| {
                let path = if folder == dir { dir.join(name) } else { put(&dir.join(name), folder) };
                v.app(|a| a.open_path(path.clone(), Trigger::Open));
                v.until("it", |a| a.picture.as_ref().is_some_and(|p| p.store.header().path == path));
                v.until_shown(name);
                v.app(|a| {
                    a.settle(String::new());
                    a.redraw();
                });
                v.until("drawn", |_| true);
                let canvas = v.app(|a| a.layout.canvas);
                v.win.seen(|s| {
                    let px = s.shown.as_ref().unwrap();
                    let row = |y: i32| &px[((y * s.client.0 + canvas.x) * 4) as usize..][..canvas.w as usize * 4];
                    (canvas.y..canvas.y + canvas.h).flat_map(|y| row(y).to_vec()).collect()
                })
            })
            .into();
        assert!(seen[0] == seen[1], "{name}");
        // (Windows lets a file be written over only when nobody has it mapped.)
        std::fs::write(dir.join("stick").join(name), b"short").unwrap();
    }
    v.end(dir);
}

/// By hand, as it asks the network for a server: a picture on a share that doesn't answer
/// (an address nobody has, RFC 5737) is asked for. The window goes on meanwhile: how
/// long is the longest thing it does?
#[cfg(windows)]
#[test]
#[ignore = "waits for a server that isn't there"]
fn a_dead_share() {
    let dir = scratch("dead");
    make(&dir, &["a.jpg"]);
    let v = Viewer::open(Some(dir.join("a.jpg")), (900, 641));
    v.until_shown("a.jpg");
    v.win.seen(|s| s.took = Some(Vec::new()));
    let began = std::time::Instant::now();
    v.app(|a| a.open_path(r"\\192.0.2.1\share\a.jpg".into(), Trigger::Open));
    let asked = began.elapsed();
    let win = v.win;
    win.run(Duration::from_secs(90), || win.seen(|s| !s.asked.is_empty()));
    let told = v.win.seen(|s| std::mem::take(&mut s.asked));
    let took = v.win.seen(|s| s.took.take().unwrap());
    let longest = took.iter().map(|t| t.0).max().unwrap();
    println!("asked for in {asked:?}; {} things done in {:?}, the longest in {longest:?}; {told:?}", took.len(), began.elapsed());
    assert!(told.len() == 1 && asked.max(longest) < Duration::from_millis(100));
    v.end(dir);
}
