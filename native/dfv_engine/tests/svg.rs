//! SVG (P6-F7): every drawing of `common::drawings` against resvg's own, drawn
//! whole on one thread; what is asked of the system for it; files made to do
//! harm, damaged ones, and what a cancel and a size do.

mod common;
#[path = "common/drawings.rs"]
mod drawings;
#[path = "common/job.rs"]
#[cfg(windows)]
mod job;
#[path = "common/job_linux.rs"]
#[cfg(not(windows))]
mod job;
#[path = "common/tries.rs"]
mod tries;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use dfv_engine::budget::Budget;
use dfv_engine::error::{Error, ErrorKind};
use dfv_engine::export::{self, Request};
use dfv_engine::how::How;
use dfv_engine::rich::{self, Samples};
use dfv_engine::sink::Frame;
use dfv_engine::sizeless::{self, size_at};
use dfv_engine::sniff::Kind;
use dfv_engine::store::Store;
use dfv_engine::svg::{self, fonts};
use drawings::{base64, gzip, Chance, Drawing, Pictures};
use resvg::{tiny_skia, usvg};

/// As `dfv_app` has it (main.rs): what is small and refused is answered from what is held
/// back. (On Windows on Arm the C libraries take from the same heap as Rust, and empty it;
/// GitHub, 2026-12-29: 288 and 600 bytes were refused, which ended the child. Linux and
/// macOS: `job`.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const PLENTY: Budget = Budget { ram: 16 << 30, workers: 4 };

/// The counter of fonts opened is the process's: tests with text wait here.
static TEXT: Mutex<()> = Mutex::new(());

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv_svg_{}_{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 60 x 40 pixels that fade out to one side, as a PNG and as a JPEG.
fn pictures() -> &'static Pictures {
    static MADE: OnceLock<Pictures> = OnceLock::new();
    MADE.get_or_init(|| {
        let (w, h) = (60u32, 40u32);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                [(x * 4) as u8, (y * 6) as u8, ((x ^ y) * 4) as u8, (255 - x * 4) as u8]
            })
            .collect();
        let mut png = Vec::new();
        let cancel = AtomicI32::new(0);
        dfv_core::api::png_write_rich(&mut png, dfv_core::api::PngPixels::Rgba8(&rgba), w as usize * 4, w, h, None, 96.0, 5, 0, 6, 64, 1, &cancel).unwrap();
        let dir = folder("pictures");
        let (from, to) = (dir.join("p.png"), dir.join("p.jpg"));
        std::fs::write(&from, &png).unwrap();
        let store = Arc::new(Store::open_to_save(&from, PLENTY, How::default()).unwrap());
        export::save(&store, &Request::new(export::formats::format_for_path(Path::new("x.jpg")).unwrap()), &to, &cancel).unwrap();
        drop(store);
        let jpeg = std::fs::read(&to).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        Pictures { png, jpeg }
    })
}

fn load(store: Store) -> Result<(u32, u32, Vec<u8>), Error> {
    let mut frame = loaded(store)?;
    Ok((frame.width(), frame.height(), frame.rows().to_vec()))
}

fn loaded(store: Store) -> Result<Frame, Error> {
    let frame = store.frame()?;
    store.load(&frame)?;
    Ok(frame)
}

/// The drawing in `file` as the engine draws it: RGB on white.
fn ours(file: &Path, size: Option<(u32, u32)>, workers: usize) -> Result<(u32, u32, Vec<u8>), Error> {
    load(Store::open_how(file, Budget { workers, ..PLENTY }, How { size, ..How::default() })?)
}

/// What resvg reads: text in UTF-8.
fn in_utf8(data: &[u8]) -> Vec<u8> {
    let units = |of: fn([u8; 2]) -> u16| char::decode_utf16(data[2..].chunks(2).map(|b| of([b[0], b[1]]))).map(Result::unwrap).collect::<String>().into_bytes();
    match data {
        [0xff, 0xfe, ..] => units(u16::from_le_bytes),
        [0xfe, 0xff, ..] => units(u16::from_be_bytes),
        [0x1f, 0x8b, ..] => data.to_vec(),
        _ => match std::str::from_utf8(data) {
            Ok(_) => data.to_vec(),
            Err(_) => data.iter().map(|&b| b as char).collect::<String>().into_bytes(),
        },
    }
}

fn unzipped(data: &[u8]) -> Vec<u8> {
    // (`gzip` stores its blocks as they are.)
    let (mut at, mut out) = (10, Vec::new());
    loop {
        let n = u16::from_le_bytes([data[at + 1], data[at + 2]]) as usize;
        out.extend_from_slice(&data[at + 5..at + 5 + n]);
        if data[at] == 1 {
            return out;
        }
        at += 5 + n;
    }
}

/// resvg's own drawing, whole, on this thread; None: the size it says itself.
fn theirs(data: &[u8], size: Option<(u32, u32)>) -> tiny_skia::Pixmap {
    theirs_within(data, size, 0)
}

/// The same on a canvas with `around` more pixels on each side.
fn theirs_within(data: &[u8], size: Option<(u32, u32)>, around: u32) -> tiny_skia::Pixmap {
    let data = in_utf8(data);
    let data = if data.starts_with(b"\x1f\x8b") { unzipped(&data) } else { data };
    let fonts = fonts::System::default();
    let resolvers = usvg::Resolvers { font: &fonts, ..usvg::Resolvers::default() };
    let tree = usvg::Tree::from_data(&data, &svg::options(), &resolvers).unwrap();
    let own = tree.size();
    let (w, h, ts) = match size {
        Some((w, h)) => (w, h, tiny_skia::Transform::from_scale(w as f32 / own.width(), h as f32 / own.height())),
        None => (own.width().ceil() as u32, own.height().ceil() as u32, tiny_skia::Transform::identity()),
    };
    let mut pixmap = tiny_skia::Pixmap::new(w + 2 * around, h + 2 * around).unwrap();
    resvg::render(&tree, ts.post_translate(around as f32, around as f32), &mut pixmap.as_mut());
    pixmap
}

/// Pixels around a drawing that no line of the tests' comes in over.
const AROUND: u32 = 120;

/// `wide`, `w` pixels wide with `AROUND` on each side, without those.
fn cut_out(wide: &[u8], w: u32) -> Vec<u8> {
    let (row, side) = ((w + 2 * AROUND) as usize * 3, AROUND as usize * 3);
    let rows = wide.chunks_exact(row).skip(AROUND as usize);
    let n = wide.len() / row - 2 * AROUND as usize;
    rows.take(n).flat_map(|r| r[side..row - side].to_vec()).collect()
}

/// Whether what is in `here` and not as in `there` (resvg's drawing) is nearer to what it draws
/// with room around: a thin line that comes in over the left or the top edge lies up to half a
/// pixel beside its place in resvg's, and not in ours (tiny-skia's scan/hairline_aa.rs).
fn truer(here: &[u8], there: &[u8], wide: &[u8]) -> bool {
    assert_eq!((here.len(), there.len()), (wide.len(), wide.len()));
    let (mut ours, mut its) = (0u64, 0u64);
    for ((a, b), w) in here.iter().zip(there).zip(wide).filter(|((a, b), _)| a != b) {
        ours += a.abs_diff(*w) as u64;
        its += b.abs_diff(*w) as u64;
    }
    println!("off by {ours} in all, resvg's by {its}");
    ours * 4 <= its
}

fn on_white(rgba: &[u8]) -> Vec<u8> {
    rgba.chunks_exact(4).flat_map(|p| [0, 1, 2].map(|c| p[c].saturating_add(255 - p[3]))).collect()
}

/// How many samples differ, and by how much at most.
fn apart(a: &[u8], b: &[u8]) -> (usize, u8) {
    assert_eq!(a.len(), b.len());
    let off = |(a, b): (&u8, &u8)| a.abs_diff(*b);
    (a.iter().zip(b).filter(|(a, b)| a != b).count(), a.iter().zip(b).map(off).max().unwrap_or(0))
}

fn written(dir: &Path, (name, data): &Drawing) -> PathBuf {
    let ext = if data.starts_with(b"\x1f\x8b") { "svgz" } else { "svg" };
    let file = dir.join(format!("{name}.{ext}"));
    std::fs::write(&file, data).unwrap();
    file
}

