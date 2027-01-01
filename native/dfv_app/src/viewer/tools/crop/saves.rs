//! The files that come of the whole tool: what is set by keys and clicks in the panel
//! and on the picture, saved by its Export.

use dfv_engine::export::extra;
use dfv_engine::{Budget, Frame, Store};

use super::super::panel::id;
use super::super::save::tests::{adobe, converted, photo, tiff};
use super::tests::{Rig, CTRL, NONE, SHIFT};
use super::*;
use crate::viewer::os::Answer;

/// Over the bytes of all pixels, as Python's `zlib.crc32`.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |c, b| (0..8).fold(c ^ *b as u32, |c, _| c >> 1 ^ 0xEDB8_8320 & (c & 1).wrapping_neg()))
}

/// A picture is opened, cropped at 3.4 degrees and saved as TIFF: 1.1.0 saves the same
/// pixels from the same keys and clicks (`../tables/crop.txt`).
#[test]
fn a_turned_tiff_has_pythons_pixels() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    let line = include_str!("../tables/crop.txt").lines().next().unwrap();
    let ["file", width, height, ppi, crc] = line.split('\t').collect::<Vec<_>>()[..] else { panic!("{line}") };
    let dir = crate::viewer::app_start::pictures("crop-tiff", &[]);
    std::fs::write(dir.join("1.tif"), tiff(3000, 2000, 8, None, photo)).unwrap();
    let rig = Rig::of(dir, "1.tif", (1257, 780), 96);
    rig.c();
    rig.click(id::CROP);
    rig.put(id::ANGLE, "3.4");
    rig.format("tiff");
    let out = rig.dir.join("turned.tif");
    rig.answer(Answer::File { path: out.clone(), filter: 0 });
    let finder = || crate::viewer::asked::may_open(rig.win());
    assert!(finder());
    rig.click(id::EXPORT_NOW);
    // (A picture from Finder waits for its end.)
    assert!(finder() != rig.tool(|t| t.saver.busy()));
    rig.wait();
    assert!(finder());
    assert!((rig.crop().unwrap()[4] - 3.4).abs() < 1e-9);
    let store = std::sync::Arc::new(Store::open(&out, Budget::now()).unwrap());
    let h = store.header().clone();
    let frame = std::sync::Arc::new(Frame::new(h.width, h.height).unwrap());
    store.clone().start(frame.clone()).join().unwrap();
    let rgb = std::sync::Arc::into_inner(frame).unwrap().into_vec();
    let bytes = std::fs::read(&out).unwrap();
    let across = tiff_ppi(&bytes);
    // On an x64 processor without SSE4.1 the picture is made smaller in single-precision numbers
    // and not in whole ones (`resize/int8.rs`): of the 6,220,800 values 21,498 are another, by 1,
    // 2 of them by 2, for the turn comes after it.
    let whole = dfv_core::api::cpu_level() >= 2 || cfg!(target_arch = "aarch64");
    let crc = if whole { crc } else { "507547030" };
    assert_eq!((h.width.to_string(), h.height.to_string(), across.to_string(), crc32(&rgb).to_string()), (width.into(), height.into(), ppi.into(), crc.into()));
    drop(store);
    rig.has(&["turned.tif"]);
    rig.end();
}

/// The first directory's XResolution, in whole numbers.
fn tiff_ppi(t: &[u8]) -> u32 {
    assert_eq!(&t[..4], b"II*\0");
    let long = |at: usize| u32::from_le_bytes(t[at..at + 4].try_into().unwrap());
    let ifd = long(4) as usize;
    let tags = u16::from_le_bytes(t[ifd..ifd + 2].try_into().unwrap()) as usize;
    let at = (0..tags).map(|i| ifd + 2 + i * 12).find(|&at| t[at..at + 2] == 282u16.to_le_bytes()).expect("XResolution");
    let of = long(at + 8) as usize;
    (long(of) as f64 / long(of + 4) as f64).round() as u32
}

