//! The switch for smoothing, its key and the setting, on the null window: what each
//! picture is drawn with, and what none of them changes.

use std::path::{Path, PathBuf};

use super::app_events::{key, moved, pressed, released};
use super::app_start::{pictures, tiff, Viewer};
use super::os::{Key, Mods};
use super::render::Rect;
use super::tools::settings;
use super::view::View;
use super::opener::Trigger;
use super::{words, App};

const NONE: Mods = Mods { shift: false, ctrl: false };
const SIZE: (u32, u32) = (300, 200);

fn pixel(n: u32) -> impl Fn(u32, u32) -> [u8; 3] {
    move |x, y| [(x * 37 + y * 11 + n * 50) as u8, (x * y * 7) as u8, (255 * ((x + y) % 2)) as u8]
}

fn folder(test: &str) -> PathBuf {
    let dir = pictures(&format!("smooth-{test}"), &[]);
    for n in 1..4 {
        std::fs::write(dir.join(format!("{n}.tif")), tiff(SIZE.0, SIZE.1, pixel(n))).unwrap();
    }
    dir
}

fn open(dir: &Path, client: (i32, i32)) -> Viewer {
    let v = Viewer::open(Some(dir.join("1.tif")), client);
    v.until_shown("1.tif");
    v
}

fn press(v: &Viewer, c: char) -> bool {
    let did = key(v.win, Key::Char(c), NONE, false);
    calm(v);
    did
}

fn calm(v: &Viewer) {
    v.until("the levels drawn from", |a| a.complete && !a.fallback.iter().any(|f| *f));
    assert!(v.win.run(std::time::Duration::from_secs(20), || v.win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())));
}

/// What the switch says, None: there is none.
fn says(v: &Viewer) -> Option<bool> {
    v.app(|a| {
        assert_eq!(a.chrome.texts.smooth.is_some(), a.chrome.switch.w > 0);
        a.chrome.texts.smooth
    })
}

/// Whether the picture `n` is there with squares of its own colours (true), or smooth.
/// On the screen too, not only in the buffer.
fn squares(v: &Viewer, n: u32) -> bool {
    v.win.update();
    let shown = v.win.seen(|s| (s.client, s.shown.clone().unwrap()));
    v.app(|a| {
        let (c, view) = (a.layout.canvas, a.view);
        let (mut same, mut all) = (0, 0);
        for (x, y) in (60..c.h - 60).step_by(7).flat_map(|y| (60..c.w - 60).step_by(7).map(move |x| (x, y))) {
            let at = |v: i32, size: i32, mid: f64| ((v as f64 + 0.5 - size as f64 / 2.0) / view.zoom + mid).floor();
            let (px, py) = (at(x, c.w, view.cx), at(y, c.h, view.cy));
            if px < 0.0 || py < 0.0 || px >= SIZE.0 as f64 || py >= SIZE.1 as f64 {
                continue;
            }
            let i = (((c.y + y) * shown.0 .0 + c.x + x) * 4) as usize;
            let [r, g, b] = pixel(n)(px as u32, py as u32);
            same += (shown.1[i..i + 3] == [b, g, r]) as u32;
            all += 1;
        }
        assert!(all > 100 && (same == all || same < all / 2), "neither: {same} of {all}");
        same == all
    })
}

fn zoom(v: &Viewer, zoom: f64) {
    v.app(|a| a.change_view(|v, _| *v = View { zoom, cx: 150.0, cy: 100.0, fitted: false }));
    calm(v);
}

/// Smooth at first at every zoom above 100%; the key makes squares of this picture's
/// pixels, and the next one is smooth again. Coming back is the next one too.
#[test]
fn for_this_picture_alone() {
    let dir = folder("alone");
    let v = open(&dir, (900, 641));
    zoom(&v, 1.0);
    // There is nothing to switch, and S is left to the system.
    assert_eq!(says(&v), None);
    assert!(!press(&v, 's') && squares(&v, 1) && v.app(|a| a.smoothing()));
    for z in [1.01, 1.5, 3.0, 8.59, 64.0] {
        zoom(&v, z);
        assert_eq!(says(&v), Some(true), "{z}");
        assert!(z > 60.0 || !squares(&v, 1), "{z}");
        assert!(press(&v, if z < 2.0 { 's' } else { 'S' }));
        assert_eq!((says(&v), squares(&v, 1)), (Some(false), true), "{z}");
        // Held, it is one press.
        assert!(key(v.win, Key::Char('s'), NONE, true));
        assert_eq!(says(&v), Some(false));
        assert!(press(&v, 's'));
        assert_eq!(says(&v), Some(true));
    }
    zoom(&v, 4.0);
    press(&v, 's');
    // It stays while this picture is looked at elsewhere, smaller and larger.
    for c in ['f', '1', '+', '+'] {
        press(&v, c);
    }
    assert_eq!((says(&v), squares(&v, 1)), (Some(false), true));
    for (k, name, n) in [(Key::PageDown, "2.tif", 2), (Key::PageUp, "1.tif", 1)] {
        assert!(key(v.win, k, NONE, false));
        v.until_shown(name);
        assert_eq!(says(&v), None, "{name} is fitted");
        zoom(&v, 4.0);
        assert_eq!((says(&v), squares(&v, n)), (Some(true), false), "{name}");
        press(&v, 's');
        assert!(squares(&v, n));
    }
    // The same file once more is the same picture.
    v.app(|a| a.open_path(dir.join("1.tif"), Trigger::Drop));
    v.until("read again", |a| a.pending_path.is_none() && a.complete && a.loaded.is_some());
    zoom(&v, 4.0);
    assert!(squares(&v, 1));
    v.end(dir);
}