#[test]
fn every_drawing_is_the_one_resvg_draws() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("same");
    let all = drawings::all(pictures());
    assert!(all.len() >= 40, "{}", all.len());
    let (mut wrong, mut lines) = (Vec::new(), Vec::new());
    for drawing in &all {
        let file = written(&dir, drawing);
        for size in [None, Some(317), Some(1130)] {
            let own = theirs(&drawing.1, None);
            let size = size.map(|w| (w, (own.height() as u64 * w as u64 / own.width() as u64).max(1) as u32));
            let there = if size.is_none() { own } else { theirs(&drawing.1, size) };
            let there = (there.width(), there.height(), on_white(there.data()));
            for workers in [1, 5] {
                let here = ours(&file, size, workers).unwrap_or_else(|e| panic!("{}: {e:?}", drawing.0));
                assert_eq!((here.0, here.1), (there.0, there.1), "{}", drawing.0);
                let (count, most) = apart(&here.2, &there.2);
                // The one difference there is: a JPEG inside is decoded as
                // libjpeg does it, in the viewer, and by zune-jpeg in resvg.
                let allowed = if drawing.0.contains("jpeg") { 4 } else { 0 };
                // (And a thin line over the edge: `truer`.)
                let over = most > allowed && truer(&here.2, &there.2, &cut_out(&on_white(theirs_within(&drawing.1, size, AROUND).data()), here.0));
                if over {
                    lines.push(drawing.0.to_string());
                } else if most > allowed {
                    if std::env::var_os("DFV_SVG_WHERE").is_some() {
                        let at = here.2.iter().zip(&there.2).enumerate().filter(|(_, (a, b))| a != b);
                        for (i, (a, b)) in at.take(12) {
                            println!("{} {:?} at {}, {}: {a} for {b}", drawing.0, size, i / 3 % here.0 as usize, i / 3 / here.0 as usize);
                        }
                    }
                    wrong.push(format!("{} at {size:?} on {workers}: {count} samples, up to {most}", drawing.0));
                }
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    lines.dedup();
    assert_eq!(lines, ["many_curves"]);
}

/// Each drawing in each format there is, opened again.
#[test]
fn every_drawing_is_saved_in_every_format() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("formats");
    let files: Vec<PathBuf> = drawings::all(pictures()).iter().map(|d| written(&dir, d)).collect();
    let keys = "jpeg png tiff webp jxl avif jp2 jxr gif bmp tga qoi ppm fits pdf ico pgm pam pfm heic exr hdr psd dds icns cur pcx sgi wbmp xbm xpm jls";
    let formats: Vec<_> = keys.split(' ').filter_map(export::formats::save).collect();
    let (next, done) = (std::sync::atomic::AtomicUsize::new(0), AtomicI32::new(0));
    let not_yet = Mutex::new(std::collections::BTreeSet::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(fmt) = formats.get(i / files.len()) else { break };
                let file = &files[i % files.len()];
                let store = Arc::new(Store::open_to_save(file, Budget { workers: 2, ..PLENTY }, How::default()).unwrap());
                let (w, h) = (store.header().width, store.header().height);
                let out = dir.join(format!("{i}{}", fmt.ext));
                match export::save(&store, &Request::new(fmt), &out, &AtomicI32::new(0)) {
                    Ok(_) => {}
                    Err(export::Refusal::NotYet(_)) => {
                        not_yet.lock().unwrap().insert(fmt.key);
                        continue;
                    }
                    Err(e) => panic!("{} to {}: {e:?}", file.display(), fmt.key),
                }
                let saved = Store::open(&out, PLENTY).unwrap_or_else(|e| panic!("{} to {}: {e:?}", file.display(), fmt.key));
                let wants = if matches!(fmt.key, "ico" | "cur" | "icns") { (saved.header().width, saved.header().width) } else { (w, h) };
                assert_eq!((saved.header().width, saved.header().height), wants, "{} to {}", file.display(), fmt.key);
                done.fetch_add(1, Ordering::Relaxed);
                std::fs::remove_file(out).unwrap();
            });
        }
    });
    std::fs::remove_dir_all(dir).unwrap();
    println!("{} files of {} drawings; not yet: {:?}", done.load(Ordering::Relaxed), files.len(), not_yet.lock().unwrap());
    assert!(done.load(Ordering::Relaxed) as usize >= files.len() * 16);
}

