//! A camera's RAW files on the null window: shown by the JPEG in them, which stays
//! until the sensor's picture is needed (PHASE6_DESIGN 5.2, P6-V13).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::app_events::{key, moved, wheel};
use super::app_start::{pictures, Viewer};
use super::folder::Listing;
use super::opener::{Raw, Sensor};
use super::os::{Key, Mods};
use super::{steps, words, App};

#[path = "../../../dfv_engine/tests/common/raws.rs"]
mod raws;

const NONE: Mods = Mods { shift: false, ctrl: false };
/// The JPEG's colours in its quarters: not those the sensor data is developed to.
const JPEG: [[u8; 3]; 4] = [[150, 60, 60], [60, 150, 60], [60, 60, 150], [90, 90, 90]];

/// A camera's file as small as it gets: sensor data of `sensor` pixels, red, green, blue
/// and grey in its quarters, and a JPEG of `jpeg` pixels of the same.
pub(super) fn raw(sensor: (u32, u32), jpeg: (u32, u32)) -> Vec<u8> {
    let mut file = raws::dng(sensor.0, sensor.1, 1, false);
    let (w, h) = jpeg;
    let rgb: Vec<u8> = (0..w * h).flat_map(|i| JPEG[(2 * (i / w * 2 / h) + i % w * 2 / w) as usize]).collect();
    static MADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("dfv-raw-{}-{made}.jpg", std::process::id()));
    super::previews::store(&path, &rgb, w, h).unwrap();
    let jpeg = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    // A second directory, named at the end of the first: where the JPEG is.
    let end = 10 + 12 * u16::from_le_bytes([file[8], file[9]]) as usize;
    file.resize(file.len().next_multiple_of(2), 0);
    let at = file.len() as u32;
    file[end..end + 4].copy_from_slice(&at.to_le_bytes());
    file.extend(2u16.to_le_bytes());
    for (tag, value) in [(0x201u16, at + 30), (0x202, jpeg.len() as u32)] {
        file.extend([tag.to_le_bytes(), 4u16.to_le_bytes()].concat());
        file.extend([1u32.to_le_bytes(), value.to_le_bytes()].concat());
    }
    file.extend([0; 4]);
    file.extend(jpeg);
    file
}

/// A folder of such files.
fn raws(test: &str, of: &[(&str, (u32, u32), (u32, u32))]) -> PathBuf {
    let dir = pictures(test, &[]);
    for (name, sensor, jpeg) in of {
        std::fs::write(dir.join(name), raw(*sensor, *jpeg)).unwrap();
    }
    dir
}

fn shown(a: &mut App) -> Option<(Raw, bool)> {
    a.picture.as_ref().filter(|_| a.pending_path.is_none()).map(|p| (p.raw, p.at_rest))
}

/// Until `name` is on the screen by its JPEG, and that stays.
fn rests(v: &Viewer, name: &str) {
    v.until_shown(name);
    v.until("its rest", |a| shown(a) == Some((Raw::Preview, true)));
    v.until_shown(name);
}

/// Until the sensor's picture has taken the JPEG's place.
fn developed(v: &Viewer) {
    v.until("the sensor's picture", |a| shown(a).is_some_and(|s| s.0 == Raw::Real) && a.loaded.is_some() && a.complete);
    v.win.run(Duration::from_secs(20), || v.win.seen(|s| s.posted.is_empty() && s.invalid.is_empty()));
}

fn line(v: &Viewer) -> String {
    v.app(|a| a.chrome.texts.msg.clone())
}

fn reals(v: &Viewer) -> u64 {
    v.app(|a| a.opener.counts().reals)
}

/// Where on row `y` of the window the left half's colour ends, to a part of a pixel.
fn edge(v: &Viewer, y: i32) -> f64 {
    let c = v.app(|a| a.layout.canvas);
    let red = |x: i32| v.colour_at(x, y)[0] as f64;
    let (left, right) = (red(c.x + c.w / 4), red(c.x + c.w * 3 / 4));
    // (How much of the row is as the left end is.)
    let part: f64 = (c.x + c.w / 4..c.x + c.w * 3 / 4).map(|x| ((red(x) - right) / (left - right)).clamp(0.0, 1.0)).sum();
    (c.x + c.w / 4) as f64 + part
}