/// What `convert` is told for the file that Export would write now, and how large the
/// picture in it is.
pub(super) fn options(rig: &Rig) -> (String, (u32, u32)) {
    let size = rig.v.app(|a| a.picture.as_ref().map(|p| (p.store.header().width, p.store.header().height))).unwrap();
    rig.tool(|t| {
        let (b, m) = (t.over.crop.as_ref(), &t.panel.model);
        let (f, (quality, lossless)) = (m.format, m.quality(m.format));
        let out = m.export(b, size).unwrap();
        let mut all = format!("--format {}", f.key);
        all += if lossless { " --lossless" } else { "" };
        if f.quality > 0 && !lossless {
            all += &format!(" --quality {quality}");
        }
        all += if m.srgb { " --colour srgb" } else { "" };
        if let Some(b) = b {
            all += &format!(" --box {},{},{},{} --size {}x{} --angle {}", b.cx, b.cy, b.w, b.h, out.width, out.height, b.angle);
            // (`convert` refuses it where the file has no place for it.)
            let ppi = out.ppi.filter(|_| extra::of(f.key).unwrap().keeps.ppi);
            all += &ppi.map_or(String::new(), |ppi| format!(" --ppi {ppi}"));
            all += if m.linear && m.shrinks(Some(b)) { " --linear" } else { "" };
        }
        (all, (out.width, out.height))
    })
}

