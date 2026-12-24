//! What of the tool outlives it in window.ini, what waits and what gives way, and the
//! window right after a key: small things that a user meets, each through the whole
//! tool.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::super::panel::id;
use super::super::words;
use super::tests::{raw_comes, raw_with, show_raw, Rig, CTRL, NONE};
use super::*;
use crate::viewer::app_events::{closing, key, moved};
use crate::viewer::app_start::{pictures, tiff, Viewer};
use crate::viewer::opener::Trigger;
use crate::viewer::os::{Answer, Ask};
use crate::viewer::placement;
use crate::viewer::view::View;
use crate::viewer::words::SAVE_AS_WAITS_FOR_RAW;

// ------------------------------------------------------------------- window.ini

const INI: &str = "[export]\nformat=tiff\nsave_as_format=jxl\nquality/jpeg=71\nlossless/jpeg=false\nremove_location=true\nremove_details=true\n[preview]\nside=false\n";

/// `act` in a window whose window.ini is `INI`, with `4.cr2` beside `1.tif`; then the
/// window is closed. Gives the file as it is after that, sorted out of its order.
fn ini_after(test: &str, picture: bool, act: &dyn Fn(&Rig)) -> Vec<String> {
    let dir = pictures(&format!("crop-ini-{test}"), &[("1.tif", 800, 600, [1, 2, 3])]);
    std::fs::write(dir.join("window.ini"), INI).unwrap();
    placement::FOLDER.set(Some(dir.clone()));
    let v = Viewer::open(picture.then(|| dir.join("1.tif")), (1200, 900));
    v.until("the window", |a| a.after_first_done && a.pending_path.is_none());
    let rig = Rig { v, dir };
    act(&rig);
    assert!(closing());
    let now = std::fs::read_to_string(rig.dir.join("window.ini")).unwrap();
    placement::FOLDER.set(None);
    rig.v.app(|a| a.opener.set_hold_raw(false));
    let Rig { v, dir } = rig;
    v.end(dir);
    // (The window's place is another matter.)
    now.lines().skip_while(|l| *l != "[export]").map(String::from).collect()
}

fn ini() -> Vec<String> {
    INI.lines().map(String::from).collect()
}

/// The tool was made by a key that came to nothing: what the user chose another day
/// stays as it was, the two ticks above all.
#[test]
fn window_ini_stays_when_nothing_came_of_it() {
    let raw = |rig: &Rig| {
        let file = rig.dir.join("4.cr2");
        let bytes = raw_with(&file, (600, 400));
        show_raw(rig, &file, &bytes);
    };
    let ways: [(&str, bool, &dyn Fn(&Rig)); 7] = [
        ("as-nothing", false, &|r| assert!(r.key(Key::Char('s'), CTRL))),
        ("c-raw-esc", true, &|r| {
            raw(r);
            r.c();
            assert!(r.key(Key::Escape, NONE) && !r.is_open());
        }),
        ("c-raw", true, &|r| {
            raw(r);
            r.c();
            assert!(!r.is_open());
        }),
        ("as-raw", true, &|r| {
            raw(r);
            assert!(r.key(Key::Char('s'), CTRL) && r.asked().is_empty());
        }),
        ("as-opening", true, &|r| {
            r.v.app(|a| a.open_path(r.dir.join("1.tif"), Trigger::Open));
            assert!(key(r.win(), Key::Char('s'), CTRL, false));
        }),
        ("as-given-up", true, &|r| assert!(r.key(Key::Char('s'), CTRL) && r.asked().len() == 1)),
        ("c-c", true, &|r| (r.c(), r.c()).0),
    ];
    for (what, picture, act) in ways {
        assert_eq!(ini_after(what, picture, act), ini(), "{what}");
    }
}