/// Looked at and paged through, a RAW file is its JPEG: nothing of the sensor's is
/// developed, the line says what is seen, the next is there already, and coming back
/// it is as it was.
#[test]
fn it_stays_on_its_jpeg() {
    let size = (900, 600);
    let names: Vec<String> = (1..=5).map(|k| format!("{k}.dng")).collect();
    let dir = raws("raw-page", &names.iter().map(|n| (n.as_str(), size, size)).collect::<Vec<_>>());
    let v = Viewer::open_ahead(dir.join("1.dng"), (700, 500));
    rests(&v, "1.dng");
    // (A weak PC, as GitHub's Mac with its three CPUs, reads nothing ahead before a page key.)
    let weak = crate::viewer::cache::weak_pc();
    let read_ahead = |name: &str| v.until(name, |a| weak || a.cache.report().entries.iter().any(|(path, _, made)| path.ends_with(name) && made.is_some()));
    let says = |v: &Viewer| {
        let (chip, warn, bar) = v.app(|a| (a.chrome.texts.chip, a.chrome.texts.warn.clone(), a.chrome.texts.bar.visible));
        assert_eq!((chip, warn.as_str(), bar), (true, words::RAW_CHIP, false));
        let line = line(v);
        assert!(line.starts_with("Loaded 900 \u{d7} 600 px in ") && line.contains("(the camera's preview, ") && line.ends_with(words::RAW_RESTS), "{line}");
        // Red, green, blue and grey as the JPEG has them.
        let c = v.app(|a| a.layout.canvas);
        for (k, want) in JPEG.iter().enumerate() {
            let at = (c.x + c.w * (1 + 2 * (k as i32 % 2)) / 4, c.y + c.h * (1 + 2 * (k as i32 / 2)) / 4);
            let got = v.colour_at(at.0, at.1);
            assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(*b) <= 3), "{k}: {got:?}");
        }
    };
    says(&v);
    for (press, to) in [(Key::PageDown, 1..5), (Key::PageUp, 1..5)] {
        for k in to {
            let name = if press == Key::PageDown { &names[k] } else { &names[4 - k] };
            read_ahead(name);
            assert!(key(v.win, press, NONE, false));
            assert!(weak || v.app(|a| a.shot.as_ref().unwrap().cache_hit), "{name}");
            rests(&v, name);
            says(&v);
        }
    }
    // (And to 100%: that is all the JPEG has.)
    assert!(key(v.win, Key::Char('1'), NONE, false));
    v.win.run(Duration::from_millis(100), || false);
    assert_eq!((reals(&v), shown_raw(&v)), (0, Raw::Preview));
    v.end(dir);
}

fn shown_raw(v: &Viewer) -> Raw {
    v.app(|a| a.picture.as_ref().unwrap().raw)
}

/// Past 100% the sensor's picture comes, once, in one drawing, and what is under the
/// mouse stays there; zoomed and moved meanwhile, it comes to where the view is then.
#[test]
fn zoomed_in_past_100_percent() {
    // (The sensor's picture has a few pixels more, as with some cameras.)
    for sensor in [(900, 600), (904, 604), (960, 640)] {
        let dir = raws("raw-zoom", &[("1.dng", sensor, (900, 600))]);
        let v = Viewer::open(Some(dir.join("1.dng")), (700, 500));
        rests(&v, "1.dng");
        let c = v.app(|a| a.layout.canvas);
        // On the line between red and green, a quarter of the height down.
        let (x, y) = (c.x + c.w / 2, c.y + c.h / 4);
        moved(v.win, x, y, false, NONE);
        let mut zoom = v.app(|a| a.view.zoom);
        while zoom * 1.25 <= 1.0 {
            wheel(v.win, x, y, 120, NONE);
            zoom *= 1.25;
        }
        assert_eq!(v.app(|a| a.picture.as_ref().unwrap().real_wanted), false, "{zoom}");
        v.app(|a| a.opener.set_hold_raw(true));
        wheel(v.win, x, y, 120, NONE);
        assert_eq!(line(&v), words::raw_preview_message("1.dng"));
        assert!(v.app(|a| a.chrome.texts.bar.busy && a.chrome.texts.chip));
        wheel(v.win, x, y, 240, NONE);
        assert!(key(v.win, Key::Down, NONE, false));
        let y = y - 40;
        v.until_shown("1.dng");
        let before = (edge(&v, y), v.app(|a| a.view));
        let old = v.colour_at(x - 60, y);
        // At every moment one of the two is there.
        v.app(|a| a.opener.set_hold_raw(false));
        let mut colours = vec![old];
        assert!(v.win.run(Duration::from_secs(20), || {
            let now = v.colour_at(x - 60, y);
            if colours.last() != Some(&now) {
                colours.push(now);
            }
            v.app(|a| shown(a).is_some_and(|s| s.0 == Raw::Real) && a.complete) && v.win.seen(|s| s.invalid.is_empty())
        }));
        developed(&v);
        assert_eq!(colours.len(), 2, "{colours:?}");
        let (after, view) = (edge(&v, y), v.app(|a| a.view));
        assert!((after - before.0).abs() <= before.1.zoom, "{sensor:?}: the edge from {} to {after}, at {}", before.0, before.1.zoom);
        let scale = if sensor.0 == 960 { 960.0 / 900.0 } else { 1.0 };
        assert!((view.zoom * scale - before.1.zoom).abs() < 1e-9 && !view.fitted, "{view:?}");
        if sensor == (900, 600) {
            assert_eq!(view, before.1);
        }
        let line = line(&v);
        assert!(line.starts_with(&format!("Loaded {} \u{d7} {} px in ", sensor.0, sensor.1)) && line.ends_with(words::RAW_DEVELOPED), "{line}");
        assert!(v.app(|a| !a.chrome.texts.chip && !a.chrome.texts.bar.visible));
        assert_eq!(reals(&v), 1);
        // Out and in again: it is there.
        assert!(key(v.win, Key::Char('f'), NONE, false));
        wheel(v.win, x, y, 1200, NONE);
        v.win.run(Duration::from_millis(50), || false);
        assert_eq!((reals(&v), shown_raw(&v)), (1, Raw::Real));
        v.end(dir);
    }
}