/// What is set in the panel and done on the picture before an export.
enum Way {
    Whole,
    /// Pixels across and down, and an angle typed.
    Screen(&'static str, &'static str, &'static str),
    /// Inches, PPI, and an angle.
    Print(&'static str, &'static str, &'static str, &'static str),
    /// Any box: its corner dragged so far, the wheel, the arrow keys, and percent.
    Free(&'static str),
}

/// Each format, whole and cropped, with all that can be set for it: the file that the
/// panel's Export writes is `dfv_app convert`'s for the same settings, byte for byte.
#[test]
fn each_format_is_what_convert_writes() {
    let dir = crate::viewer::app_start::pictures("crop-formats", &[]);
    std::fs::write(dir.join("a.tif"), tiff(1200, 800, 16, Some(&adobe()), photo)).unwrap();
    let rig = Rig::of(dir, "a.tif", (1257, 1000), 96);
    rig.c();
    let screen = |w, h, angle| Way::Screen(w, h, angle);
    // Format, quality, lossless, sRGB, linear light.
    let mut cases: Vec<(&str, &str, bool, bool, bool, Way)> = offered().iter().map(|f| (f.key, "", false, false, false, Way::Whole)).collect();
    cases.extend([
        ("jpeg", "41", false, true, true, screen("480", "270", "3.4")),
        ("png", "", false, false, false, Way::Print("4", "3", "100", "-90")),
        ("tiff", "", false, true, true, Way::Free("50")),
        ("webp", "71", false, false, false, screen("320", "200", "12.5")),
        ("webp", "", true, false, false, Way::Free("100")),
        ("jxl", "55", false, true, true, screen("300", "300", "-7")),
        ("jxl", "", true, false, false, screen("640", "480", "0")),
        ("avif", "63", false, false, false, Way::Free("70")),
        ("gif", "", false, false, true, screen("200", "150", "45")),
        ("pdf", "80", false, true, false, Way::Print("8", "10", "150", "0")),
        ("ico", "", false, false, false, screen("64", "64", "0")),
        ("fits", "", false, false, false, Way::Print("5", "7", "native", "1.25")),
        ("jpeg", "", false, false, false, Way::Free("180")),
        ("tiff", "", false, false, false, screen("1920", "1080", "0")),
    ]);
    cases.retain(|c| offered().iter().any(|f| f.key == c.0));
    let (mut turned, mut sizes) = (0, std::collections::BTreeSet::new());
    for (n, (key, quality, lossless, srgb, linear, way)) in cases.iter().enumerate() {
        let on = |id| rig.panel(|p| matches!(p.host.tree.node(id).unwrap().control, Control::Tick { on: true } | Control::Group { on: Some(true) }));
        let tick = |id, to: bool| {
            if on(id) != to {
                rig.click(id);
            }
            assert_eq!(on(id), to, "{key} {id}");
        };
        rig.format(key);
        let f = rig.panel(|p| p.model.format);
        if f.lossless {
            tick(id::LOSSLESS, *lossless);
        }
        if !quality.is_empty() {
            rig.put(id::QUALITY, quality);
        }
        rig.pick(id::COLOUR, *srgb as usize);
        tick(id::CROP, !matches!(way, Way::Whole));
        match way {
            Way::Whole => {}
            Way::Screen(w, h, angle) => {
                rig.click(id::RESOLUTION);
                rig.put(id::ACROSS, w);
                rig.put(id::DOWN, h);
                rig.click(id::LARGEST);
                rig.put(id::ANGLE, angle);
            }
            Way::Print(w, h, ppi, angle) => {
                rig.click(id::PRINT);
                rig.put(id::WIDTH, w);
                rig.put(id::HEIGHT, h);
                rig.put(id::PPI, ppi);
                rig.click(id::LARGEST);
                rig.put(id::ANGLE, angle);
            }
            Way::Free(scale) => {
                rig.click(id::FREEFORM);
                rig.put(id::ANGLE, "0");
                rig.click(id::LARGEST);
                rig.put(id::SCALE, scale);
                let (x, y) = rig.on_the_box((1.0, 1.0));
                use crate::viewer::app_events::{moved, pressed, released};
                moved(rig.win(), x, y, false, NONE);
                pressed(rig.win(), x, y, true, NONE);
                moved(rig.win(), x - 217, y - 143, true, NONE);
                released(rig.win(), x - 217, y - 143, true, NONE);
                rig.wheel(rig.on_the_box((0.0, 0.0)), 120, SHIFT);
                rig.wheel(rig.on_the_box((0.0, 0.0)), -240, CTRL);
                rig.key(Key::Right, SHIFT);
                rig.key(Key::Down, NONE);
            }
        }
        let may = rig.tool(|t| t.panel.model.shrinks(t.over.crop.as_ref()));
        assert_eq!(may, rig.panel(|p| p.host.tree.node(id::LINEAR).unwrap().enabled));
        if may {
            tick(id::LINEAR, *linear);
        }
        turned += rig.crop().is_some_and(|b| b[4] != 0.0) as u32;
        let (options, _) = options(&rig);
        let asked = [quality.is_empty() || options.contains(&format!("--quality {quality}")), options.contains("--lossless") == *lossless];
        assert!(asked == [true; 2] && options.contains("srgb") == *srgb && options.contains("--linear") == (may && *linear), "{options}");
        let name = format!("{n}{}", f.ext);
        rig.answer(Answer::File { path: rig.dir.join(&name), filter: 0 });
        rig.click(id::EXPORT_NOW);
        rig.wait();
        let made = std::fs::read(rig.dir.join(&name)).unwrap_or_else(|e| panic!("{options}: {e}, {}", rig.line()));
        assert!(made == converted(&rig.dir.join("a.tif"), &name, &options), "{options}: other bytes");
        assert!(rig.line().starts_with(&format!("Saved {name}  \u{b7}  ")), "{}", rig.line());
        rig.agrees();
        sizes.insert(made.len());
        std::fs::remove_file(rig.dir.join(&name)).unwrap();
        println!("{} bytes: {options}", made.len());
    }
    assert!(cases.len() >= 24 && turned >= 7 && sizes.len() >= cases.len() - 2, "{} {turned} {}", cases.len(), sizes.len());
    rig.has(&["a.tif"]);
    rig.end();
}