/// What was chosen is written with the window's place: from the panel, though the
/// keyboard has not left the field; from "Save as" without it; and from the preview's
/// window.
#[test]
fn window_ini_gets_what_was_chosen() {
    let with = |changes: &[(&str, &str)]| {
        let other = |l: String| changes.iter().find(|c| l == c.0).map_or(l, |c| c.1.into());
        ini().into_iter().map(other).collect::<Vec<String>>()
    };
    let typed = ini_after("typed", true, &|r| {
        r.c();
        assert_eq!(r.panel(|p| p.model.format.key), "tiff");
        r.format("jpeg");
        r.click(id::QUALITY);
        r.key(Key::Char('a'), CTRL);
        r.typed("64");
        assert!(r.keys());
    });
    assert_eq!(typed, with(&[("format=tiff", "format=jpeg"), ("quality/jpeg=71", "quality/jpeg=64")]));
    let saved = ini_after("saved", true, &|r| {
        // (An ending of its own says the format.)
        r.answer(Answer::File { path: r.dir.join("x.bmp"), filter: 0 });
        assert!(r.key(Key::Char('s'), CTRL));
        let asked = r.asked();
        assert!(matches!(&asked[..], [Ask::Save { start, .. }] if start.ends_with("1.jxl")), "{asked:?}");
        r.wait();
        r.has(&["window.ini", "x.bmp"]);
    });
    assert_eq!(saved, with(&[("save_as_format=jxl", "save_as_format=bmp")]));
    let side = ini_after("side", true, &|r| {
        r.c();
        r.click(id::PREVIEW);
        r.until("the preview", |t| !t.previewer.state().busy);
        assert_eq!(r.tool(|t| t.previewer.settings()), [("side".to_string(), "false".to_string())]);
        r.there(r.tool(|t| t.previewer.side_by_side_at()));
        r.others()[0].close();
        r.quiet();
    });
    assert_eq!(side, with(&[("side=false", "side=true")]));
}

// ------------------------------------------------------------ what waits for a RAW

/// Of C and Ctrl+S on a RAW file's JPEG comes what was asked for last, each says that
/// it waits, and a closed panel's export doesn't come at all.
#[test]
fn what_was_asked_for_last_comes() {
    let dir = pictures("crop-last", &[("1.tif", 800, 600, [1, 2, 3])]);
    let rig = Rig::of(dir, "1.tif", (1200, 900), 96);
    let file = rig.dir.join("4.cr2");
    let raw = raw_with(&file, (600, 400));
    let save_as = |rig: &Rig| assert!(rig.key(Key::Char('s'), CTRL));

    show_raw(&rig, &file, &raw);
    rig.c();
    assert_eq!(rig.line(), CROP_WAITS_FOR_RAW);
    save_as(&rig);
    assert_eq!(rig.line(), SAVE_AS_WAITS_FOR_RAW);
    raw_comes(&rig, &file);
    assert!(!rig.is_open() && matches!(rig.asked()[..], [Ask::Save { .. }]));

    show_raw(&rig, &file, &raw);
    save_as(&rig);
    assert_eq!(rig.line(), SAVE_AS_WAITS_FOR_RAW);
    rig.c();
    assert_eq!(rig.line(), CROP_WAITS_FOR_RAW);
    raw_comes(&rig, &file);
    assert!(rig.is_open() && rig.asked().is_empty(), "the panel alone");

    // Esc then gives up the only one there is.
    show_raw(&rig, &file, &raw);
    rig.c();
    save_as(&rig);
    rig.c();
    assert!(rig.key(Key::Escape, NONE) && !rig.key(Key::Escape, NONE));
    raw_comes(&rig, &file);
    assert!(!rig.is_open() && rig.asked().is_empty());

    // The panel goes while its Export or Preview waits: with it went the box.
    for wish in [id::EXPORT_NOW, id::PREVIEW] {
        rig.c();
        if rig.crop().is_none() {
            rig.click(id::CROP);
        }
        show_raw(&rig, &file, &raw);
        rig.click(wish);
        assert!(rig.tool(|t| t.saver.waits() || t.previewer.waits()));
        rig.click_at(rig.button(Act::Crop).unwrap());
        assert!(!rig.is_open() && rig.line() == crate::viewer::words::VIEW_HINT, "{}", rig.line());
        raw_comes(&rig, &file);
        assert!(rig.asked().is_empty() && rig.others().is_empty() && !rig.tool(|t| t.saver.busy() || t.previewer.state().busy), "{}", rig.line());
    }
    // Export and Preview in place of "Save as", and that in place of them.
    rig.c();
    let ready = |t: &mut Crop| !t.saver.busy() && !t.previewer.state().busy;
    for asked in [[2, 0], [2, 1], [0, 2], [1, 2], [1, 0], [0, 1]] {
        show_raw(&rig, &file, &raw);
        for one in asked {
            match one {
                0 => rig.click(id::EXPORT_NOW),
                1 => rig.click(id::PREVIEW),
                _ => save_as(&rig),
            }
        }
        raw_comes(&rig, &file);
        rig.until("the end", ready);
        let (titles, windows) = (rig.asked(), rig.others());
        match (asked[1], &titles[..]) {
            (0, [Ask::Save { title, .. }]) => assert_eq!(title, words::EXPORT_TITLE),
            (2, [Ask::Save { title, .. }]) => assert_eq!(title, words::SAVE_AS_TITLE),
            (1, []) => {}
            _ => panic!("{asked:?}: {titles:?}"),
        }
        assert_eq!(windows.len(), (asked[1] == 1) as usize, "{asked:?}");
        windows.iter().for_each(|w| w.close());
        rig.quiet();
        rig.agrees();
    }
    rig.c();
    // "Save as" needs no panel, so it still comes.
    rig.c();
    show_raw(&rig, &file, &raw);
    save_as(&rig);
    rig.c();
    raw_comes(&rig, &file);
    assert!(!rig.is_open() && matches!(rig.asked()[..], [Ask::Save { .. }]));
    rig.end();
}