/// Paged away from while the sensor's picture is developed: that ends, nothing of it
/// comes any more or is kept, and coming back the JPEG is there, fitted.
#[test]
fn paged_away_from_meanwhile() {
    let size = (1500, 1000);
    let dir = raws("raw-away", &[("1.dng", size, size), ("2.dng", size, size)]);
    let v = Viewer::open(Some(dir.join("1.dng")), (700, 500));
    for (from, to, press) in [("1.dng", "2.dng", Key::PageDown), ("2.dng", "1.dng", Key::PageUp)] {
        rests(&v, from);
        // (A development of 300 ms.)
        v.app(|a| a.opener.set_linger(300, 0));
        for _ in 0..4 {
            assert!(key(v.win, Key::Char('+'), NONE, false));
        }
        assert!(v.app(|a| a.picture.as_ref().unwrap().real_asked));
        assert!(v.win.run(Duration::from_secs(20), || v.app(|a| a.opener.counts().made == 1)));
        assert!(key(v.win, press, NONE, false));
        v.app(|a| a.opener.set_linger(0, 0));
        rests(&v, to);
        assert!(v.app(|a| a.view.fitted));
        v.win.run(Duration::from_millis(400), || false);
        assert_eq!(shown_raw(&v), Raw::Preview);
        assert_eq!(v.app(|a| (a.opener.counts().retiring, a.opener.counts().problems.len())), (0, 0));
    }
    v.end(dir);
}

/// A small JPEG (Sony's, Pentax's) is no picture to stay on, nor is any where the file
/// says that something is wrong: the sensor's picture comes at once. One that is
/// smaller than the JPEG (Canon's sRAW) comes for the tools, not for a zoom.
#[test]
fn a_small_jpeg_and_a_small_sensor_picture() {
    let dir = raws("raw-small", &[("1.dng", (900, 600), (300, 200)), ("2.dng", (450, 300), (900, 600))]);
    // (3: half its sensor data would lie behind its end.)
    let mut cut = raw((900, 600), (900, 600));
    let at = cut.windows(8).position(|tag| tag == [0x11, 1, 4, 0, 1, 0, 0, 0]).unwrap() + 8;
    cut[at + 2] += 8;
    std::fs::write(dir.join("3.dng"), cut).unwrap();
    let v = Viewer::open(Some(dir.join("1.dng")), (700, 500));
    developed(&v);
    assert!(line(&v).starts_with("Loaded 900") && !line(&v).ends_with(words::RAW_DEVELOPED), "{}", line(&v));
    assert_eq!(v.app(|a| a.picture.as_ref().unwrap().sensor.get().copied()), Some(Sensor::AtOnce));
    assert!(key(v.win, Key::PageDown, NONE, false));
    rests(&v, "2.dng");
    assert!(line(&v).ends_with(&words::raw_is_smaller(450, 300)), "{}", line(&v));
    for _ in 0..4 {
        assert!(key(v.win, Key::Char('+'), NONE, false));
    }
    v.win.run(Duration::from_millis(50), || false);
    assert_eq!((reals(&v), shown_raw(&v)), (1, Raw::Preview));
    v.app(|a| a.want_real());
    developed(&v);
    assert_eq!(v.app(|a| a.picture.as_ref().unwrap().store.header().width), 450);
    assert!(key(v.win, Key::PageDown, NONE, false));
    v.until("the end of it", |a| shown(a).is_some_and(|s| s.0 == Raw::Real) && a.loaded.is_some());
    assert!(v.app(|a| a.chrome.texts.warn.contains("3.dng")), "{:?}", v.app(|a| (a.chrome.texts.warn.clone(), a.chrome.texts.msg.clone(), a.picture.as_ref().map(|p| (p.store.status().warning(), p.store.header().note.clone(), p.sensor.get().copied())))));
    v.end(dir);
}