/// Its pages are one picture.
#[test]
fn for_all_pages_of_a_file() {
    let dir = folder("pages");
    let of = |n: u32, x: u32, y: u32| pixel(n)(x, y);
    std::fs::write(dir.join("1.tif"), super::tools::pages::tests::tiff(&[SIZE, SIZE], of)).unwrap();
    let v = open(&dir, (900, 641));
    zoom(&v, 5.0);
    press(&v, 's');
    assert!(squares(&v, 0));
    assert!(key(v.win, Key::PageDown, Mods { ctrl: true, ..NONE }, false));
    v.until("page 2", |a| a.pending_path.is_none() && a.loaded.is_some() && a.picture.as_ref().unwrap().store.header().asked.page == 1);
    zoom(&v, 5.0);
    assert_eq!((says(&v), squares(&v, 1)), (Some(false), true));
    v.end(dir);
}

/// By the mouse, in the toolbar and in full screen; the bar doesn't cover less or more
/// for it, and there the key works too, with the bar away.
#[test]
fn by_mouse_and_in_full_screen() {
    let dir = folder("mouse");
    for client in [(900, 641), (420, 500)] {
        let v = open(&dir, client);
        zoom(&v, 6.0);
        let click = |r: Rect, y: i32| {
            let (x, y) = (r.x + r.w / 2, r.y + r.h / 2 + y);
            moved(v.win, x, y, false, NONE);
            pressed(v.win, x, y, true, NONE);
            released(v.win, x, y, true, NONE);
            calm(&v);
        };
        for on in [false, true, false] {
            click(v.app(|a| a.chrome.switch), 0);
            assert_eq!((says(&v), squares(&v, 1)), (Some(on), !on), "{client:?}");
        }
        v.win.seen(|s| s.screen = (1280, 800));
        assert!(key(v.win, Key::F11, NONE, false));
        calm(&v);
        assert!(squares(&v, 1) && press(&v, 's') && !squares(&v, 1));
        if !super::fullscreen::BAR {
            continue;
        }
        v.app(|a| a.slide_bar(true));
        v.until("the bar", |a| a.bar.down() && !a.bar.sliding());
        let at = |a: &mut App| a.bar.items[words::SMOOTHING_AT];
        let before = v.app(|a| a.bar.items.clone());
        click(v.app(at), v.app(|a| a.bar.y));
        assert!(squares(&v, 1) && v.app(|a| a.bar.items == before));
        // At 100% it goes, and with it what was under the pointer.
        press(&v, '1');
        assert!(v.app(|a| a.bar.items.len() == words::TOOLBAR.len() && a.bar.hot.is_none_or(|i| i < a.bar.items.len())));
        assert!(!key(v.win, Key::Char('s'), NONE, false));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The setting: for the picture on the screen at once, whatever was chosen for it; for
/// those after it; and for the next start. All else in the file stays.
#[test]
fn the_setting() {
    let dir = folder("setting");
    let ini = dir.join("window.ini");
    std::fs::write(&ini, "; mine\n[view]\nfade=windows\n").unwrap();
    super::placement::FOLDER.set(Some(dir.clone()));
    let v = open(&dir, (900, 641));
    zoom(&v, 5.0);
    let answer = |clicks: &[u16], k: Key| {
        let asked = settings::tests::in_box(&v, v.app(|a| a.smooth), None, clicks, k);
        assert!(asked.is_empty(), "the thumbnails: {asked:?}");
        calm(&v);
    };
    // Nothing changed, or given up: nothing is written, and the switch stays as it was.
    press(&v, 's');
    answer(&[], Key::Enter);
    answer(&[settings::SMOOTH], Key::Escape);
    assert_eq!(std::fs::read_to_string(&ini).unwrap(), "; mine\n[view]\nfade=windows\n");
    assert!(squares(&v, 1));
    press(&v, 's');
    answer(&[settings::SMOOTH], Key::Enter);
    assert_eq!((says(&v), squares(&v, 1)), (Some(false), true));
    assert_eq!(std::fs::read_to_string(&ini).unwrap(), "; mine\n[view]\nsmooth=off\nfade=windows\n");
    // The next picture too; the switch makes this one smooth, alone.
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("2.tif");
    zoom(&v, 5.0);
    assert!(squares(&v, 2) && press(&v, 's') && !squares(&v, 2));
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until_shown("3.tif");
    zoom(&v, 5.0);
    assert_eq!((says(&v), squares(&v, 3)), (Some(false), true));
    drop(v);
    // The next start.
    let v = open(&dir, (900, 641));
    zoom(&v, 5.0);
    assert_eq!((says(&v), squares(&v, 1)), (Some(false), true));
    super::placement::FOLDER.set(None);
    v.end(dir);
}

/// The smoothing and the thumbnails are two settings in one box: each is done alone, and
/// both at once, whatever there is to say of the thumbnails.
#[test]
fn the_setting_beside_the_thumbnails() {
    use crate::cmd_thumbnails::No;
    let dir = folder("beside");
    super::placement::FOLDER.set(Some(dir.clone()));
    let v = open(&dir, (900, 641));
    let (smoothing, all) = (settings::SMOOTH, settings::ALL);
    for (now, clicks, asked) in [
        (Ok("off"), &[smoothing][..], None),
        (Ok("off"), &[smoothing, all], Some("all")),
        (Ok("all"), &[smoothing], None),
        (Err(No::Gone("all")), &[smoothing], None),
        (Err(No::Gone("all")), &[smoothing, all], Some("off")),
        (Err(No::Gone("all")), &[all], Some("off")),
        (Err(No::Gone("missing")), &[smoothing, settings::MISSING], Some("off")),
        (Err(No::Dll), &[smoothing, all], None),
        (Err(No::Everybody), &[smoothing], None),
    ] {
        let was = v.app(|a| a.smooth);
        let what = format!("{now:?} {clicks:?}");
        assert_eq!(settings::tests::in_box(&v, was, Some(now), clicks, Key::Enter), asked.into_iter().collect::<Vec<_>>(), "{what}");
        assert_eq!(v.app(|a| a.smooth), was != clicks.contains(&smoothing), "{what}");
    }
}

/// A picture that can be seen through lies on white before it is smoothed: the colours
/// that its clear pixels have and nobody sees don't come in beside those that are seen.
#[test]
fn no_colour_of_what_is_clear() {
    use dfv_engine::rich::{Picture, Samples};
    let dir = folder("clear");
    // Grey, half clear in a row of pixels, then clear with a strong colour beneath.
    let px = |i: u32| match (i % 60, i / 60) {
        (0..30, _) => [30_000, 30_000, 30_000, 65_535],
        (30, _) => [30_000, 30_000, 30_000, 32_768],
        (_, y) => if y % 2 == 0 { [65_535, 0, 65_535, 0] } else { [0, 65_535, 0, 0] },
    };
    let clear = Picture { width: 60, height: 40, alpha: true, samples: Samples::U16((0..2400).flat_map(px).collect()) };
    let none = std::sync::atomic::AtomicI32::new(0);
    dfv_engine::export::png::write_rich(&dir.join("1.png"), &clear, [0, 0, 60, 40], None, 96.0, 1, &none).unwrap();
    std::fs::remove_file(dir.join("1.tif")).unwrap();
    let v = Viewer::open(Some(dir.join("1.png")), (900, 641));
    v.until_shown("1.png");
    for zoom in [1.5, 3.0, 8.59, 40.0] {
        v.app(|a| a.change_view(|v, _| *v = View { zoom, cx: 30.0, cy: 20.0, fitted: false }));
        calm(&v);
        let seen = v.app(|a| a.buf.as_ref().unwrap().copy_rect(a.layout.canvas));
        let (mut grey, mut white) = (0, 0);
        for p in seen.chunks_exact(4).filter(|p| p[..3] != [18, 16, 16]) {
            assert!(p[0] == p[1] && p[1] == p[2], "{zoom}: {p:?}");
            (grey, white) = (grey + (p[0] < 130) as u32, white + (p[0] == 255) as u32);
        }
        assert!(grey > 1000 && white > 1000, "{zoom}: {grey} {white}");
    }
    v.end(dir);
}

/// The pixel under the pointer is the file's either way, and the crop tool's view is as
/// the picture's.
#[test]
fn what_it_leaves_alone() {
    let dir = folder("alone-too");
    let v = open(&dir, (900, 641));
    zoom(&v, 7.0);
    let reads = || {
        [(200, 200), (451, 333), (610, 402)].map(|(x, y)| {
            moved(v.win, x, y, false, NONE);
            v.app(|a| a.chrome.texts.pixel.clone())
        })
    };
    let smooth = reads();
    assert!(smooth.iter().all(|s| s.contains("RGB")), "{smooth:?}");
    press(&v, 's');
    assert_eq!(reads(), smooth);
    press(&v, 'c');
    let canvas = |v: &Viewer| {
        calm(v);
        v.app(|a| a.buf.as_ref().unwrap().copy_rect(a.layout.canvas))
    };
    zoom(&v, 7.0);
    let hard = canvas(&v);
    assert!(press(&v, 's'));
    assert!(canvas(&v) != hard && press(&v, 's') && canvas(&v) == hard);
    v.end(dir);
}