// ------------------------------------------------------------------------- keys

/// An open list has the letters that are the window's while it is closed.
#[test]
fn an_open_list_keeps_its_letters() {
    let rig = Rig::new("letters", (1200, 1000), 96);
    let zoom = || rig.v.app(|a| a.view.zoom);
    let was = zoom();
    rig.click(id::FORMAT);
    for c in ['c', 'f', '1', '+', '0'] {
        rig.key(Key::Char(c), NONE);
        assert!(rig.is_open() && rig.panel(|p| p.popup()) && zoom() == was, "{c}");
    }
    rig.key(Key::Escape, NONE);
    assert!(rig.is_open() && rig.keys() && !rig.panel(|p| p.popup()));
    rig.key(Key::Char('1'), NONE);
    assert_eq!(zoom(), 1.0);
    rig.key(Key::Char('c'), NONE);
    assert!(!rig.is_open());
    rig.end();
}

/// What is typed in the panel counts when a question comes, as in 1.1.0, whose dialogs
/// took the keyboard from the field. After Ctrl+S the box is turned; when the window is
/// closed during a save (the sizes and the angle are off then) a quality that is none
/// is what it was.
#[test]
fn a_question_takes_what_is_typed() {
    let rig = Rig::new("typed", (1200, 1000), 96);
    let text = |id| rig.panel(|p| p.host.tree.text(id).to_string());
    rig.click(id::ANGLE);
    rig.key(Key::Char('a'), CTRL);
    rig.typed("7");
    assert_eq!((rig.crop().unwrap()[4], text(id::ANGLE)), (0.0, "7".into()));
    assert!(rig.key(Key::Char('s'), CTRL));
    assert_eq!((rig.crop().unwrap()[4], text(id::ANGLE), rig.asked().len()), (7.0, "7.00".into(), 1));
    rig.tool(|t| t.saver.hold(true));
    rig.answer(Answer::File { path: rig.dir.join("x.jpg"), filter: 0 });
    rig.click(id::EXPORT_NOW);
    rig.click(id::QUALITY);
    rig.key(Key::Char('a'), CTRL);
    rig.key(Key::Backspace, NONE);
    assert_eq!(text(id::QUALITY), "");
    rig.win().close();
    rig.quiet();
    assert_eq!((text(id::QUALITY), rig.others().len()), ("95".into(), 1));
    rig.press(super::super::close::KEEP);
    Saver::let_go();
    rig.wait();
    rig.has(&[]);
    rig.end();
}

/// The arrows for other pictures go when the box comes under the pointer.
#[test]
fn no_arrow_stays_over_the_box() {
    let rig = Rig::new("arrows", (1200, 900), 96);
    // (Whether they are to be seen; and to go by themselves in a while, not now.)
    let arrows = || rig.v.app(|a| (a.arrows.iter().any(|a| a.visible), a.rest_timer));
    let (x, y) = rig.on_the_box((0.0, 0.0));
    rig.c();
    moved(rig.win(), x, y, false, NONE);
    rig.quiet();
    assert_eq!(arrows(), (true, true));
    rig.c();
    assert!(rig.crop().is_some() && !arrows().1);
    assert!(rig.win().run(Duration::from_secs(20), || !arrows().0));
    rig.end();
}