/// `raw` with the JPEG's second half, where its rows are, made nothing.
fn torn(size: (u32, u32)) -> Vec<u8> {
    let mut file = raw(size, size);
    let start = file.windows(3).rposition(|b| b == [0xff, 0xd8, 0xff]).unwrap();
    let half = (start + file.len()) / 2;
    file[half..].fill(0);
    file
}

/// A damaged JPEG over sound sensor data is nothing to stay on: the sensor's picture
/// comes at once. Can't that be had, it is said what is wrong.
#[test]
fn a_damaged_jpeg() {
    let size = (900, 600);
    let dir = raws("raw-torn", &[("1.dng", size, size)]);
    std::fs::write(dir.join("2.dng"), torn(size)).unwrap();
    for named in [true, false] {
        // Named at the start, and paged to with reading ahead on.
        let v = if named { Viewer::open(Some(dir.join("2.dng")), (700, 500)) } else { Viewer::open_ahead(dir.join("1.dng"), (700, 500)) };
        if !named {
            rests(&v, "1.dng");
            assert!(key(v.win, Key::PageDown, NONE, false));
        }
        v.until("2.dng", |a| a.picture.as_ref().is_some_and(|p| p.store.header().path.ends_with("2.dng")));
        developed(&v);
        assert_eq!((reals(&v), v.app(|a| (a.chrome.texts.chip, a.chrome.texts.warn.clone()))), (1, (false, String::new())));
        assert!(line(&v).ends_with(words::RAW_DEVELOPED), "{}", line(&v));
        // The lower half is the sensor's, blue and grey: a pure blue the JPEG has not.
        let c = v.app(|a| a.layout.canvas);
        let [r, g, b] = v.colour_at(c.x + c.w / 4, c.y + c.h * 3 / 4);
        assert!(b > 180 && r < 60 && g < 60, "{r} {g} {b}");
    }
    // The sensor data is gone meanwhile, too.
    let v = Viewer::open(None, (700, 500));
    v.app(|a| a.opener.set_hold_raw(true));
    v.app(|a| a.open_path(dir.join("2.dng"), super::opener::Trigger::Open));
    v.until("its real decode asked for", |a| a.picture.as_ref().is_some_and(|p| p.real_asked));
    assert!(v.app(|a| a.chrome.texts.chip && a.chrome.texts.bar.visible));
    std::fs::write(dir.join("2.dng"), b"nothing").unwrap();
    v.app(|a| a.opener.set_hold_raw(false));
    v.until("the end of it", |a| a.picture.as_ref().unwrap().real_failed);
    let (chip, warn, wrong) = v.app(|a| (a.chrome.texts.chip, a.chrome.texts.warn.clone(), a.picture.as_ref().unwrap().store.status().warning()));
    assert_eq!((chip, warn), (false, words::warning("2.dng", &wrong.unwrap())));
    v.end(dir);
}

/// A tool asks for the sensor's picture before the file has been looked at: the line
/// says what it is as ever.
#[test]
fn wanted_before_it_is_known() {
    let dir = raws("raw-soon", &[("1.dng", (904, 604), (900, 600))]);
    let v = Viewer::open(Some(dir.join("1.dng")), (700, 500));
    v.until("the JPEG", |a| {
        let there = a.picture.is_some();
        a.want_real();
        there
    });
    developed(&v);
    assert_eq!(v.app(|a| a.picture.as_ref().unwrap().sensor.get().copied()), Some(Sensor::Rests(904, 604)));
    assert!(line(&v).ends_with(words::RAW_DEVELOPED), "{}", line(&v));
    v.end(dir);
}