/// What is clear stays clear in what the rich road gets.
#[test]
fn a_picture_keeps_what_is_clear() {
    let dir = folder("clear");
    for drawing in drawings::without_text(pictures()).iter().filter(|d| !d.0.contains("jpeg")).step_by(5) {
        let file = written(&dir, drawing);
        let there = theirs(&drawing.1, Some((400, 300)));
        let how = How { size: Some((400, 300)), ..How::default() };
        let here = svg::picture(&file, how, PLENTY, &AtomicI32::new(0)).unwrap();
        let read = |file: &Path| rich::read::read(file, Kind::Svg, how, false, PLENTY, &AtomicI32::new(0)).unwrap();
        let same = read(&file).unwrap();
        assert!(!same.alpha || same == here);
        assert_eq!((here.width, here.height, here.alpha), (400, 300, true));
        let Samples::U8(here) = &here.samples else { panic!() };
        for (p, q) in here.chunks_exact(4).zip(there.pixels()) {
            let q = q.demultiply();
            let q = [q.red(), q.green(), q.blue(), q.alpha()];
            assert!(p[3] == q[3] && (0..3).all(|i| p[i].abs_diff(q[i]) <= 1), "{}: {p:?} {q:?}", drawing.0);
        }
        // What covers the page has no opacity.
        let rect = |width| drawings::svg(40, 30, &format!("<rect width=\"{width}\" height=\"30\"/>")).into_bytes();
        let [some, all] = [("some", 20), ("all", 40)].map(|(name, wide)| read(&written(&dir, &(name, rect(wide)))).unwrap());
        assert!(some.alpha && !all.alpha && all.samples.len() == 400 * 300 * 3);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A drawing is saved with what can be seen through where the format can, and
/// where it can't that is said, but not of one that covers all of it.
#[test]
fn a_saved_drawing_keeps_what_is_clear() {
    use dfv_engine::export::{formats, keeps_line, Lost, Road};
    let dir = folder("saved-clear");
    let body = |wide| format!("<rect width=\"{wide}\" height=\"30\" fill=\"#c03020\"/><circle cx=\"30\" cy=\"15\" r=\"9\" fill=\"#2040a0\" opacity=\".5\"/>");
    let none = AtomicI32::new(0);
    for (name, wide, clear) in [("some", 20, true), ("all", 40, false)] {
        let file = written(&dir, &(name, drawings::svg(40, 30, &body(wide)).into_bytes()));
        let how = How { size: Some((400, 300)), ..How::default() };
        let picture = svg::picture(&file, how, PLENTY, &none).unwrap();
        let Samples::U8(want) = &picture.samples else { panic!() };
        for key in ["png", "tiff", "tga", "jpeg"] {
            let fmt = formats::save(key).unwrap();
            let out = dir.join(format!("{name}.{key}"));
            let store = Arc::new(Store::open_to_save(&file, PLENTY, how).unwrap());
            // (Before it is drawn nobody knows.)
            assert_eq!(keeps_line(store.header(), fmt, false).is_some(), key == "jpeg");
            let saved = export::save(&store, &Request::new(fmt), &out, &none).unwrap();
            assert_eq!(saved.phases.road == Road::Rich, key != "jpeg", "{name} {key}");
            assert_eq!(saved.lost.contains(&Lost::Transparency), key == "jpeg" && clear, "{name} {key}");
            assert_eq!(keeps_line(store.header(), fmt, false).is_some(), key == "jpeg" && clear);
            if key == "jpeg" {
                continue;
            }
            let back = Store::open_to_save(&out, PLENTY, How::default()).unwrap();
            assert_eq!(back.header().alpha, clear, "{name} {key}");
            if clear && key != "tga" {
                let kind = back.header().kind;
                let back = rich::read::read(&out, kind, How::default(), false, PLENTY, &none).unwrap().unwrap();
                assert!(back == picture, "{name} {key}");
            } else {
                let on_white = Store::open(&out, PLENTY).unwrap().load_frame().unwrap().0.into_vec();
                let off = on_white.chunks_exact(3).zip(want.chunks_exact(4)).map(|(p, q)| {
                    let on = |c: u8| (c as f64 * q[3] as f64 + 255.0 * (255 - q[3]) as f64) / 255.0;
                    (0..3).map(|i| (p[i] as f64 - on(q[i])).abs()).fold(0.0, f64::max)
                });
                assert!(off.fold(0.0, f64::max) <= 1.0, "{name} {key}");
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn no_font_is_opened_for_a_drawing_without_text() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("fonts");
    let before = fonts::OPENED.load(Ordering::Relaxed);
    for drawing in drawings::without_text(pictures()) {
        ours(&written(&dir, &drawing), None, 2).unwrap();
    }
    assert_eq!(fonts::OPENED.load(Ordering::Relaxed), before);
    // One of its two families and no other.
    let one = drawings::svg(300, 60, r#"<text x="9" y="30" font-family="Arial">one font</text><text x="99" y="30" font-family="Arial">and again</text>"#);
    ours(&written(&dir, &("one", one.into_bytes())), None, 2).unwrap();
    assert_eq!(fonts::OPENED.load(Ordering::Relaxed), before + 1);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A declaration that a browser can't read, or that only newer ones can, leaves
/// what was there before it; what draw.io, Mermaid and design tools write is
/// read. Each drawing is the one with the plain colours.
#[test]
fn colours_as_style_sheets_have_them() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("css");
    let drawn = |body: &str| ours(&written(&dir, &("css", drawings::svg(60, 40, body).into_bytes())), None, 1).unwrap().2;
    let shape = |attributes: &str| format!("<rect x=\"5\" y=\"5\" width=\"40\" height=\"25\" stroke-width=\"4\" {attributes}/>");
    let sheet = |css: &str, attributes: &str| format!("<style>{css}</style>{}", shape(attributes));
    let gradient = |stop: &str| format!("<linearGradient id=\"g\"><stop {stop}/></linearGradient>{}", shape("fill=\"url(#g)\""));
    let flood = |flood: &str| format!("<filter id=\"f\"><feFlood {flood}/></filter>{}", shape("filter=\"url(#f)\""));
    let cases = [
        // (draw.io's own, since its dark mode.)
        (
            shape("fill=\"#fff\" stroke=\"#000\" style=\"fill: light-dark(rgb(255, 0, 0), var(--ge-dark-color, #121212)); stroke: light-dark(rgb(0, 0, 255), rgb(255, 255, 255));\""),
            shape("fill=\"#f00\" stroke=\"#00f\""),
        ),
        (shape("fill=\"#0a0\" style=\"fill: var(--none, #f00)\""), shape("fill=\"#f00\"")),
        (shape("fill=\"#0a0\" style=\"fill: var(--none, light-dark(#f00, #00f))\""), shape("fill=\"#f00\"")),
        (sheet(":root { --main: #f00 } .a { fill: var(--main) }", "class=\"a\" fill=\"#0a0\""), shape("fill=\"#f00\"")),
        (sheet("svg { --main: #0a0 } rect { --main: #f00; fill: var(--main, #00f) }", ""), shape("fill=\"#f00\"")),
        (shape("fill=\"#0a0\" style=\"fill: rebeccapurple\""), shape("fill=\"#663399\"")),
        (shape("fill=\"#0a0\" style=\"fill: color(display-p3 1 0 0)\""), shape("fill=\"#0a0\"")),
        (shape("fill=\"#0a0\" style=\"fill: nothing-like-this; stroke: #f00\""), shape("fill=\"#0a0\" stroke=\"#f00\"")),
        (sheet("rect { fill: #f00; fill: lch(62.8% 25 29) }", ""), shape("fill=\"#f00\"")),
        (sheet("rect { fill: #f00; fill: oklch(70% .15 150) }", ""), shape("fill=\"#4cb86a\"")),
        (shape("fill=\"rgb(0 128 255 / 50%)\""), shape("fill=\"#0080ff\" fill-opacity=\".502\"")),
        (sheet(".a, .b { fill: #f00 !important } #r { fill: #00f }", "id=\"r\" class=\"x b\" style=\"fill: #0a0\""), shape("fill=\"#f00\"")),
        (shape("stroke=\"#0a0\" style=\"stroke: hsl(from red h s l)\""), shape("stroke=\"#0a0\"")),
        (gradient("stop-color=\"#0a0\" style=\"stop-color: light-dark(#f00, #00f)\""), gradient("stop-color=\"#f00\"")),
        (gradient("stop-color=\"#0a0\" style=\"stop-color: color-mix(in srgb, red, blue)\""), gradient("stop-color=\"#0a0\"")),
        (flood("flood-color=\"#0a0\" style=\"flood-color: var(--x, #f00)\""), flood("flood-color=\"#f00\"")),
        (flood("flood-color=\"#0a0\" style=\"flood-color: lab(50% 40 59)\""), flood("flood-color=\"#0a0\"")),
        (shape("color=\"#f00\" fill=\"currentColor\" style=\"color: device-cmyk(0 1 1 0)\""), shape("fill=\"#f00\"")),
        (shape("fill=\"#f00\" fill-opacity=\".5\" style=\"fill-opacity: much; stroke-width: calc(2px + 2px)\""), shape("fill=\"#f00\" fill-opacity=\".5\"")),
    ];
    let mut wrong = Vec::new();
    for (written, plain) in &cases {
        if drawn(written) != drawn(plain) {
            wrong.push(written.as_str());
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The letters a font lacks come from others, each script from one that has
/// it, and what belongs together stays so.
#[cfg(windows)]
#[test]
fn letters_the_font_lacks() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    // The glyphs of the first text in a drawing: their number in their font.
    let glyphs = |text: &str, family: &str| {
        let data = drawings::svg(600, 60, &format!("<text y=\"40\" font-family=\"{family}\">{text}</text>"));
        let fonts = fonts::System::default();
        let resolvers = usvg::Resolvers { font: &fonts, ..usvg::Resolvers::default() };
        let tree = usvg::Tree::from_data(data.as_bytes(), &svg::options(), &resolvers).unwrap();
        fn first(group: &usvg::Group) -> Option<&usvg::Text> {
            group.children().iter().find_map(|node| match node {
                usvg::Node::Text(text) => Some(&**text),
                usvg::Node::Group(group) => first(group),
                _ => None,
            })
        }
        let text = first(tree.root()).unwrap();
        text.layouted().iter().flat_map(|span| span.positioned_glyphs.iter().map(|glyph| (glyph.id.0, glyph.text.clone()))).collect::<Vec<_>>()
    };
    let (hindi, thai, joined) = ("\u{928}\u{92e}\u{938}\u{94d}\u{924}\u{947}", "\u{e2a}\u{e27}\u{e31}\u{e2a}\u{e14}\u{e35}", "\u{915}\u{94d}\u{937}");
    for text in [format!("{hindi} {thai}"), format!("{thai}{hindi}"), format!("Hello {hindi}, {thai} \u{4f60}\u{597d} \u{c548}\u{b155} \u{2192}\u{2713}"), format!("{hindi} \u{5e9}\u{5dc}\u{5d5}\u{5dd} {thai}")] {
        let all = glyphs(&text, "Arial");
        assert!(all.iter().all(|(id, _)| *id != 0), "{text}: {all:?}");
        // Whatever is taken from another font, the letters are all there, once.
        let letters = |text: &str| text.chars().filter(|c| !c.is_whitespace()).count();
        assert_eq!(all.iter().map(|(_, text)| letters(text)).sum::<usize>(), letters(&text), "{text}: {all:?}");
    }
    // Behind other letters or alone: the same signs.
    for word in [joined, hindi, thai] {
        let (alone, behind) = (glyphs(word, "Arial"), glyphs(&format!("Hello {word}"), "Arial"));
        assert_eq!(behind[behind.len() - alone.len()..], alone[..], "{word}");
    }
    assert_eq!(glyphs(joined, "Arial").len(), glyphs(joined, "Nirmala UI").len());
    // What is to be a picture in colours is one, whatever other fonts have; what no such font has isn't.
    for text in ["\u{2764}\u{fe0f}", "\u{263a}\u{fe0f}", "1\u{fe0f}\u{20e3}", "\u{2705}"] {
        assert_eq!(glyphs(text, "Arial"), glyphs(text, "Segoe UI Emoji"), "{text}");
    }
    assert_ne!(glyphs("\u{263a}", "Arial"), glyphs("\u{263a}", "Segoe UI Emoji"));
    assert_eq!(glyphs("\u{e9}\u{fe0f}", "Arial")[0].0, glyphs("\u{e9}", "Arial")[0].0);
    // One that no font has stays the box of the first font.
    assert_eq!(glyphs("a\u{F0123}b", "Arial").iter().map(|(id, _)| *id == 0).collect::<Vec<_>>(), [false, true, false]);
}

/// The words of a refusal, or the size of the picture; and how long it took.
fn tried(name: &str, data: &[u8], workers: usize) -> (Result<(u32, u32), Error>, Duration) {
    let dir = folder(&format!("tried_{name}"));
    let file = written(&dir, &("file", data.to_vec()));
    let (got, took) = timed(&file, workers);
    std::fs::remove_dir_all(dir).unwrap();
    (got.map(|(w, h, _)| (w, h)), took)
}

/// How long it takes when nothing else holds the PC up: the best of three, if
/// the first is a long one.
fn timed(file: &Path, workers: usize) -> (Result<(u32, u32, Vec<u8>), Error>, Duration) {
    let mut best = Duration::MAX;
    for _ in 0..3 {
        let started = Instant::now();
        let got = ours(file, None, workers);
        best = best.min(started.elapsed());
        if best < Duration::from_millis(900) {
            return (got, best);
        }
    }
    (ours(file, None, workers), best)
}

/// Within a second of the PC the mark was made on: 500 groups in one another, each a
/// layer of its own, take 0.33 s on four of its processors and 1.36 s on GitHub's
/// Windows on ARM (`tries::allowed` says how much slower that one is).
fn in_a_second(took: Duration, workers: usize) -> bool {
    let mark = Duration::from_secs(1);
    took < mark || took < mark.mul_f64(tries::allowed(workers))
}

#[test]
fn files_made_to_do_harm() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let body = |body: &str| drawings::svg(400, 300, body).into_bytes();
    let laughs = |n: usize, body: &str| {
        let rest: String = (1..12).map(|i| format!("<!ENTITY a{i} \"{}\">", format!("&a{};", i - 1).repeat(10))).collect();
        let text = drawings::svg(400, 300, &body.replace("ALL", &format!("&a{n};")));
        format!("<!DOCTYPE svg [<!ENTITY a0 \"ha\">{rest}]>{text}").into_bytes()
    };
    let entity = |value: String, times: usize| format!("<!DOCTYPE svg [<!ENTITY a \"{value}\">]>{}", drawings::svg(400, 300, &"&a;".repeat(times))).into_bytes();
    let doubles: String = (1..30).map(|i| format!("<g id=\"a{i}\"><use xlink:href=\"#a{0}\"/><use xlink:href=\"#a{0}\" x=\"1\"/></g>", i - 1)).collect();
    let masks: String = (1..26).map(|i| format!("<mask id=\"m{i}\"><rect width=\"400\" height=\"300\" fill=\"#fff\" mask=\"url(#m{0})\"/><rect width=\"400\" height=\"300\" fill=\"#fff\" mask=\"url(#m{0})\"/></mask>", i - 1)).collect();
    let clips: String = (1..9).map(|i| format!("<clipPath id=\"c{i}\">{}</clipPath>", format!("<rect width=\"400\" height=\"300\" clip-path=\"url(#c{})\"/>", i - 1).repeat(12))).collect();
    let mut refused: Vec<(&str, Vec<u8>, ErrorKind)> = vec![
        ("laughs", laughs(11, "<text y=\"50\">ALL</text>"), ErrorKind::TooBig),
        ("laughs_in_a_path", laughs(9, "<path d=\"ALL\"/>"), ErrorKind::TooBig),
        ("one_long_entity", entity("x".repeat(500_000), 120_000), ErrorKind::TooBig),
        ("elements_in_an_entity", entity("<g/>".repeat(50_000), 50_000), ErrorKind::TooBig),
        ("deep", body(&format!("{}{}", "<g>".repeat(100_000), "</g>".repeat(100_000))), ErrorKind::TooBig),
        ("use_doubles", body(&format!("<rect id=\"a0\" width=\"9\" height=\"9\"/>{doubles}<use xlink:href=\"#a29\"/>")), ErrorKind::TooBig),
        ("mask_doubles", body(&format!("<mask id=\"m0\"><rect width=\"400\" height=\"300\" fill=\"#fff\"/></mask>{masks}<rect width=\"399\" height=\"299\" mask=\"url(#m25)\"/>")), ErrorKind::TooBig),
        ("clips_by_twelve", body(&format!("<clipPath id=\"c0\"><rect width=\"400\" height=\"300\"/></clipPath>{clips}<rect width=\"399\" height=\"299\" clip-path=\"url(#c8)\"/>")), ErrorKind::TooBig),
        ("many_elements", body(&"<g/>".repeat(2_000_000)), ErrorKind::TooBig),
        ("deep_text", body(&format!("<text y=\"50\">{}a{}</text>", "<tspan>".repeat(100_000), "</tspan>".repeat(100_000))), ErrorKind::TooBig),
        ("deep_links_in_a_text", body(&format!("<text y=\"50\">{}a{}</text>", "<a>".repeat(100_000), "</a>".repeat(100_000))), ErrorKind::TooBig),
        ("links_in_a_text", body(&format!("<text y=\"50\">{}a{}</text>", "<a>".repeat(20_000), "</a>".repeat(20_000))), ErrorKind::TooBig),
        // (usvg finds no circle in a drawing without its name space.)
        ("uses_itself", b"<svg width=\"400\" height=\"300\"><g id=\"a\"><use href=\"#a\"/><rect width=\"9\" height=\"9\"/></g></svg>".to_vec(), ErrorKind::TooBig),
        ("no_size", drawings::svg(0, 0, "").into_bytes(), ErrorKind::Damaged),
    ];
    refused.push(("another_file_named", format!("<!DOCTYPE svg [<!ENTITY a SYSTEM \"file:///C:/Windows/win.ini\">]>{}", drawings::svg(9, 9, "<text>&a;</text>")).into_bytes(), ErrorKind::Damaged));
    for (name, data, kind) in refused {
        let (got, took) = tried(name, &data, 4);
        let e = got.expect_err(name);
        println!("{name}: {} ms, {}", took.as_millis(), e.reason);
        assert_eq!(e.kind, kind, "{name}: {e:?}");
        assert!(in_a_second(took, 4), "{name}: {took:?}");
    }

    // Those that are drawn all the same, or as far as it makes sense.
    let nested = |n: usize| (0..n).fold(drawings::svg(400, 300, "<rect width=\"9\" height=\"9\"/>"), |inside, _| {
        drawings::svg(400, 300, &format!("<image width=\"400\" height=\"300\" xlink:href=\"data:image/svg+xml;base64,{}\"/>", base64(inside.as_bytes())))
    });
    let chain: String = (1..500).map(|i| format!("<mask id=\"m{i}\" mask=\"url(#m{})\"><rect width=\"400\" height=\"300\" fill=\"#fff\"/></mask>", i - 1)).collect();
    let drawn: Vec<(&str, Vec<u8>)> = vec![
        ("uses_itself", body("<g id=\"a\"><use xlink:href=\"#a\"/><rect width=\"9\" height=\"9\"/></g>")),
        ("groups_in_groups", body(&format!("{}<rect width=\"399\" height=\"299\"/>{}", "<g opacity=\"0.99\">".repeat(500), "</g>".repeat(500)))),
        ("masks_in_masks", body(&format!("{chain}<rect width=\"399\" height=\"299\" mask=\"url(#m499)\"/>"))),
        ("a_filter_without_end", body("<filter id=\"f\" x=\"-100000%\" y=\"-100000%\" width=\"300000%\" height=\"300000%\"><feGaussianBlur stdDeviation=\"1000000\"/></filter><rect width=\"99\" height=\"99\" filter=\"url(#f)\"/>")),
        ("a_matrix_of_a_million", body(&format!("<filter id=\"f\"><feConvolveMatrix order=\"1000\" kernelMatrix=\"{}\"/></filter><rect width=\"399\" height=\"299\" filter=\"url(#f)\"/>", "1 ".repeat(1_000_000)))),
        ("a_tiny_pattern", body("<pattern id=\"p\" width=\"0.0001\" height=\"0.0001\" patternUnits=\"userSpaceOnUse\"><rect width=\"1\" height=\"1\" fill=\"red\"/></pattern><rect width=\"399\" height=\"299\" fill=\"url(#p)\"/>")),
        ("a_huge_pattern", body("<pattern id=\"p\" width=\"1000000\" height=\"1000000\" patternUnits=\"userSpaceOnUse\"><rect width=\"1\" height=\"1\" fill=\"red\"/></pattern><rect width=\"399\" height=\"299\" fill=\"url(#p)\"/>")),
        ("tiny_dashes", body("<path d=\"M0 0 L400 300\" stroke=\"red\" stroke-width=\"3\" stroke-dasharray=\"0.0001 0.0001\"/>")),
        ("far_away", body("<path d=\"M-1e30 -1e30 L1e30 1e30 L1e30 0z\" fill=\"red\"/><path d=\"M0 0L1e38 1e38 1e37 0z\" stroke=\"red\" stroke-width=\"1e30\"/>")),
        ("stops", body(&format!("<linearGradient id=\"g\">{}</linearGradient>{}", (0..50_000).map(|i| format!("<stop offset=\"{}\" stop-color=\"#{:06x}\"/>", i as f64 / 5e4, i * 77 % 0xffffff)).collect::<String>(), "<rect width=\"399\" height=\"299\" fill=\"url(#g)\"/>".repeat(20)))),
        ("drawings_in_drawings", nested(12).into_bytes()),
        ("huge", drawings::svg(1_000_000_000, 1_000_000_000, "<rect width=\"9\" height=\"9\"/>").into_bytes()),
    ];
    for (name, data) in drawn {
        let (got, took) = tried(name, &data, 4);
        println!("{name}: {} ms, {got:?}", took.as_millis());
        let (w, h) = got.unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(w >= 400 && h >= 300);
        assert!(in_a_second(took, 4), "{name}: {took:?}");
    }
}

/// 1 GB of spaces in 1 MB, by itself and inside a drawing.
#[test]
fn a_packed_file_can_t_fill_the_memory() {
    let deflated = |data: &[u8]| {
        // A block of one distance code: `data`, then 258 copies of its last letter at a time.
        let mut out = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\xff".to_vec();
        out.push(0);
        out.extend_from_slice(&(data.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(data.len() as u16)).to_le_bytes());
        out.extend_from_slice(data);
        // Fixed codes: length 258 is 11000101 (8 bits), distance 1 is 00000 (5 bits).
        let (mut bits, mut n) = (0b011u32, 3);
        for _ in 0..(1 << 30) / 258 {
            for (code, len) in [(0b1010_0011u32, 8), (0, 5)] {
                bits |= code << n;
                n += len;
                while n >= 8 {
                    out.push(bits as u8);
                    bits >>= 8;
                    n -= 8;
                }
            }
        }
        out.push(bits as u8);
        out.extend_from_slice(&[0; 16]);
        out
    };
    let head = drawings::svg(400, 300, "");
    let head = &head[..head.find("\n").unwrap()];
    let bomb = deflated(format!("{head} ").as_bytes());
    let (got, took) = tried("bomb", &bomb, 4);
    let e = got.unwrap_err();
    println!("{} bytes: {} ms, {}", bomb.len(), took.as_millis(), e.reason);
    assert_eq!(e.kind, ErrorKind::TooBig);
    assert!(in_a_second(took, 4), "{took:?}");
    let inside = drawings::svg(400, 300, &format!("<image width=\"400\" height=\"300\" xlink:href=\"data:image/svg+xml;base64,{}\"/>", base64(&bomb)));
    let (got, took) = tried("bomb_inside", inside.as_bytes(), 4);
    assert_eq!(got.unwrap(), (400, 300));
    assert!(in_a_second(took, 4), "{took:?}");
}

/// 2,000 files cut short or with bytes changed: each a picture or words,
/// within a second.
#[test]
fn damaged_files() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let mut all = drawings::all(pictures());
    let zipped: Vec<Drawing> = all.iter().step_by(4).map(|(name, data)| (*name, gzip(&in_utf8(data)))).collect();
    all.extend(zipped);
    let files: Vec<(usize, u64)> = (0..2000).map(|i| (i % all.len(), i as u64)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let (all, files, next) = (&all, &files, &next);
    let slowest = Mutex::new((Duration::ZERO, String::new()));
    let counts = [const { AtomicI32::new(0) }; 2];
    let dir = folder("damaged");
    std::thread::scope(|s| {
        for t in 0..4 {
            let (slowest, counts, dir) = (&slowest, &counts, &dir);
            s.spawn(move || loop {
                let Some(&(which, seed)) = files.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                let (name, data) = &all[which];
                let mut data = data.clone();
                let mut chance = Chance(seed * 7919 + 1);
                let what = seed / all.len() as u64 % 4;
                match what {
                    0 => data.truncate(chance.next() as usize % data.len()),
                    1 => {
                        for _ in 0..1 + chance.next() % 8 {
                            let at = chance.next() as usize % data.len();
                            data[at] = chance.next() as u8;
                        }
                    }
                    // Digits for digits: other sizes, places and numbers of things.
                    2 => {
                        for _ in 0..40 {
                            let at = chance.next() as usize % data.len();
                            if data[at].is_ascii_digit() {
                                data[at] = b"0123456789eE.-"[chance.next() as usize % 14];
                            }
                        }
                    }
                    // A piece of it once more, or taken out.
                    _ => {
                        let from = chance.next() as usize % data.len();
                        let upto = (from + 1 + chance.next() as usize % 300).min(data.len());
                        if chance.next() % 2 == 0 {
                            data.drain(from..upto);
                        } else {
                            let piece = data[from..upto].to_vec();
                            let at = chance.next() as usize % data.len();
                            data.splice(at..at, piece.iter().copied().cycle().take(piece.len() * 5));
                        }
                    }
                }
                let ext = if data.starts_with(b"\x1f\x8b") { "svgz" } else { "svg" };
                let file = dir.join(format!("{t}.{ext}"));
                std::fs::write(&file, &data).unwrap();
                let (got, took) = timed(&file, 2);
                match got {
                    Ok(_) => counts[0].fetch_add(1, Ordering::Relaxed),
                    Err(e) => {
                        assert!(!matches!(e.kind, ErrorKind::Internal | ErrorKind::Memory), "{name} {seed}: {e:?}");
                        assert!(!e.reason.is_empty());
                        counts[1].fetch_add(1, Ordering::Relaxed)
                    }
                };
                let mut slowest = slowest.lock().unwrap();
                if took > slowest.0 {
                    if took > Duration::from_millis(900) {
                        std::fs::write(std::env::temp_dir().join(format!("dfv_svg_slow_{seed}.{ext}")), &data).unwrap();
                    }
                    *slowest = (took, format!("{name}, {seed}, way {what}"));
                }
            });
        }
    });
    std::fs::remove_dir_all(dir).unwrap();
    let slowest = slowest.into_inner().unwrap();
    println!("{} drawn, {} refused, slowest {slowest:?}, peak {} MB", counts[0].load(Ordering::Relaxed), counts[1].load(Ordering::Relaxed), job::peak() >> 20);
    assert!(in_a_second(slowest.0, 2), "{slowest:?}");
}

const CHILD: &str = "DFV_TEST_SVG_CHILD";

/// Run one of the tests that are in a process of their own.
fn child(name: &str) {
    let out = job::felt(&mut Command::new(std::env::current_exe().unwrap()))
        .args(["--exact", name, "--nocapture", "--ignored", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "{}", out.status);
}

/// Small files that ask for much: each drawn or refused in words within
/// seconds, in 1.5 GB.
#[test]
fn files_that_ask_for_everything() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    child("files_that_ask_for_everything_child");
}

#[test]
#[ignore = "run by files_that_ask_for_everything, in a process of its own"]
fn files_that_ask_for_everything_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let body = |body: String| drawings::svg(400, 300, &body).into_bytes();
    let many = |n: usize, of: &dyn Fn(usize) -> String| (0..n).map(of).collect::<String>();
    const RECT: &str = "<rect width=\"9\" height=\"9\"/>";
    let steps = |n: usize, deep: usize| body(format!("<style>x{} rect{{fill:red}}</style>{}{RECT}{}", " g".repeat(n), "<g>".repeat(deep), "</g>".repeat(deep)));
    let long = "ab ".repeat(33_000);
    let head = drawings::svg(400, 300, "");
    let head = &head[..head.find('\n').unwrap()];
    let files: Vec<(&str, Vec<u8>)> = vec![
        ("trefs", body(format!("<text id=\"t\">{long}</text><text>{}</text>", "<tref xlink:href=\"#t\"/>".repeat(50_000)))),
        ("trefs_in_texts", body(format!("<text id=\"t\">{}</text>{}", &long[..9900], "<text><tref xlink:href=\"#t\"/></text>".repeat(50_000)))),
        ("trefs_to_nothing", body(format!("<text>{}</text>", "<tref xlink:href=\"#t\"/>".repeat(60_000)))),
        ("rules_of_six", steps(6, 100)),
        ("rules_of_24", steps(24, 400)),
        ("rules_of_children", body(format!("<style>x{} rect{{fill:red}}</style>{}{}{}", " g > g".repeat(12), "<g>".repeat(300), RECT.repeat(20), "</g>".repeat(300)))),
        ("rules_of_neighbours", body(format!("<style>{}g rect{{fill:red}}</style>{}{}{}", "g + g ".repeat(12), "<g><g/>".repeat(300), RECT.repeat(20), "</g>".repeat(300)))),
        ("a_list_of_rules", body(format!("<style>{}.a{{{}}}</style><rect class=\"a5\" width=\"9\" height=\"9\"/>", many(100_000, &|i| format!(".a{i},")), many(20_000, &|i| format!("fill:#{i:06x};"))))),
        ("stops", body(format!("<linearGradient id=\"g\">{}</linearGradient><rect width=\"400\" height=\"300\" fill=\"url(#g)\"/>", "<stop offset=\".5\" stop-color=\"red\"/>".repeat(300_000)))),
        ("stops_used_often", body(format!("<linearGradient id=\"g\">{}</linearGradient>{}", many(20_000, &|i| format!("<stop offset=\"{}\" stop-color=\"red\"/>", i as f64 / 2e4)), "<rect width=\"8\" height=\"6\" fill=\"url(#g)\"/>".repeat(20_000)))),
        ("a_pattern_used_often", body(format!("<pattern id=\"g\" width=\"1\" height=\"1\">{}</pattern>{}", RECT.repeat(5000), "<rect width=\"8\" height=\"6\" fill=\"url(#g)\"/>".repeat(10_000)))),
        ("a_filter_used_often", body(format!("<filter id=\"f\">{}</filter>{}", "<feOffset dx=\"1\"/>".repeat(20_000), "<rect width=\"8\" height=\"6\" filter=\"url(#f)\"/>".repeat(20_000)))),
        ("a_style", body(format!("<rect width=\"9\" height=\"9\" style=\"{}\"/>", "fill:red;".repeat(300_000)))),
        ("entities", format!("<!DOCTYPE svg [{}]>{head}<desc>{}</desc>{RECT}</svg>", many(20_000, &|i| format!("<!ENTITY e{i} \"x\">")), "&e19999;".repeat(200_000)).into_bytes()),
        ("name_spaces", body(format!("<g{}/>{RECT}", many(100_000, &|i| format!(" xmlns:a{i}=\"u{i}\""))))),
        ("name_spaces_handed_on", body(format!("<g{}>{}</g>", many(60_000, &|i| format!(" xmlns:a{i}=\"u\"")), RECT.repeat(60_000)))),
        ("attributes", body(format!("<g{}/>", many(60_000, &|i| format!(" a{i:05}=\"1\""))).repeat(10))),
        ("letters_no_font_has", body(many(3000, &|i| format!("<text y=\"50\">{}</text>", char::from_u32(0xF0000 + i as u32).unwrap())))),
        ("fonts_nobody_has", body(format!("<g font-family=\"{}\">{}</g>", many(20_000, &|i| format!("nofont{i},")), many(3000, &|i| format!("<text y=\"50\" font-size=\"{}\">a</text>", i % 90 + 9))))),
        ("dashes_handed_on", body(format!("<g stroke=\"red\" stroke-dasharray=\"{}\">{}</g>", "1 2 ".repeat(400_000), "<path d=\"M0 0H8\"/>".repeat(50_000)))),
        ("places_of_letters", body(format!("<text y=\"50\" x=\"{}\">{}</text>", "1 ".repeat(1_000_000), "<tspan>a</tspan>".repeat(5000)))),
    ];
    let job = job::Job::of_this_process();
    for (name, data) in files {
        let before = job::committed();
        job.set(Some(before + (3 << 29)));
        let (got, took) = tried(name, &data, 4);
        job.set(None);
        let said = match &got {
            Ok(_) => "drawn",
            Err(e) => {
                assert!(matches!(e.kind, ErrorKind::TooBig | ErrorKind::Memory | ErrorKind::Damaged), "{name}: {e:?}");
                &e.reason
            }
        };
        println!("{name}: {} KB, {} ms, {said}", data.len() >> 10, took.as_millis());
        assert!(took < Duration::from_secs(10), "{name}: {took:?}");
    }
    println!("child ok");
}

/// 120 tiles of 2 megapixels each (1 GB) and 20 pictures of 16 megapixels inside: no
/// more is kept than a drawing may, and that much is said (`Fill::holds`).
#[test]
fn many_tiles_and_pictures_in_little_memory() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    child("many_tiles_and_pictures_child");
}

#[test]
#[ignore = "run by many_tiles_and_pictures_in_little_memory, in a process of its own"]
fn many_tiles_and_pictures_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let dir = folder("tiles");
    let tiles: String = (0..120)
        .map(|i| {
            let tile = format!("<pattern id=\"p{i}\" width=\"350\" height=\"250\" patternUnits=\"userSpaceOnUse\"><rect width=\"{}\" height=\"50\" fill=\"red\"/></pattern>", i + 1);
            format!("{tile}<rect width=\"400\" height=\"300\" fill=\"url(#p{i})\" fill-opacity=\".1\"/>")
        })
        .collect();
    // A PNG of one colour, each a little different so that none is taken for another.
    let picture = |i: u8| {
        let (w, h) = (4000u32, 4000u32);
        let rgba = [i, 90, 200, 255].repeat((w * h) as usize);
        let mut png = Vec::new();
        dfv_core::api::png_write_rich(&mut png, dfv_core::api::PngPixels::Rgba8(&rgba), w as usize * 4, w, h, None, 96.0, 1, 0, 6, 64, 1, &AtomicI32::new(0)).unwrap();
        format!("<image x=\"{}\" width=\"40\" height=\"300\" xlink:href=\"data:image/png;base64,{}\"/>", i, base64(&png))
    };
    let pictures: String = (0..20).map(picture).collect();
    let how = How { size: Some((1920, 1440)), ..How::default() };
    for (name, text) in [("tiles", tiles), ("pictures", pictures)] {
        let file = written(&dir, &(name, drawings::svg(400, 300, &text).into_bytes()));
        drop(text);
        let before = job::committed();
        let begun = Instant::now();
        // (Of 4 GB an eighth is kept.)
        let got = load(Store::open_how(&file, Budget { ram: 4 << 30, ..PLENTY }, how).unwrap()).unwrap();
        let took = begun.elapsed();
        assert_eq!((got.0, got.1), (1920, 1440));
        let most = (job::peak() - before) >> 20;
        println!("{name}: {} ms, {most} MB at the most", took.as_millis());
        assert!(most < 700, "{name}: {most} MB");
    }
    std::fs::remove_dir_all(dir).unwrap();
    println!("child ok");
}

/// With less and less memory in the PC a drawing is whole or refused in words;
/// the program goes on. (Its steps take what `Room::now` promised, by what the
/// system says is free: on Linux that knows nothing of a limit on addresses.)
#[test]
#[cfg_attr(not(windows), ignore = "no limit there is like a full PC")]
fn little_memory_ends_in_words() {
    child("little_memory_child");
}

#[test]
#[ignore = "run by little_memory_ends_in_words, in a process of its own"]
fn little_memory_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let dir = folder("little");
    // A small text that asks for much: 60,000 markers, each a group with a
    // clip path; and one that is laid out in one go.
    let marked = format!(
        "<marker id=\"m\" markerWidth=\"4\" markerHeight=\"4\"><path d=\"M0 0L4 4 0 4z\"/></marker><path marker-mid=\"url(#m)\" d=\"M0 0{}\"/>",
        "L1 1 200 200".repeat(30_000)
    );
    let words = format!("<text y=\"50\" font-size=\"9\">{}</text>", "The quick brown fox ".repeat(1000));
    let files = [
        ("icon", drawings::icon()),
        ("chart", drawings::chart()),
        ("map", drawings::map(1.0)),
        ("filters", drawings::filters()),
        ("elements", drawings::svg(400, 300, &"<rect width=\"9\" height=\"9\"/>".repeat(100_000)).into_bytes()),
        ("markers", drawings::svg(400, 300, &marked).into_bytes()),
        ("words", drawings::svg(400, 300, &words).into_bytes()),
    ]
    .map(|d| written(&dir, &d));
    dfv_engine::sys::guard();
    let job = job::Job::of_this_process();
    let size = |i: usize| How { size: Some(if i == 0 { (2000, 2000) } else { (1600, 1200) }), ..How::default() };
    for (i, file) in files.iter().enumerate() {
        let whole = load(Store::open_how(file, PLENTY, size(i)).unwrap()).unwrap();
        let (mut drawn, mut refused) = (0, 0);
        for mb in [1u64, 2, 4, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384] {
            job.set(Some(job::committed() + (mb << 20)));
            let got = Store::open_how(file, PLENTY, size(i)).and_then(loaded);
            job.set(None);
            match got {
                Ok(mut got) => {
                    assert!(got.rows() == whole.2, "{} with {mb} MB", file.display());
                    drawn += 1;
                }
                Err(e) => {
                    assert_eq!(e.kind, ErrorKind::Memory, "{} with {mb} MB: {e:?}", file.display());
                    refused += 1;
                }
            }
        }
        println!("{}: {drawn} drawn, {refused} refused", file.display());
        assert!(drawn > 0 && refused > 0);

        // A part of one on the screen: it, or words, and the picture stays.
        let store = shown(file, (1180.0, 760.0), PLENTY).unwrap();
        let h = store.header();
        let (scale, by) = h.sizeless.as_ref().map(|s| (s.scale * 5.0, s.by.clone())).unwrap();
        let (w, h_) = size_at((h.width, h.height), scale);
        let part = [w / 4, h_ / 4, (w / 4 + 1770).min(w), (h_ / 4 + 1140).min(h_)];
        let whole = by.draw(scale, part, PLENTY, &AtomicI32::new(0)).unwrap();
        let (mut drawn, mut refused) = (0, 0);
        for mb in [1u64, 4, 8, 16, 32, 64, 128, 256, 512, 1024] {
            // (What it is told is what there is.)
            job.set(Some(job::committed() + (mb << 20)));
            let got = by.draw(scale, part, Budget { ram: mb << 20, workers: 2 }, &AtomicI32::new(0));
            job.set(None);
            match got {
                Ok(got) => {
                    assert!(got == whole, "{} with {mb} MB", file.display());
                    drawn += 1;
                }
                Err(e) => {
                    assert_eq!(e.kind, ErrorKind::Memory, "{} with {mb} MB: {e:?}", file.display());
                    refused += 1;
                }
            }
        }
        println!("{}: a part: {drawn} drawn, {refused} refused", file.display());
        assert!(drawn > 0 && refused > 0);
    }
    std::fs::remove_dir_all(dir).unwrap();
    println!("child ok");
}

#[test]
fn the_size_asked_for() {
    let dir = folder("sizes");
    let size = |name: &'static str, text: String, how: How| {
        let file = written(&dir, &(name, text.into_bytes()));
        let store = Store::open_how(&file, PLENTY, how).unwrap();
        (store.header().width, store.header().height)
    };
    let plain = How::default();
    let icon = || String::from_utf8(drawings::icon()).unwrap();
    assert_eq!(size("icon", icon(), plain), (24, 24));
    assert_eq!(size("icon", icon(), How { size: Some((640, 481)), ..plain }), (640, 481));
    let head = "<svg xmlns=\"http://www.w3.org/2000/svg\"";
    let body = "><rect width=\"30\" height=\"20\"/></svg>";
    for (name, attributes, wants) in [
        ("box_alone", " viewBox=\"5 5 300 200\"", (300, 200)),
        ("percent_of_the_box", " width=\"50%\" height=\"200%\" viewBox=\"0 0 300 200\"", (150, 400)),
        ("one_side", " width=\"600\" viewBox=\"0 0 300 200\"", (600, 400)),
        ("nothing", "", (30, 20)),
        ("inches", " width=\"2in\" height=\"25.4mm\"", (192, 96)),
        ("part_of_a_pixel", " width=\"20.2\" height=\"10\"", (21, 10)),
        ("far_too_large", " width=\"80000\" height=\"40000\"", (8192, 4096)),
        ("sign", " width=\"9000\" height=\"4500\"", (9000, 4500)),
    ] {
        assert_eq!(size(name, format!("{head}{attributes}{body}"), plain), wants, "{name}");
    }
    let file = written(&dir, &("icon", drawings::icon()));
    let page = drawings::svg(794, 1123, "<rect width=\"9\" height=\"9\"/>");
    assert_eq!(size("page", page, plain), (794, 1123));
    let e = Store::open_how(&file, PLENTY, How { size: Some((40_000, 9)), ..plain }).err().unwrap();
    assert_eq!(e.kind, ErrorKind::TooBig);
    assert!(e.reason.contains("32,767"), "{}", e.reason);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A part saved larger is drawn at that size, not made larger from the pixels
/// of the whole.
#[test]
fn a_part_at_another_size() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("part");
    for drawing in [("chart", drawings::chart()), ("filters", drawings::filters())] {
        let file = written(&dir, &drawing);
        let own = Store::open_to_save(&file, PLENTY, How::default()).unwrap();
        let (w, h) = (own.header().width, own.header().height);
        let whole = ours(&file, Some((w * 8, h * 8)), 2).unwrap();
        // 50 x 40 pixels of it, eight times as big.
        let (left, top) = (w / 4, h / 4);
        let middle = [left as f64 + 25.0, top as f64 + 20.0, 50.0, 40.0];
        let (how, in_it) = sizeless::to_save(own.header(), middle, 0.0, (400, 320)).unwrap();
        assert_eq!(in_it, None);
        let part = load(Store::open_to_save(&file, PLENTY, how).unwrap()).unwrap();
        assert_eq!((part.0, part.1), (400, 320));
        let row = whole.0 as usize * 3;
        let there: Vec<u8> = (0..320).flat_map(|y| {
            let at = (top as usize * 8 + y) * row + left as usize * 24;
            whole.2[at..at + 1200].iter().copied()
        }).collect();
        let (count, most) = apart(&part.2, &there);
        println!("{}: {count} of {} samples differ, by {most} at most", drawing.0, there.len());
        // (A filter works on another cut of its layer, and what is far from
        // the drawing's corner is rounded a little differently.)
        assert!(most <= 2 || count * 50 < there.len(), "{}: {count} of {}, by {most}", drawing.0, there.len());

        // Turned, or beyond the edges: the whole at that scale, and the box in it.
        let (how, in_it) = sizeless::to_save(own.header(), middle, 30.0, (400, 320)).unwrap();
        assert_eq!((how.size, how.part), (Some((w * 8, h * 8)), None));
        assert_eq!(in_it, Some(middle.map(|side| side * 8.0)));
        assert!(sizeless::to_save(own.header(), [0.0, 0.0, 50.0, 40.0], 0.0, (400, 320)).unwrap().1.is_some());
        // Not one that would take more memory than any drawing asks for.
        let (how, _) = sizeless::to_save(own.header(), [9.0, 9.0, 0.5, 0.5], 9.0, (30_000, 30_000)).unwrap();
        let (w, h) = how.size.unwrap();
        assert!(w as u64 * h as u64 <= 100_200_000 && w.max(h) <= 32_767, "{w} x {h}");
        assert_eq!(sizeless::to_save(own.header(), middle, 9.0, (20, 16)), None);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Pictures named by a file or an address are left out, and nobody looks for
/// them.
#[test]
fn nothing_outside_the_file_is_looked_at() {
    let dir = folder("outside");
    let png = dir.join("beside.png");
    std::fs::write(&png, &pictures().png).unwrap();
    let href = |to: &str| drawings::svg(60, 40, &format!("<image width=\"60\" height=\"40\" xlink:href=\"{to}\"/>")).into_bytes();
    for to in ["beside.png", &png.to_string_lossy(), &format!("file:///{}", png.to_string_lossy().replace('\\', "/")), "https://localhost:1/x.png", "\\\\localhost\\none\\x.png"] {
        let (_, _, rgb) = ours(&written(&dir, &("names", href(to))), None, 1).unwrap();
        assert!(rgb.iter().all(|&b| b == 255), "{to}");
    }
    let data = format!("data:image/png;base64,{}", base64(&pictures().png));
    let (_, _, rgb) = ours(&written(&dir, &("holds", href(&data))), None, 1).unwrap();
    assert!(rgb.iter().any(|&b| b != 255));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A cancel ends the load soon, whatever is being drawn.
#[test]
fn a_cancel_is_heard() {
    let dir = folder("cancel");
    let wild: String = (0..200_000u64).map(|i| format!("L{} {}", i * 7919 % 400, i * 104_729 % 300)).collect();
    let blurred = |times| {
        let rect = "<rect width=\"399\" height=\"299\" fill=\"#123\" fill-opacity=\".1\" filter=\"url(#f)\"/>";
        drawings::svg(400, 300, &format!("<filter id=\"f\"><feGaussianBlur stdDeviation=\"20\"/></filter>{}", rect.repeat(times))).into_bytes()
    };
    let blurred_by = |steps| {
        let steps = "<feGaussianBlur stdDeviation=\"9\"/>".repeat(steps);
        drawings::svg(400, 300, &format!("<filter id=\"f\">{steps}</filter><rect width=\"399\" height=\"299\" filter=\"url(#f)\"/>")).into_bytes()
    };
    let slow: Vec<Drawing> = vec![
        ("map", drawings::map(1.0)),
        ("one_path", drawings::svg(400, 300, &format!("<path fill-rule=\"evenodd\" d=\"M0 0 {wild}z\"/>")).into_bytes()),
        ("filters", blurred(500)),
        ("steps", blurred_by(2000)),
    ];
    let how = How { size: Some((4000, 3000)), ..How::default() };
    // One step of a filter can't be cut: the cancel is heard when it is made,
    // however long that takes on this machine now.
    let one = written(&dir, &("one", blurred(1)));
    let begun = Instant::now();
    ours(&one, how.size, 1).unwrap();
    let filter = begun.elapsed() * 3;
    println!("one filter: {:?}", filter / 3);
    for drawing in &slow {
        let soon = Duration::from_millis(400).max(if ["filters", "steps"].contains(&drawing.0) { filter } else { Duration::ZERO });
        let file = written(&dir, drawing);
        for workers in [1, 4] {
            let store = Arc::new(Store::open_how(&file, Budget { workers, ..PLENTY }, how).unwrap());
            let frame = store.frame().unwrap();
            let stopper = store.clone();
            let stop = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(60));
                stopper.status().cancel();
                Instant::now()
            });
            let got = store.load(&frame);
            let ended = Instant::now();
            let late = ended.saturating_duration_since(stop.join().unwrap());
            println!("{} on {workers}: {} ms after the cancel, {:?}", drawing.0, late.as_millis(), got.is_ok());
            if let Err(e) = got {
                assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
                assert!(late < soon, "{}: {late:?}", drawing.0);
            }
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The same rows may be asked for again (a save goes through a picture more
/// than once), and are the same.
#[test]
fn a_picture_is_saved_as_it_is_shown() {
    let dir = folder("saved");
    let file = written(&dir, &("filters", drawings::filters()));
    let how = How { size: Some((900, 700)), ..How::default() };
    let (w, h, shown) = ours(&file, how.size, 3).unwrap();
    let store = Arc::new(Store::open_to_save(&file, PLENTY, how).unwrap());
    let out = dir.join("out.png");
    export::save(&store, &Request::new(export::formats::format_for_path(Path::new("x.png")).unwrap()), &out, &AtomicI32::new(0)).unwrap();
    let saved = load(Store::open(&out, PLENTY).unwrap()).unwrap();
    assert_eq!((saved.0, saved.1), (w, h));
    assert_eq!(apart(&saved.2, &shown), (0, 0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// `file` opened to fill a room of `w` x `h` pixels.
fn shown(file: &Path, (w, h): (f64, f64), budget: Budget) -> Result<Arc<Store>, Error> {
    Store::open_shown(file, budget, How::default(), Arc::new(move || (w, h))).map(Arc::new)
}

/// resvg's own drawing of columns and rows `x0..x1`, `y0..y1` of a drawing made
/// `scale` times as big (to whole pixels), on white.
fn theirs_at(data: &[u8], scale: f64, part: [u32; 4]) -> Vec<u8> {
    theirs_at_within(data, scale, part, 0)
}

/// The same on a canvas with `around` more pixels on each side.
fn theirs_at_within(data: &[u8], scale: f64, [x0, y0, x1, y1]: [u32; 4], around: u32) -> Vec<u8> {
    let fonts = fonts::System::default();
    let resolvers = usvg::Resolvers { font: &fonts, ..usvg::Resolvers::default() };
    let tree = usvg::Tree::from_data(data, &svg::options(), &resolvers).unwrap();
    let mut pixmap = tiny_skia::Pixmap::new(x1 - x0 + 2 * around, y1 - y0 + 2 * around).unwrap();
    let own = (tree.size().width(), tree.size().height());
    let (w, h) = size_at((own.0 as u32, own.1 as u32), scale);
    let ts = tiny_skia::Transform::from_row(w as f32 / own.0, 0.0, 0.0, h as f32 / own.1, around as f32 - x0 as f32, around as f32 - y0 as f32);
    resvg::render(&tree, ts, &mut pixmap.as_mut());
    on_white(pixmap.data())
}

/// On the screen: as large as its room, its numbers those of its own size; and any
/// part of it at any scale is resvg's drawing of that (F19).
#[test]
fn shown_as_large_as_its_room() {
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("shown");
    let none = AtomicI32::new(0);
    let room = (1180.0, 760.0);
    for (name, data) in [("icon", drawings::icon()), ("chart", drawings::chart()), ("map", drawings::map(0.1)), ("filters", drawings::filters())] {
        let file = written(&dir, &(name, data.clone()));
        let own = Store::open_how(&file, PLENTY, How::default()).unwrap();
        let store = shown(&file, room, PLENTY).unwrap();
        let h = store.header().clone();
        let size = (h.width, h.height);
        assert_eq!(size, (own.header().width, own.header().height), "{name}");
        assert_eq!((&h.how[..], h.top, h.deepest), ("SVG via resvg", 0, 0));
        let held = h.sizeless.as_ref().unwrap();
        assert_eq!(held.scale, (room.0 / size.0 as f64).min(room.1 / size.1 as f64), "{name}");
        let (fw, fh) = h.held_size();
        assert!(fw == room.0 as u32 || fh == room.1 as u32, "{name}: {fw} x {fh}");
        let frame = store.frame().unwrap();
        store.load(&frame).unwrap();
        assert_eq!((frame.width(), frame.height()), (fw, fh));
        let mut frame = frame;
        let as_theirs = |here: &[u8], scale: f64, part: [u32; 4]| {
            let there = theirs_at(&data, scale, part);
            let wide = || cut_out(&theirs_at_within(&data, scale, part, AROUND), part[2] - part[0]);
            assert!(here == there || truer(here, &there, &wide()), "{name} at {scale}: {:?}", apart(here, &there));
        };
        as_theirs(frame.rows(), held.scale, [0, 0, fw, fh]);
        // All of it as a part is the same.
        let all = held.by.draw(held.scale, [0, 0, fw, fh], PLENTY, &none).unwrap();
        assert!(all == frame.rows(), "{name}");
        for scale in [1.0, 8.0, 0.4, held.scale * 3.7] {
            let (w, h_) = size_at(size, scale);
            let (x0, y0) = (w / 3, h_ / 3);
            let part = [x0, y0, w.min(x0 + 500), h_.min(y0 + 400)];
            let here = held.by.draw(scale, part, PLENTY, &none).unwrap();
            as_theirs(&here, scale, part);
        }
    }
    // One that covers its page does so at any size: nothing shows through its edges.
    let file = written(&dir, &("full", drawings::svg(90, 60, "<rect width=\"90\" height=\"60\" fill=\"#123\"/>").into_bytes()));
    for room in [(500.0, 500.0), (901.0, 333.0), (77.7, 1000.0)] {
        let store = shown(&file, room, PLENTY).unwrap();
        let mut frame = store.frame().unwrap();
        store.load(&frame).unwrap();
        assert!(frame.rows().chunks_exact(3).all(|p| p == [0x11, 0x22, 0x33]), "{room:?}");
    }
    // No room at all, and no size to speak of.
    let file = written(&dir, &("icon", drawings::icon()));
    for room in [(-20.0, 5.0), (0.0, 0.0), (0.4, 700.0)] {
        let store = shown(&file, room, PLENTY).unwrap();
        assert_eq!(store.held_size(), (1, 1));
        store.load(&store.frame().unwrap()).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// What is saved of a drawing on the screen isn't the screen's: it is drawn at the
/// size asked for, and is resvg's drawing of that size.
#[test]
fn a_shown_drawing_is_saved_at_the_size_asked_for() {
    use dfv_engine::export::{formats, piece};
    let _text = TEXT.lock().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("shown-saved");
    let none = AtomicI32::new(0);
    let out = dir.join("out.png");
    let req = |out_size, box_| Request { out_size, box_, ..Request::new(formats::save("png").unwrap()) };
    // (Its own size has a part of a pixel.)
    let part_px = drawings::svg(794, 1123, "<circle cx=\"300\" cy=\"400\" r=\"222.2\" fill=\"#c33\"/><path d=\"M9 9L700 1000\" stroke=\"#000\"/>");
    let part_px = part_px.replacen("width=\"794\"", "width=\"793.7\"", 1).into_bytes();
    for (name, data) in [("chart", drawings::chart()), ("filters", drawings::filters()), ("page", part_px)] {
        let file = written(&dir, &(name, data.clone()));
        let store = shown(&file, (900.0, 600.0), PLENTY).unwrap();
        let (w, h) = (store.header().width, store.header().height);
        let frame = Arc::new(store.frame().unwrap());
        store.load(&*frame).unwrap();
        let wide = (4000, (h as f64 * 4000.0 / w as f64).round() as u32);
        let saved = |req: &Request| {
            let done = export::export(&store, &frame, req, &out, &none).unwrap();
            let (sw, sh, rgb) = load(Store::open(&out, PLENTY).unwrap()).unwrap();
            assert_eq!((done.width, done.height), (sw, sh));
            (sw, sh, rgb)
        };
        let all = [w as f64 / 2.0, h as f64 / 2.0, w as f64, h as f64];
        for (out_size, box_) in [(None, None), (Some((w, h)), Some(all)), (Some(wide), None), (Some(wide), Some(all))] {
            let there = theirs(&data, out_size.filter(|size| *size != (w, h)));
            let (sw, sh, rgb) = saved(&req(out_size, box_));
            assert_eq!((sw, sh), (there.width(), there.height()), "{name}");
            // (One that keeps what is clear is read back on white, a rounding off.)
            let (count, most) = apart(&rgb, &on_white(there.data()));
            assert!(most <= 1, "{name} at {out_size:?}: {count} samples by {most}");
        }
        // A crop box of its own pixels, saved eight times as large.
        let (left, top) = (w / 4, h / 4);
        let middle = [left as f64 + 25.0, top as f64 + 20.0, 50.0, 40.0];
        let (sw, sh, rgb) = saved(&req(Some((400, 320)), Some(middle)));
        assert_eq!((sw, sh), (400, 320));
        if name != "page" {
            let there = theirs_at(&data, 8.0, [left * 8, top * 8, left * 8 + 400, top * 8 + 320]);
            assert!(apart(&rgb, &there).1 <= 1, "{name}: the crop");
        }
        // A look at a piece of that export has the same pixels.
        let looked = piece::save(&store, &frame, &req(Some((400, 320)), Some(middle)), Some((40, 30, 100, 90)), false, &out, &none).unwrap();
        let before = looked.before(&frame);
        let same = (0..90).all(|y| before.data[y * before.stride..][..300].iter().zip(&rgb[((y + 30) * 400 + 40) * 3..]).all(|(a, b)| a.abs_diff(*b) <= 1));
        assert!((before.w, before.h) == (100, 90) && same, "{name}: the look");
        // And when the file has become another one, it isn't saved for this one.
        std::fs::write(&file, drawings::svg(9, 9, "")).unwrap();
        assert!(export::export(&store, &frame, &req(None, None), &out, &none).is_err());
    }
    std::fs::remove_dir_all(dir).unwrap();
}