// -------------------------------------------------------------- the first frame

/// Key `k` pressed: the window as it is shown at once, and when nothing more comes.
fn two_frames(rig: &Rig, k: Key) -> [Vec<u8>; 2] {
    let shown = || rig.win().seen(|s| s.shown.clone().unwrap());
    key(rig.win(), k, NONE, false);
    let first = shown();
    rig.quiet();
    [first, shown()]
}

/// The panel comes or goes, or the bars do in a window that stays as large: the picture
/// is drawn sharp after the first frame (`App::on_size`). That one may be soft, but it
/// has all of the picture in its place.
#[test]
fn the_first_frame_has_the_whole_picture() {
    for (dpi, client) in [(96, (1920, 1080)), (192, (2400, 1500))] {
        let dir = pictures(&format!("crop-first{dpi}"), &[]);
        std::fs::write(dir.join("1.tif"), tiff(4000, 3000, |x, y| [(x / 20) as u8, (y / 15) as u8, 220])).unwrap();
        let rig = Rig::of(dir, "1.tif", client, dpi);
        // Fitted; then not, in the middle and in the corners; more than the window has, and
        // less than that.
        let views = [None, Some((1.0, 2000.0, 1500.0)), Some((1.0, 0.0, 0.0)), Some((1.0, 4000.0, 3000.0)), Some((0.5, 1900.0, 0.0)), Some((2.5, 300.0, 1500.0)), Some((0.1, 0.0, 0.0))];
        for view in views {
            for (press, k) in [Key::Char('c'), Key::Char('c'), Key::F11, Key::Char('c'), Key::Char('c'), Key::F11].into_iter().enumerate() {
                rig.v.app(|a| {
                    let g = a.geom().unwrap();
                    let mut v = View::fitted(&g);
                    if let Some((zoom, cx, cy)) = view {
                        v = View { zoom, cx, cy, fitted: false };
                        v.clamp(&g);
                    }
                    a.apply_view(v);
                });
                rig.quiet();
                let [first, sharp] = two_frames(&rig, k);
                let (c, v) = rig.v.app(|a| (a.layout.canvas, a.view));
                let (mut n, w) = (0, rig.win().seen(|s| s.client.0));
                for (i, (a, b)) in first.chunks_exact(4).zip(sharp.chunks_exact(4)).enumerate() {
                    let (x, y) = (i as i32 % w, i as i32 / w);
                    let (ix, iy) = v.to_image((x - c.x) as f64 + 0.5, (y - c.y) as f64 + 0.5, c.w as f64, c.h as f64);
                    // (Where the picture ends it runs into the canvas, two pixels wide.)
                    let far = 3.0 / v.zoom;
                    if x < c.x + c.w && y >= c.y && y < c.y + c.h && ix > far && iy > far && ix < 4000.0 - far && iy < 3000.0 - far {
                        assert!(b[0] == 220 && a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 2), "{dpi} {view:?} press {press}: {a:?} for {b:?} at {x} {y}");
                        n += 1;
                    }
                }
                assert!(n > 100_000, "{n}");
            }
        }
        rig.end();
    }
}

/// A canvas that isn't drawn yet is no stand-in: what is there of the picture is drawn.
#[test]
fn a_half_drawn_canvas_is_drawn_anew() {
    let rig = Rig::new("half", (1200, 900), 96);
    for _ in 0..2 {
        rig.v.app(|a| {
            let c = a.layout.canvas;
            a.buf.as_mut().unwrap().fill(Rect { y: c.y + 300, h: 200, ..c }, [255, 0, 255]);
            a.drawn[300..500].iter().for_each(|d| d.store(false, Ordering::Relaxed));
        });
        let [first, last] = two_frames(&rig, Key::Char('c'));
        assert!(first == last && !first.chunks_exact(4).any(|p| p[..3] == [255, 0, 255]));
    }
    rig.end();
}