/// Another file is asked for and can't be had: the JPEG is what it was, at rest or not.
#[test]
fn another_file_can_not_be_had() {
    let dir = raws("raw-bad", &[("1.dng", (900, 600), (900, 600))]);
    std::fs::write(dir.join("bad.png"), b"no picture").unwrap();
    let v = Viewer::open(Some(dir.join("1.dng")), (700, 500));
    rests(&v, "1.dng");
    let before = line(&v);
    let bad = |v: &Viewer| {
        v.app(|a| a.open_path(dir.join("bad.png"), super::opener::Trigger::Open));
        v.until("the refusal", |a| a.pending_path.is_none());
    };
    bad(&v);
    assert_eq!((line(&v), v.app(|a| a.chrome.texts.bar.visible), reals(&v)), (before, false, 0));
    // While the sensor's picture is developed: that is begun anew.
    v.app(|a| a.opener.set_linger(100, 0));
    for _ in 0..4 {
        assert!(key(v.win, Key::Char('+'), NONE, false));
    }
    bad(&v);
    assert_eq!(line(&v), words::raw_preview_message("1.dng"));
    v.app(|a| a.opener.set_linger(0, 0));
    developed(&v);
    // Zoomed in while the other one was on its way: it comes after that.
    v.app(|a| a.open_path(dir.join("1.dng"), super::opener::Trigger::Open));
    rests(&v, "1.dng");
    v.app(|a| a.opener.set_hold(true));
    v.app(|a| a.open_path(dir.join("bad.png"), super::opener::Trigger::Open));
    for _ in 0..4 {
        key(v.win, Key::Char('+'), NONE, false);
    }
    assert!(v.app(|a| !a.picture.as_ref().unwrap().real_wanted));
    v.app(|a| a.opener.set_hold(false));
    developed(&v);
    v.end(dir);
}

/// Through the folder `DFV_RAWS` forth and back, `DFV_ROUNDS` times, each picture
/// looked at for `DFV_LOOK` ms: how long each takes to be there whole, and the memory
/// at its peak. (LOCALAPPDATA is to be a folder of the run's own.)
#[test]
#[ignore = "DFV_RAWS=folder"]
fn paging_through_a_folder() {
    let Some(dir) = std::env::var_os("DFV_RAWS").map(PathBuf::from) else { return };
    let number = |name: &str, or: u64| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or);
    let (rounds, look) = (number("DFV_ROUNDS", 1), Duration::from_millis(number("DFV_LOOK", 300)));
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e != "json")).collect();
    let listed = Listing::beside(&files[0]).unwrap();
    while let Some(before) = listed.step(&files[0], -1).filter(|p| *p < files[0]) {
        files[0] = before;
    }
    let mut at = files[0].clone();
    let v = Viewer::open_ahead(at.clone(), (1500, 960));
    let there = |what: &PathBuf| {
        let mut took = None;
        v.until(&format!("{what:?}"), |a| {
            let here = a.picture.as_ref().is_some_and(|p| p.store.header().path == *what) && a.pending_path.is_none();
            took = a.shot.as_ref().filter(|_| here && a.after_first_done).and_then(|s| Some((s.full_paint? - s.key_pressed.unwrap_or(s.decode_started)) * 1e3));
            took.is_some()
        });
        took.unwrap()
    };
    let first = there(&at);
    v.win.run(look, || false);
    let (mut all, began) = (Vec::new(), Instant::now());
    for _ in 0..rounds {
        for (step, press) in [(1, Key::PageDown), (-1, Key::PageUp)] {
            for _ in 1..files.len() {
                at = listed.step(&at, step).unwrap();
                key(v.win, press, NONE, false);
                all.push((there(&at), at.file_name().unwrap().to_string_lossy().into_owned()));
                v.win.run(look, || false);
            }
        }
    }
    let (_, private, now, peak, peak_private) = steps::memory();
    let mut ms: Vec<f64> = all.iter().map(|(t, _)| *t).collect();
    ms.sort_by(f64::total_cmp);
    let mb = |b: u64| b as f64 / 1e6;
    let mut worst = all.clone();
    worst.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!(
        "PAGED {{\"n\":{},\"reals\":{},\"first\":{first:.2},\"median\":{:.2},\"p90\":{:.2},\"max\":{:.2},\"sum\":{:.1},\"secs\":{:.1},\"peak\":{:.0},\"now\":{:.0},\"private\":{:.0},\"peak_private\":{:.0},\"worst\":\"{}\"}}",
        ms.len(), reals(&v), ms[ms.len() / 2], ms[ms.len() * 9 / 10], ms[ms.len() - 1], ms.iter().sum::<f64>(), began.elapsed().as_secs_f64(),
        mb(peak), mb(now), mb(private), mb(peak_private),
        worst.iter().take(6).map(|(t, n)| format!("{n} {t:.0}")).collect::<Vec<_>>().join(", ")
    );
    if std::env::var_os("DFV_EACH").is_some() {
        for (t, n) in &all {
            println!("EACH {t:.2} {n}");
        }
    }
    drop(v);
}
