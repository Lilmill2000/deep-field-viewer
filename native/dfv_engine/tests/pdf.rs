//! PDF pages (P6-F18): the files of `fixtures/make_pdf.py`, and what the program's
//! own writer makes; pages that are one photo give its own pixels, all others are
//! drawn at any size and in parts; damaged files, files made to do harm, and what a
//! cancel does. What a page looks like beside pdfium's: `fixtures/check_pages.py`.

mod common;
#[path = "common/drawings.rs"]
#[allow(dead_code)]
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
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use dfv_engine::budget::Budget;
use dfv_engine::error::{Error, ErrorKind};
use dfv_engine::export::extra::pdf::Document;
use dfv_engine::export::extra::{Page, Pixels};
use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, formats, Refusal, Request};
use dfv_engine::how::How;
use dfv_engine::sizeless::size_at;
use dfv_engine::sniff::Kind;
use dfv_engine::store::{Header, Store};
use drawings::Chance;

/// As `dfv_app` has it (main.rs): what is small and refused is answered from what is held
/// back. (On Windows on Arm the C libraries take from the same heap as Rust, and empty it;
/// GitHub, 2026-12-29: 288 and 600 bytes were refused, which ended the child. Linux and
/// macOS: `job`.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const PLENTY: Budget = Budget { ram: 16 << 30, workers: 4 };
const NONE: AtomicI32 = AtomicI32::new(0);

/// Tests whose time counts have the process for themselves.
static ALONE: RwLock<()> = RwLock::new(());

fn made(name: &str) -> PathBuf {
    let file = common::fixture::dir().join("pdf").join(name);
    assert!(file.exists(), "{}: run fixtures/make.py", file.display());
    file
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv_pdf_{}_{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

type Got = (Header, Vec<u8>, Option<String>);

fn load(store: Store) -> Result<Got, Error> {
    let mut frame = store.frame()?;
    store.load(&frame)?;
    assert_eq!((frame.width(), frame.height()), store.held_size());
    Ok((store.header().clone(), frame.rows().to_vec(), store.status().warning()))
}

fn page_of(file: &Path, page: u32) -> Result<Got, Error> {
    load(Store::open_how(file, PLENTY, How { page, ..How::default() })?)
}

fn open(file: &Path) -> Got {
    page_of(file, 0).unwrap_or_else(|e| panic!("{}: {e:?}", file.display()))
}

/// Width, height and RGB as `make_pdf.py` keeps them.
fn pixels_of(name: &str) -> (u32, u32, Vec<u8>) {
    let data = std::fs::read(made(name)).unwrap();
    let side = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    (side(0), side(4), data[8..].to_vec())
}

/// How many bytes differ, and by how much at the most.
fn apart(a: &[u8], b: &[u8]) -> (usize, u8) {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(a, b)| a != b).fold((0, 0), |(n, most), (a, b)| (n + 1, most.max(a.abs_diff(*b))))
}

// -- pages that are one photo ------------------------------------------------

#[test]
fn a_page_that_is_one_photo_gives_its_pixels() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    for name in ["one_flate", "one_grey", "one_grey_inverted", "one_table", "one_turned0", "one_turned90", "one_turned180", "one_turned270"] {
        let (h, rgb, warning) = open(&made(&format!("{name}.pdf")));
        let (w, h_, want) = pixels_of(&format!("{name}.pdf.rgb"));
        assert_eq!((h.kind, h.width, h.height, h.drawn, h.pages), (Kind::Pdf, w, h_, false, 1), "{name}: {}", h.how);
        assert_eq!((h.ppi, h.sizeless.is_some(), warning), (Some(72.0), false, None), "{name}");
        assert_eq!(apart(&rgb, &want), (0, 0), "{name}");
    }
    // Black on white, as fax machines and scanners pack it.
    let bits = std::fs::read(made("scan.bits")).unwrap();
    let side = |at: usize| u32::from_le_bytes(bits[at..at + 4].try_into().unwrap()) as usize;
    let (w, h) = (side(0), side(4));
    let row = w.div_ceil(8);
    for name in ["scan_ccitt.pdf", "scan_jbig2.pdf"] {
        let (header, rgb, warning) = open(&made(name));
        assert_eq!((header.width as usize, header.height as usize, header.ppi, header.drawn, warning), (w, h, Some(200.0), false, None), "{name}");
        let black = |x: usize, y: usize| bits[8 + y * row + x / 8] >> (7 - x % 8) & 1 == 1;
        let right = rgb.chunks_exact(3).enumerate().all(|(i, p)| p == if black(i % w, i / w) { [0; 3] } else { [255; 3] });
        assert!(right, "{name}");
    }
    // A JPEG is read by the readers of JPEG files, and is what they make of it.
    let (header, rgb, _) = open(&made("scan_jpeg.pdf"));
    let (alone, want, _) = open(&made("scan_jpeg.jpg"));
    assert_eq!((header.width, header.height, header.ppi), (alone.width, alone.height, Some(200.0)));
    assert!(rgb == want && header.how.contains("JPEG"), "{}", header.how);
}

#[test]
fn a_page_with_more_than_a_photo_is_drawn() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    for name in ["not_one_border", "not_one_text", "not_one_skewed"] {
        let (h, ..) = open(&made(&format!("{name}.pdf")));
        assert!(h.drawn && h.how == "PDF via hayro", "{name}: {}", h.how);
        assert!(h.ppi.unwrap() >= 72.0, "{name}: {:?}", h.ppi);
    }
}

/// `w` x `h` pixels: soft changes with grain, and a corner of another colour.
fn picture(w: u32, h: u32) -> Vec<u8> {
    let mut chance = Chance(w as u64 * 65537 + h as u64);
    let px = |i: u32, grain: u8| {
        let (x, y) = (i % w, i / w);
        if x < w / 4 && y < h / 4 { [220, 30, 30] } else { [x / 3, y / 2, (x + y) / 5].map(|c| c as u8 & 0xFC | grain & 3) }
    };
    (0..w * h).flat_map(|i| px(i, chance.next() as u8)).collect()
}

/// Every PDF that this program writes gives back what it was made of.
#[test]
fn what_is_written_comes_back() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("written");
    let sizes = [(1, 1), (2, 3), (333, 211), (1, 999), (999, 1), (2001, 1503), (32_767, 9), (9, 32_767)];
    let ppi = [96.0, 300.0, 72.0, 254.0, 300.0, 299.0, 72.0, 100.0];
    let pictures: Vec<Vec<u8>> = sizes.iter().map(|&(w, h)| picture(w, h)).collect();
    let mut out = std::io::Cursor::new(Vec::new());
    let mut document = Document::begin(&mut out).unwrap();
    let mut jpegs = Vec::new();
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let view = || View { data: &pictures[i], stride: w as usize * 3, w, h };
        document.page(&Page { lossless: true, ppi: ppi[i], threads: 2, ..Page::new(Pixels::Plain(view())) }).unwrap();
        let file = dir.join(format!("{i}.jpg"));
        export::jpeg::write(&file, &view(), 80, (1, 1), None, ppi[i], 2, &NONE).unwrap();
        document.jpeg(&std::fs::read(&file).unwrap(), ppi[i]).unwrap();
        jpegs.push(file);
    }
    document.finish().unwrap();
    let file = dir.join("all.pdf");
    std::fs::write(&file, out.into_inner()).unwrap();
    for (i, &(w, h)) in sizes.iter().enumerate() {
        for (page, want) in [(2 * i, pictures[i].clone()), (2 * i + 1, open(&jpegs[i]).1)] {
            let (header, rgb, warning) = page_of(&file, page as u32).unwrap();
            assert_eq!((header.pages, header.drawn, header.width, header.height), (16, false, w, h), "page {page}: {}", header.how);
            assert_eq!((header.ppi, warning), (Some(ppi[i]), None), "page {page}, {w} x {h}");
            assert_eq!(apart(&rgb, &want), (0, 0), "page {page}, {w} x {h}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Files of all sorts, saved as a PDF and opened: the pixels, colours and size that
/// a PNG of the same has. A JPEG goes in as it is, in each of the eight ways it may
/// be turned.
#[test]
fn what_is_saved_as_a_pdf_opens() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("saved_as");
    let saved = |from: &Path, key: &str| {
        let out = dir.join(format!("o.{key}"));
        let store = Arc::new(Store::open_to_save(from, PLENTY, How::default()).unwrap());
        let req = Request { lossless: true, ppi: Some(137.0), threads: 4, ..Request::new(formats::save(key).unwrap()) };
        export::save(&store, &req, &out, &NONE).unwrap();
        open(&out)
    };
    let jpeg = std::fs::read(made("scan_jpeg.jpg")).unwrap();
    let turned = |turn: u8| {
        let exif = [&b"\xFF\xE1\0\x22Exif\0\0MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0"[..], &[turn, 0, 0, 0, 0, 0, 0]].concat();
        [&jpeg[..2], &exif, &jpeg[2..]].concat()
    };
    let mut files: Vec<(String, bool)> = Vec::new();
    for turn in 1..=8 {
        let file = dir.join(format!("t{turn}.jpg"));
        std::fs::write(&file, turned(turn)).unwrap();
        files.push((file.to_string_lossy().into_owned(), true));
    }
    for name in ["jpeg_grey.jpg", "jpeg_cmyk_adobe.jpg", "png_rgb8.png", "png_grey8.png", "tiff_rgb8.tif", "webp_lossy.webp"] {
        let file = common::fixture::dir().join(name);
        if file.exists() {
            files.push((file.to_string_lossy().into_owned(), name.ends_with(".jpg")));
        }
    }
    for (file, is_jpeg) in &files {
        let file = Path::new(file);
        let (h, rgb, warning) = saved(file, "pdf");
        let png = if *is_jpeg { open(file) } else { saved(file, "png") };
        println!("{}: {}", file.display(), h.how);
        assert_eq!((h.width, h.height, h.ppi, h.drawn, warning), (png.0.width, png.0.height, Some(137.0), false, None), "{}", file.display());
        assert_eq!(apart(&rgb, &png.1), (0, 0), "{}: {}", file.display(), h.how);
        assert_eq!(h.icc, png.0.icc, "{}", file.display());
    }
    assert!(files.len() > 8);
    std::fs::remove_dir_all(dir).unwrap();
}

// -- more than a photo -------------------------------------------------------

const PHOTO: &[u8] = b"q 600 0 0 800 0 0 cm /I Do Q ";

fn image(said: &str, data: &[u8]) -> Vec<u8> {
    stream(&format!("/Type /XObject /Subtype /Image {said}"), data)
}

/// 300 x 400 pixels as they are.
fn raw_photo() -> Vec<u8> {
    image("/Width 300 /Height 400 /ColorSpace /DeviceRGB /BitsPerComponent 8", &picture(300, 400))
}

fn opened(dir: &Path, data: &[u8]) -> Got {
    let file = dir.join("a.pdf");
    std::fs::write(&file, data).unwrap();
    open(&file)
}

/// `data` with the first `from` in it as `to`.
fn with(data: Vec<u8>, from: &str, to: &str) -> Vec<u8> {
    let at = data.windows(from.len()).position(|w| w == from.as_bytes()).unwrap();
    [&data[..at], to.as_bytes(), &data[at + from.len()..]].concat()
}

/// Whatever lies on a photo, around it, or changes it: the page is drawn. Also when it
/// is the last thing on the page, after which hayro doesn't ask whether to stop.
#[test]
fn what_is_on_a_photo_is_seen() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("on_it");
    let small = image("/Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8", &[255, 0, 0]);
    let form = stream("/Type /XObject /Subtype /Form /BBox [0 0 600 800] /Resources << >>", b"1 0 0 rg 90 90 90 90 re f");
    let tile = stream("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 9 9] /XStep 9 /YStep 9 /Resources << >>", b"1 0 0 rg 0 0 5 5 re f");
    let mask = image("/Width 8 /Height 1 /ImageMask true /BitsPerComponent 1", &[0x0F]);
    let more = [raw_photo(), small, form, tile, mask];
    let resources = "/XObject << /I 5 0 R /S 6 0 R /O 7 0 R /M 9 0 R >> /Pattern << /P 8 0 R >> /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> \
        /ExtGState << /T << /TR << /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >> >> >>";
    let page = |content: &[u8]| page_with(content, resources, &more);
    let on = |last: &str| page(&[PHOTO, last.as_bytes()].concat());
    let before = |first: &str| page(&[first.as_bytes(), PHOTO].concat());
    let clip = |path: &str| page(&[format!("{path} W* n ").as_bytes(), PHOTO].concat());
    let framed = |first: &str| page(&[first.as_bytes(), b"q 597 0 0 797 1.5 1.5 cm /I Do Q"].concat());
    for (name, data) in [
        ("nothing", on("")),
        ("white under it", framed("1 g 0 0 600 800 re f ")),
        ("black that it covers", before("0 g 0 0 600 800 re f ")),
        ("a clip of the page", clip("0 0 600 800 re")),
        ("a clip around it", clip("-5 -5 m 610 -5 l 610 810 l -5 810 l -5 -5 l h")),
    ] {
        let (h, rgb, _) = opened(&dir, &data);
        assert!(!h.drawn && !h.beside && rgb == picture(300, 400), "{name}: {}", h.how);
    }
    let several = with(page(PHOTO), "/Contents 4 0 R", "/Contents [4 0 R 10 0 R]");
    let several = {
        // (The table no longer fits: hayro finds the objects by itself.)
        let at = several.windows(5).rposition(|w| w == b"xref\n" ).unwrap();
        let at = several[..at].windows(4).rposition(|w| w == b"xref").unwrap_or(at);
        [&several[..at], b"10 0 obj\n", &stream("", b"1 0 0 rg 90 90 90 90 re f")[..], b"\nendobj\n", &several[at..]].concat()
    };
    let noted = with(page(PHOTO), "/Contents", "/Annots [<< /Type /Annot /Subtype /Stamp /F 4 /Rect [90 90 180 180] /AP << /N 7 0 R >> >>] /Contents");
    for (name, data) in [
        ("a shape", on("1 0 0 rg 90 90 90 90 re f")),
        ("a line", on("9 w 1 0 0 RG 0 0 m 600 800 l S")),
        ("words", on("BT /F 90 Tf 90 90 Td (OVER) Tj")),
        ("a picture", on("90 0 0 90 90 90 cm /S Do")),
        ("a picture in the page", on("90 0 0 90 90 90 cm BI /W 1 /H 1 /CS /G /BPC 8 ID 0 EI")),
        ("a form", on("/O Do")),
        ("a second stream", several),
        ("a note", noted),
        ("a frame", framed("0 g 0 0 600 800 re f ")),
        ("a clip with a hole", clip("0 0 600 800 re 200 200 50 50 re")),
        ("a clip of three corners", clip("0 0 m 600 0 l 600 800 l h")),
        ("other tones", before("/T gs ")),
        ("a mask with a pattern", page(b"/Pattern cs /P scn q 600 0 0 800 0 0 cm /M Do Q")),
    ] {
        let (h, ..) = opened(&dir, &data);
        assert!(h.drawn, "{name}: {}", h.how);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The numbers of a photo with a profile are its own, in whatever way they are packed.
#[test]
fn colours_are_turned_once() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("colours");
    let icc = open(&common::fixture::dir().join("colour_adobe.jpg")).0.icc.unwrap();
    let want = picture(300, 400);
    let photo = |said: &str, data: &[u8]| {
        let said = format!("/Width 300 /Height 400 /ColorSpace [/ICCBased 6 0 R] {said}");
        opened(&dir, &page_with(PHOTO, "/XObject << /I 5 0 R >>", &[image(&said, data), stream("/N 3", &icc)]))
    };
    let deep: Vec<u8> = want.iter().flat_map(|v| [*v, *v]).collect();
    let inverted: Vec<u8> = want.iter().map(|v| 255 - v).collect();
    for (name, said, data) in [("8 bits", "/BitsPerComponent 8", &want), ("16", "/BitsPerComponent 16", &deep), ("inverted", "/BitsPerComponent 8 /Decode [1 0 1 0 1 0]", &inverted)] {
        let (h, rgb, _) = photo(said, data);
        assert!(!h.drawn && h.icc.as_ref() == Some(&icc), "{name}: {}", h.how);
        assert_eq!(apart(&rgb, &want), (0, 0), "{name}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A JPEG of another size than the PDF says is whole and where the PDF puts it; one that
/// is packed again is a JPEG too.
#[test]
fn a_jpeg_in_a_pdf() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("jpeg");
    let jpeg = |w: u32, h: u32| {
        let file = dir.join("a.jpg");
        export::jpeg::write(&file, &View { data: &picture(w, h), stride: w as usize * 3, w, h }, 90, (1, 1), None, 72.0, 1, &NONE).unwrap();
        std::fs::read(file).unwrap()
    };
    let photo = |filter: &str, data: &[u8]| {
        let said = format!("/Width 300 /Height 400 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter {filter}");
        opened(&dir, &page_with(PHOTO, "/XObject << /I 5 0 R >>", &[image(&said, data)]))
    };
    let usual = jpeg(300, 400);
    let (h, alone, _) = photo("/DCTDecode", &usual);
    assert!(!h.drawn && h.how.contains("JPEG"), "{}", h.how);
    // (Deflate's way to say: as it is.)
    let blocks = usual.chunks(65535).flat_map(|b| [&[0][..], &(b.len() as u16).to_le_bytes(), &(!(b.len() as u16)).to_le_bytes(), b].concat());
    let packed: Vec<u8> = [0x78, 0x01].into_iter().chain(blocks).chain([1, 0, 0, 0xFF, 0xFF, 0, 0, 0, 0]).collect();
    let (h, rgb, _) = photo("[/FlateDecode /DCTDecode]", &packed);
    assert!(!h.drawn && h.how.contains("JPEG") && rgb == alone, "{}", h.how);
    for (w, h_) in [(308, 400), (316, 416), (600, 800), (280, 400)] {
        let (h, rgb, _) = photo("/DCTDecode", &jpeg(w, h_));
        assert!(h.drawn, "{w} x {h_}: {}", h.how);
        // Its corner of red is a quarter of its sides, down to its last row.
        let at = |x: f64, y: f64| {
            let i = ((y * h.height as f64) as usize * h.width as usize + (x * h.width as f64) as usize) * 3;
            rgb[i] > 180 && rgb[i + 1] < 80
        };
        for y in [0.02, 0.12, 0.23] {
            assert!(at(0.02, y) && at(0.23, y) && !at(0.28, y) && !at(0.9, y), "{w} x {h_} at {y}");
        }
        assert!(!at(0.1, 0.28), "{w} x {h_}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A photo with words that aren't seen, links or layers has its own pixels; a save over
/// the file would lose the rest, and is refused.
#[test]
fn a_scan_with_words_is_not_written_over() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("beside");
    let file = dir.join("a.pdf");
    let resources = "/XObject << /I 5 0 R >> /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>";
    let page = |content: &[u8]| page_with(&[content, PHOTO].concat(), resources, &[raw_photo()]);
    let words = page(b"BT 3 Tr /F 20 Tf 90 90 Td (what it says) Tj ET ");
    let link = with(page(b""), "/Contents", "/Annots [<< /Type /Annot /Subtype /Link /Rect [9 9 90 90] >>] /Contents");
    let layers = with(page(b""), "/Pages", "/OCProperties << /OCGs [] /D << >> >> /Pages");
    for (name, data, whole) in [("words", words, false), ("a link", link, false), ("layers", layers, false), ("nothing", page(b""), true)] {
        std::fs::write(&file, &data).unwrap();
        let store = Arc::new(Store::open_to_save(&file, PLENTY, How::default()).unwrap());
        assert!(!store.header().drawn && store.header().beside != whole, "{name}");
        let req = Request { lossless: true, ..Request::new(formats::save("pdf").unwrap()) };
        export::save(&store, &req, &dir.join("b.pdf"), &NONE).unwrap();
        assert!(open(&dir.join("b.pdf")).1 == picture(300, 400), "{name}");
        match export::save(&store, &req, &file, &NONE) {
            Ok(_) => assert!(whole && open(&file).1 == picture(300, 400), "{name}"),
            Err(Refusal::Words(e)) => assert!(!whole && e.reason.contains("another name") && std::fs::read(&file).unwrap() == data, "{name}: {e:?}"),
            other => panic!("{name}: {other:?}"),
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A file that is mapped and not read, saved over itself: the threads that hold it have
/// let go of it by then.
#[test]
fn a_large_file_over_itself() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("over");
    let file = dir.join("a.pdf");
    let (w, h) = (3000, 4000);
    let pixels = picture(w, h);
    let large = image(&format!("/Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8"), &pixels);
    let small = dir.join("a.jpg");
    export::jpeg::write(&small, &View { data: &picture(300, 400), stride: 900, w: 300, h: 400 }, 90, (1, 1), None, 72.0, 1, &NONE).unwrap();
    let jpeg = image("/Width 300 /Height 400 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode", &std::fs::read(&small).unwrap());
    let want = open(&small).1;
    for (name, more, want) in [("pixels", vec![large], pixels), ("a JPEG", vec![jpeg, stream("", &vec![b' '; 33 << 20])], want)] {
        let data = page_with(PHOTO, "/XObject << /I 5 0 R >>", &more);
        assert!(data.len() > 32 << 20);
        for shown in [false, true] {
            std::fs::write(&file, &data).unwrap();
            let store = Arc::new(Store::open_to_save(&file, PLENTY, How::default()).unwrap());
            assert!(!store.header().drawn, "{name}: {}", store.header().how);
            let req = Request { lossless: true, ..Request::new(formats::save("pdf").unwrap()) };
            if shown {
                let frame = Arc::new(store.frame().unwrap());
                store.load(&*frame).unwrap();
                export::export(&store, &frame, &req, &file, &NONE).unwrap();
            } else {
                export::save(&store, &req, &file, &NONE).unwrap();
            }
            drop(store);
            assert!(std::fs::metadata(&file).unwrap().len() < 32 << 20 && open(&file).1 == want, "{name}, shown {shown}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

// -- pages -------------------------------------------------------------------

#[test]
fn pages_of_a_document() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let at = |n: u32| (n as f64 * 150.0 / 72.0).round() as u32;
    let file = made("sizes.pdf");
    for (page, (w, h)) in [(612, 792), (200, 200), (1191, 842), (300, 900), (90, 40)].into_iter().enumerate() {
        let (header, ..) = page_of(&file, page as u32).unwrap();
        assert_eq!((header.width, header.height, header.ppi, header.pages, header.more_pages), (at(w), at(h), Some(150.0), 5, false));
        assert_eq!((header.asked.page, header.drawn), (page as u32, true));
    }
    let e = page_of(&file, 5).unwrap_err();
    assert!(e.reason.contains("no page 6"), "{e:?}");
    // Turned a quarter, and cut to a part of the paper.
    let (header, ..) = open(&made("rotated.pdf"));
    assert_eq!((header.width, header.height), (at(792), at(612)));
    let (header, ..) = open(&made("cropped.pdf"));
    assert_eq!((header.width, header.height), (at(380), at(410)));
    // Any page of many, whatever came before.
    let file = made("pages500.pdf");
    let last = page_of(&file, 499).unwrap();
    assert_eq!(last.0.pages, 500);
    let (one, two) = (page_of(&file, 0).unwrap(), page_of(&file, 1).unwrap());
    assert!(one.1 != two.1 && one.1 != last.1);
    assert!(page_of(&file, 499).unwrap().1 == last.1 && page_of(&file, 0).unwrap().1 == one.1);
}

#[test]
fn passwords_and_broken_tables() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let ink = |rgb: &[u8]| rgb.chunks_exact(3).filter(|p| p[0] < 100).count();
    // One that anyone may read opens; one that asks for a password says so.
    let empty = open(&made("locked_empty.pdf"));
    assert!(ink(&empty.1) > 10_000);
    let e = page_of(&made("locked.pdf"), 0).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Unreadable);
    assert!(e.final_ && e.reason.contains("password"), "{e:?}");
    let sound = open(&made("text_standard.pdf"));
    for name in ["broken_table.pdf", "no_table.pdf"] {
        assert!(open(&made(name)).1 == sound.1, "{name}");
    }
    // Nothing of a PDF but its first line.
    let dir = folder("nothing");
    for (i, data) in [&b"%PDF-1.7\n"[..], b"%PDF-1.7\n%%EOF", b"%PDF-1.7\n1 0 obj\n<</Type/Catalog>>\nendobj\n"].into_iter().enumerate() {
        let file = dir.join(format!("{i}.pdf"));
        std::fs::write(&file, data).unwrap();
        let e = page_of(&file, 0).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Unreadable, "{e:?}");
    }
    let e = page_of(&dir.join("none.pdf"), 0).unwrap_err();
    assert_eq!(e.kind, ErrorKind::FileNotFound, "{e:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Fields that were filled in and notes are drawn; what is hidden isn't, and nothing
/// that the file asks to have run or fetched is.
#[test]
fn notes_and_fields() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let (h, rgb, warning) = open(&made("notes.pdf"));
    assert_eq!((h.width, h.height, warning), (625, 417, None));
    let at = |x: f64, y: f64| {
        let i = (((200.0 - y) * 150.0 / 72.0) as usize * 625 + (x * 150.0 / 72.0) as usize) * 3;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    };
    assert_eq!((at(70.0, 135.0), at(200.0, 40.0)), ([255, 255, 0], [230, 230, 230]));
    let field = (0..200).map(|i| at(155.0 + i as f64 / 4.0, 134.0)).filter(|p| p[0] < 100).count();
    assert!(field > 5, "{field}: no letters in the field");
}

/// Letters whose font isn't in the file are drawn in one of the system's, or the page
/// says that they are missing.
#[test]
fn fonts_that_are_not_there() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let (_, rgb, warning) = open(&made("asian.pdf"));
    let ink = rgb.chunks_exact(3).filter(|p| p[0] < 100).count();
    println!("{ink} dark pixels, {warning:?}");
    assert!(ink > 3000 || warning.is_some_and(|w| w.contains("font")));
    if cfg!(windows) {
        assert!(ink > 3000);
    }
}

/// The same of the letters that the 14 standard fonts lack, in a font that has one byte
/// for a letter; and one that no font has isn't passed over in silence.
#[test]
fn letters_that_the_standard_fonts_lack() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("letters");
    let written = |font: &str, letters: &str| {
        let resources = format!("/Font << /F << /Type /Font /Subtype /TrueType {font} >> >>");
        let (_, rgb, warning) = opened(&dir, &page_with(format!("BT /F 90 Tf 50 400 Td ({letters}) Tj ET").as_bytes(), &resources, &[]));
        (rgb.chunks_exact(3).filter(|p| p[0] < 100).count(), rgb, warning)
    };
    let named = |base: &str, names: &str| format!("/BaseFont /{base} /Encoding << /BaseEncoding /WinAnsiEncoding /Differences [65 {names}] >>");
    for base in ["ArialMT", "TimesNewRomanPSMT", "Helvetica", "Courier", "NoSuchFont"] {
        for names in ["/afii10017 /afii10018 /afii10020", "/Alpha /Gamma /Sigma", "/Lslash /Ccaron /Ohungarumlaut"] {
            let (ink, letters, warning) = written(&named(base, names), "ABC");
            println!("{base}, {names}: {ink} dark pixels, {warning:?}");
            assert!(ink > 3000 || !cfg!(windows) && warning.is_some_and(|w| w.contains("font")), "{base}, {names}");
            assert!(ink == 0 || letters != written(&named(base, names), "BAC").1, "{base}, {names}");
        }
    }
    for base in ["Wingdings-Regular", "Webdings"] {
        let (ink, _, warning) = written(&format!("/BaseFont /{base}"), "abn");
        println!("{base}: {ink} dark pixels, {warning:?}");
        let is_there = !cfg!(windows) || Path::new(r"C:\Windows\Fonts\wingding.ttf").exists() && Path::new(r"C:\Windows\Fonts\webdings.ttf").exists();
        assert!(if cfg!(windows) && is_there { ink > 1000 && warning.is_none() } else { ink > 1000 || warning.is_some() }, "{base}");
    }
    let (ink, _, warning) = written(&named("Helvetica", "/uniFDD0"), "A");
    assert!(warning.as_ref().is_some_and(|w| w.contains("font")), "{warning:?}, {ink} dark pixels");
    let (_, _, warning) = written("/BaseFont /Helvetica", "A usual line");
    assert_eq!(warning, None);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Letters, rectangles and straight lines are put on the page by themselves (P6-F18b,
/// `vendor/hayro/src/plain.rs`): the same picture as when vello draws them, which it does
/// with all that is there when a group begins, whatever else is over or under them.
#[test]
fn what_is_plain_is_drawn_as_the_rest() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("plain");
    let steps = [
        "0.9 0.95 1 rg 20.3 20.7 500.4 700.1 re f",
        "0 g BT /F 11 Tf 13 TL 40 700 Td (Letters on a colour, black) Tj T* 0.8 0.1 0.3 rg (and red) Tj ET",
        "1 g BT /F 40 Tf 40.6 600.3 Td (White AWgy) Tj ET",
        "0.2 0.5 0.3 rg 100 500 200.5 0.4 re f 100 490.2 0.3 60 re f",
        "0 0 1 RG 2.3 w 60.2 400.4 120.7 80.1 re S 0 w 60 380 100.5 9.2 re S",
        "0.3 G 0.7 w 50 370.3 m 480 370.3 l S 1 J 5 w 470.2 100 m 470.2 360 l S",
        "/T gs 1 0 0 rg 90.5 420.5 200 90 re f 0 0.6 0 rg BT /F 30 Tf 100 430 Td (Half seen) Tj ET /S gs",
        "0.5 g 60 60 m 400 340 l 200 500 l f",
        "0 g BT /F 14 Tf 100 300 Td (Over a shape and under one, and once more) Tj ET",
        "0.9 0.7 0 rg 300 280 m 350 330 l 330 250 l f",
        "q 150.4 200.6 100.3 60.7 re W n 0.7 g 0 0 600 800 re f 0 g BT /F 25 Tf 140 215 Td (Cut by a clip) Tj ET Q",
        "/B Do",
        "BT /F 200 Tf 250 520 Td (Big) Tj ET 1 1 0 rg BT /F 12 Tf 280 560 Td (on the big ones, small) Tj ET",
        "0.4 g -50 780.5 900 90 re f BT /F 18 Tf -9 772 Td (Over the edge) Tj ET",
    ];
    let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let resources = format!("/Font << /F {font} >> /XObject << /B 5 0 R /E 6 0 R >> /ExtGState << /T << /ca 0.5 >> /S << /ca 1 >> >>");
    let more = [
        // (A form, whose box goes through pixels and cuts what is in it.)
        stream(
            &format!("/Type /XObject /Subtype /Form /BBox [300.3 60.4 420.6 140.7] /Resources << /Font << /F {font} >> >>"),
            b"0 1 1 rg 200 0 400 100.3 re f 3 w 300.3 60.4 120.3 80.3 re S 0 g BT /F 30 Tf 280 95 Td (In a box) Tj ET 330.2 20 9.7 200 re f",
        ),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 1 1] /Group << /S /Transparency >>", b""),
    ];
    let mut far = 0;
    for from in 0..steps.len() {
        let drawn = |between: &str| opened(&dir, &page_with(steps[from..].join(between).as_bytes(), &resources, &more)).1;
        let (plain, rest) = (drawn("\n"), drawn("\n/E Do\n"));
        let (n, most) = apart(&plain, &rest);
        println!("from step {from}: {n} of {} bytes differ, by {most} at the most", plain.len());
        assert!(most <= 1, "from step {from}: {most}");
        far = far.max(n);
    }
    assert!(far < 3000, "{far} bytes");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The tip of a sharp corner reaches far past the line, and a line thinner than a pixel is
/// drawn as wide as one: all of it is drawn, and lies over the letters that came before it.
#[test]
fn a_corner_is_drawn_to_its_tip() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("corner");
    let resources = "/Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>";
    // (White that isn't plain: with it the whole page is vello's.)
    let paper = "1 g 0 0 m 600 0 l 600 800 l 0 800 l 1 700 l f\n";
    for wide in ["0", "0.05", "0.4"] {
        for letters in ["", "1 0 0 rg BT /F 12 Tf 296 396 Td (illl) Tj ET\n"] {
            let line = format!("{letters}0 G 100 M {wide} w 100 400 m 300 400 l 100 405 l S 300 300 m 304 100 l 308 300 l S");
            let [one, all] = ["", paper].map(|paper| opened(&dir, &page_with(format!("{paper}{line}").as_bytes(), resources, &[])).1);
            let (n, most) = apart(&one, &all);
            assert!(most <= 1, "{wide} wide after {letters:?}: {n} bytes differ, by {most}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A letter that is a small picture, enlarged: its edge runs out into the clear pixels put around
/// it, many pixels of the page past its own, wherever that ends beside the squares of 32. Also
/// when the picture has fewer pixels than the page says.
#[test]
fn a_letter_that_is_a_picture_is_drawn_to_its_edge() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("picture_letter");
    // (White that isn't plain: with it the whole page is vello's.)
    let paper = "1 g 0 0 m 600 0 l 600 800 l 0 800 l 1 700 l f\n";
    let font = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] /FontMatrix [.001 0 0 .001 0 0] \
        /Encoding << /Differences [97 /a /b /c] >> /FirstChar 97 /LastChar 99 /Widths [1000 1000 1000] \
        /CharProcs << /a 6 0 R /b 7 0 R /c 8 0 R >> /Resources << /XObject << /M 9 0 R /G 10 0 R /J 11 0 R >> >> >>";
    let small = std::fs::read(common::fixture::dir().join("jpeg_grey.jpg")).unwrap();
    let more = [
        font.into(),
        stream("", b"1000 0 0 0 1000 1000 d1 1000 0 0 1000 0 0 cm /M Do"),
        stream("", b"1000 0 d0 1000 0 0 1000 0 0 cm /G Do"),
        stream("", b"1000 0 d0 1000 0 0 1000 0 0 cm /J Do"),
        image("/Width 8 /Height 8 /ImageMask true /BitsPerComponent 1 /Decode [1 0] /Interpolate true", &[0xFF, 0x81, 0x81, 0xBD, 0xBD, 0x81, 0x81, 0xFF]),
        image("/Width 4 /Height 4 /ColorSpace /DeviceGray /BitsPerComponent 8 /Interpolate true", &[0, 90, 40, 9, 80, 200, 99, 0, 7, 120, 60, 30, 0, 50, 90, 0]),
        image("/Width 4000 /Height 4000 /ColorSpace /DeviceGray /BitsPerComponent 8 /Interpolate true /Filter /DCTDecode", &small),
    ];
    // (76.8 are 160 pixels: 20 for each of the first picture's, 40 for the second's.)
    for (letter, size) in [("a", 76.8), ("b", 76.8), ("c", 590.0)] {
        for i in 0..8 {
            let text = format!("0 g BT /F {size} Tf {0} {0} Td ({letter}) Tj ET", 3.0 + (600.0 - size) / 3.0 + f64::from(i) * 2.0);
            let [one, all] = ["", paper].map(|paper| opened(&dir, &page_with(format!("{paper}{text}").as_bytes(), "/Font << /F 5 0 R >>", &more)).1);
            let (n, most) = apart(&one, &all);
            assert!(one.iter().any(|v| *v < 200), "{letter} isn't there");
            assert!(most <= 1, "{letter} at {i}: {n} bytes differ, by {most}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Plain things and shapes beside each other and one over the other, by the thousand: no page
/// takes much longer than with all of it given to vello, as what is in a group is.
#[test]
fn plain_things_among_shapes_take_no_longer() {
    let _alone = ALONE.write().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("among");
    let font = "/Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>";
    let many = |n: usize, one: &dyn Fn(usize) -> String| (0..n).map(one).collect::<String>();
    let clips = |n: usize, inner: String| {
        let around = many(n, &|i| format!("q {0} {0} {1} {1} re W n\n", 1.0 + i as f64 * 0.02, 598.0 - i as f64 * 0.04));
        around + &inner + &"Q\n".repeat(n)
    };
    // A box, a round shape on it, a letter on that.
    let icon = |i: usize| {
        let (x, y) = (30 + i % 50 * 11, 30 + i / 50 % 50 * 11);
        let round = format!("{0} {1} m {0} {2} {3} {2} {3} {1} c f", x + 1, y + 4, y + 8, x + 8);
        format!("0.8 0.9 1 rg {x} {y} 9 9 re f 0.2 0.3 0.8 rg {round} 1 g BT /F 5 Tf {} {y} Td (A) Tj ET\n", x + 3)
    };
    // Lines, and shapes that touch none of them.
    let beside = |n: usize| {
        let at = |i: usize| (i % 39 * 15, i / 39 % 50 * 15);
        let line = |i| format!("{}.5 {}.1 .7 .3 re f\n", at(i).0, at(i).1 + i / 1950 % 14);
        let shape = |i| format!("{0}.5 {1} m {2}.4 {1} l {2} {1}.9 l f\n", at(i).0 + 9, at(i).1 + 5, at(i).0 + 10);
        many(n, &line) + &many(n, &shape)
    };
    let table = many(2700, &|i| format!("{} {} 20 .5 re f\n", 20 + i % 28 * 20, 20 + i / 28 * 8))
        + &many(4000, &|i| format!("{0} {1} m {2} {1} l {2} {3} {0} {3} {0} {1} c f\n", 25 + i % 140 * 4, 23 + i / 140 * 16, 27 + i % 140 * 4, 26 + i / 140 * 16));
    // Shapes whose boxes are the page, with nothing plain in them.
    let specks = |i: usize| {
        let (x, y) = (5.0 + i as f64 % 9.7, 5.0 + i as f64 % 8.9);
        format!("{x} {y} m {0} {y} l {x} {1} l h {2} {3} m {4} {3} l {2} {5} l f\n", x + 0.2, y + 0.2, x + 560.0, y + 780.0, x + 560.2, y + 780.2)
    };
    // Shapes on plain things in a clip of long curves.
    let small = |i: usize| (20 + i % 20 * 28, 20 + i / 20 * 40);
    let curls = many(200, &|i| format!("{} {} 3 3 re f\n", small(i).0, small(i).1))
        + "q 0 0 m "
        + &many(40, &|i| format!("{} {} {} {} {} {} c\n", i * 997 % 4200, i * 1409 % 5600, 600 - i as i64 * 1201 % 2400, 800 - i as i64 * 1709 % 3200, i * 331 % 600, i % 2 * 800))
        + "h W n\n"
        + &many(200, &|i| format!("{0} {1} m {2} {1} l {0} {3} l f\n", small(i).0, small(i).1, small(i).0 + 3, small(i).1 + 2))
        + "Q\n";
    for (name, large, content) in [
        ("a table", false, table),
        ("20,000 lines and shapes apart", false, beside(20_000)),
        ("icons", false, many(1500, &icon)),
        ("icons in 5 clips", false, clips(5, many(1500, &icon))),
        ("icons in 3,000 clips", false, clips(3000, many(1500, &icon))),
        ("specks at opposite corners", true, "594 2 1 1 re f\n".to_string() + &many(20_000, &specks)),
        ("shapes in a clip of long curves", false, curls),
    ] {
        let form = stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 600 800] /Group << /S /Transparency >> /Resources << {font} >>"), content.as_bytes());
        let pages = [page_with(content.as_bytes(), font, &[]), page_with(b"/G Do", "/XObject << /G 5 0 R >>", &[form])];
        // (Four times as wide and high: 33 megapixels.)
        let [one, all] = pages.map(|page| if large { with(page, "/Contents", "/UserUnit 4 /Contents") } else { page });
        let shown = |page: &[u8]| {
            let begun = Instant::now();
            let rgb = opened(&dir, page).1;
            (begun.elapsed(), rgb)
        };
        tries::tried(name, 2, || {
            let [(took, rgb), (whole, want)] = [&one, &all].map(|page| shown(page));
            let (n, most) = apart(&rgb, &want);
            println!("{name}: {took:?}, all vello's {whole:?}; {n} bytes differ, by {most}");
            // (In a group vello rounds once more: two levels by itself.)
            assert!(most <= 3, "{name}: {n} bytes differ, by {most}");
            if took < whole * 3 / 2 + Duration::from_millis(15) { Ok(()) } else { Err(format!("{took:?}, all vello's {whole:?}")) }
        });
    }
    std::fs::remove_dir_all(dir).unwrap();
}

// -- drawn at any size -------------------------------------------------------

/// `file` opened to fill a room of `w` x `h` pixels.
fn shown(file: &Path, (w, h): (f64, f64)) -> Arc<Store> {
    Arc::new(Store::open_shown(file, PLENTY, How::default(), Arc::new(move || (w, h))).unwrap())
}

/// On the screen: as large as its room, its numbers those of its own size, and any
/// part of it at any scale is that part of the whole page drawn at that scale.
#[test]
fn shown_as_large_as_its_room() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let room = (1180.0, 760.0);
    for name in ["text_standard.pdf", "drawing.pdf", "rotated.pdf", "cropped.pdf", "not_one_border.pdf"] {
        let store = shown(&made(name), room);
        let h = store.header().clone();
        let size = (h.width, h.height);
        let held = h.sizeless.as_ref().unwrap_or_else(|| panic!("{name}"));
        assert_eq!(held.scale, (room.0 / size.0 as f64).min(room.1 / size.1 as f64), "{name}");
        let (fw, fh) = h.held_size();
        assert!(fw == room.0 as u32 || fh == room.1 as u32, "{name}: {fw} x {fh}");
        let mut frame = store.frame().unwrap();
        store.load(&frame).unwrap();
        let all = held.by.draw(held.scale, [0, 0, fw, fh], PLENTY, &NONE).unwrap();
        assert!(all == frame.rows(), "{name}");
        for scale in [1.0, 3.3] {
            let (w, h_) = size_at(size, scale);
            let whole = held.by.draw(scale, [0, 0, w, h_], PLENTY, &NONE).unwrap();
            let [x0, y0, x1, y1] = [w / 3, h_ / 3, w.min(w / 3 + 500), h_.min(h_ / 3 + 400)];
            let part = held.by.draw(scale, [x0, y0, x1, y1], PLENTY, &NONE).unwrap();
            let cut: Vec<u8> = (y0..y1).flat_map(|y| whole[(y * w + x0) as usize * 3..(y * w + x1) as usize * 3].iter().copied()).collect();
            let (count, most) = apart(&part, &cut);
            println!("{name} at {scale}: {count} of {} differ, by {most}", part.len());
            // (Its edges are cut into pieces at other places: a hair, on few of them.)
            assert!(most <= 8 && count * 50 < part.len(), "{name} at {scale}: {count}, {most}");
        }
        assert!(held.by.draw(1.0, [5, 5, 5, 9], PLENTY, &NONE).is_err());
    }
    // A photo isn't: it has its own pixels.
    assert!(shown(&made("scan_jpeg.pdf"), room).header().sizeless.is_none());
}

/// A page saved is drawn at the size asked for, not enlarged from the one shown.
#[test]
fn saved_at_the_size_asked_for() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let dir = folder("sized");
    let file = dir.join("d.pdf");
    std::fs::copy(made("drawing.pdf"), &file).unwrap();
    let store = shown(&file, (300.0, 200.0));
    let frame = Arc::new(store.frame().unwrap());
    store.load(&*frame).unwrap();
    let size = (store.header().width, store.header().height);
    let wide = (3000, (size.1 as f64 * 3000.0 / size.0 as f64).round() as u32);
    let whole = load(Store::open_how(&file, PLENTY, How { size: Some(wide), ..How::default() }).unwrap()).unwrap();
    assert_eq!(whole.0.held_size(), wide);
    let out = dir.join("o.png");
    let req = |out_size, box_| Request { out_size, box_, ..Request::new(formats::save("png").unwrap()) };
    export::export(&store, &frame, &req(Some(wide), None), &out, &NONE).unwrap();
    let saved = open(&out);
    assert_eq!((saved.0.width, saved.0.height), wide);
    assert_eq!(apart(&saved.1, &whole.1), (0, 0));
    // A part of it, 4 times as large: as sharp as the whole is at that size.
    let (w, h) = (size.0 as f64, size.1 as f64);
    export::export(&store, &frame, &req(Some((size.0 * 2, size.1 * 2)), Some([w / 2.0, h / 2.0, w / 2.0, h / 2.0])), &out, &NONE).unwrap();
    assert_eq!((open(&out).0.width, open(&out).0.height), (size.0 * 2, size.1 * 2));
    // Every format takes a page. And its own file, whose text would be gone, isn't
    // written over; that of one photo is.
    let whole = open(&file).1;
    for (key, name) in [("jpeg", "a.jpg"), ("tiff", "a.tif"), ("webp", "a.webp"), ("jxl", "a.jxl"), ("gif", "a.gif"), ("pdf", "a.pdf"), ("bmp", "a.bmp")] {
        let out = dir.join(name);
        export::save(&store, &Request { lossless: true, ..Request::new(formats::save(key).unwrap()) }, &out, &NONE).unwrap();
        let (h, rgb, _) = open(&out);
        assert_eq!((h.width, h.height), size, "{key}");
        if ["tiff", "webp", "jxl", "pdf", "bmp"].contains(&key) {
            assert_eq!(apart(&rgb, &whole), (0, 0), "{key}");
        }
    }
    let over = Request::new(formats::save("pdf").unwrap());
    let before = std::fs::read(&file).unwrap();
    match export::save(&store, &over, &file, &NONE) {
        Err(Refusal::Words(e)) => assert!(e.reason.contains("another name"), "{e:?}"),
        other => panic!("{other:?}"),
    }
    assert!(std::fs::read(&file).unwrap() == before);
    let photo = dir.join("a.pdf");
    let store = Arc::new(Store::open_to_save(&photo, PLENTY, How::default()).unwrap());
    export::save(&store, &Request { lossless: true, ..over.clone() }, &photo, &NONE).unwrap();
    assert_eq!(apart(&open(&photo).1, &whole), (0, 0));
    // (Neither is one of several pages.)
    let several = dir.join("s.pdf");
    std::fs::copy(made("sizes.pdf"), &several).unwrap();
    let store = Arc::new(Store::open_to_save(&several, PLENTY, How::default()).unwrap());
    assert!(matches!(export::save(&store, &over, &several, &NONE), Err(Refusal::Words(e)) if e.reason.contains("5 pages")));
    std::fs::remove_dir_all(dir).unwrap();
}

// -- files made to do harm ---------------------------------------------------

/// A PDF of these objects, the first its catalogue. (No table: hayro finds them.)
fn document(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut places = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        places.push(out.len());
        out.extend(format!("{} 0 obj\n", i + 1).bytes());
        out.extend(object);
        out.extend(b"\nendobj\n");
    }
    let table = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    places.iter().for_each(|p| out.extend(format!("{p:010} 00000 n \n").bytes()));
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n", objects.len() + 1).bytes());
    out
}

fn stream(said: &str, data: &[u8]) -> Vec<u8> {
    [format!("<< {said} /Length {} >>\nstream\n", data.len()).as_bytes(), data, b"\nendstream"].concat()
}

/// One page of 600 x 800 with `content`; its resources and the objects from 5 on.
fn page_with(content: &[u8], resources: &str, more: &[Vec<u8>]) -> Vec<u8> {
    let mut all = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources << {resources} >> >>").into_bytes(),
        stream("", content),
    ];
    all.extend_from_slice(more);
    document(&all)
}

/// `n` zeros, as deflate packs them: 258 of them in 13 bits.
fn zeros(n: usize) -> Vec<u8> {
    let (mut out, mut held, mut bits) = (vec![0x78, 0x9C], 0u64, 0);
    let mut put = |value: u64, count: u32| {
        held |= value << bits;
        bits += count;
        while bits >= 8 {
            out.push(held as u8);
            held >>= 8;
            bits -= 8;
        }
    };
    put(0b011, 3); // (the last block, of the usual codes)
    put(0b0000_1100, 8); // 0 (its code has the highest bit first)
    for _ in 0..n / 258 {
        put(0b1010_0011, 8); // 258 more
        put(0, 5); // of the one before
    }
    put(0, 7);
    put(0, 7);
    out.extend([0; 4]);
    out
}

fn harmful() -> Vec<(&'static str, Vec<u8>)> {
    let image = |said: &str, data: &[u8]| page_with(b"q 600 0 0 800 0 0 cm /I Do Q", "/XObject << /I 5 0 R >>", &[stream(&format!("/Type /XObject /Subtype /Image {said}"), data)]);
    let two = |said: &str, data: &[u8]| page_with(b"1 0 0 rg 0 0 9 9 re f q 300 0 0 400 0 0 cm /I Do Q 0 0 9 9 re f", "/XObject << /I 5 0 R >>", &[stream(&format!("/Type /XObject /Subtype /Image {said}"), data)]);
    let form = |resources: &str, content: &[u8]| stream(&format!("/Type /XObject /Subtype /Form /BBox [0 0 600 800] /Resources << {resources} >>"), content);
    let rgb = "/ColorSpace /DeviceRGB /BitsPerComponent 8";
    let deep = |n: usize| [vec![b'['; n], vec![b']'; n]].concat();
    let shapes = |n: usize, one: &str| one.repeat(n).into_bytes();
    let mut chance = Chance(7);
    let wild: String = (0..200_000).map(|_| format!("{} {} l ", chance.next() % 600, chance.next() % 800)).collect();
    let jbig2 = |w: u32, h: u32| {
        let segment = |n: u32, kind: u8, body: &[u8]| [&n.to_be_bytes()[..], &[kind, 0, 1], &(body.len() as u32).to_be_bytes(), body].concat();
        let sides = [w.to_be_bytes(), h.to_be_bytes()].concat();
        let region = [&sides[..], &[0; 9], &[0, 3, 0xFF, 0xFD, 0xFF, 2, 0xFE, 0xFE, 0xFE], &[0x55; 400]].concat();
        [segment(0, 48, &[&sides[..], &[0; 11]].concat()), segment(1, 38, &region)].concat()
    };
    let tile = |step: &str, content: &[u8]| stream(&format!("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 {step} {step}] /XStep {step} /YStep {step} /Resources << >>"), content);
    let tiled = b"/Pattern cs /P scn 0 0 600 800 re f";
    let tree = |kids: &str| document(&[b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), format!("<< /Type /Pages /Count 3 /Kids [{kids}] >>").into_bytes(), b"<< /Type /Pages /Parent 2 0 R /Count 9 /Kids [2 0 R 3 0 R 2 0 R] >>".to_vec()]);
    let boxed = |rect: &str| String::from_utf8(page_with(b"1 0 0 rg 0 0 300 300 re f", "", &[])).unwrap().replace("[0 0 600 800]", rect).into_bytes();
    let doubles: Vec<Vec<u8>> = (0..40).map(|i| form(&format!("/XObject << /F {} 0 R >>", i + 6), b"/F Do /F Do")).chain([form("", b"0 0 9 9 re f")]).collect();
    let groups = |n: usize| page_with(&[shapes(n, "/F Do "), b"0 0 9 9 re f".to_vec()].concat(), "/XObject << /F 5 0 R >>", &[stream("/Type /XObject /Subtype /Form /BBox [0 0 600 800] /Group << /S /Transparency /I true >> /Resources << /ExtGState << /G << /ca 0.5 >> >> >>", b"/G gs 0 0 600 800 re f")]);
    // (Each names the one after it twice: 2^30 of them.)
    let stitch = |i: usize| format!("<< /FunctionType 3 /Domain [0 1] /Bounds [0.5] /Encode [0 1 0 1] /Functions [{0} 0 R {0} 0 R] >>", i + 6).into_bytes();
    let functions: Vec<Vec<u8>> = (0..30).map(stitch).chain([b"<< /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >>".to_vec()]).collect();
    vec![
        ("tree_loops", tree("3 0 R 2 0 R")),
        ("form_in_itself", page_with(b"/F Do", "/XObject << /F 5 0 R >>", &[form("/XObject << /F 5 0 R >>", b"/F Do /F Do 0 0 9 9 re f")])),
        ("forms_double", page_with(b"/F Do", "/XObject << /F 5 0 R >>", &doubles)),
        ("mask_of_itself", page_with(b"/G gs 0 0 600 800 re f", "/ExtGState << /G 5 0 R >>", &[b"<< /SMask << /S /Luminosity /G 6 0 R >> >>".to_vec(), stream("/Type /XObject /Subtype /Form /BBox [0 0 600 800] /Group << /S /Transparency >> /Resources << /ExtGState << /G 5 0 R >> >>", b"/G gs 0 0 600 800 re f")])),
        ("pattern_in_itself", page_with(tiled, "/Pattern << /P 5 0 R >>", &[stream("/PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 9 9] /XStep 9 /YStep 9 /Resources << /Pattern << /P 5 0 R >> >>", b"/Pattern cs /P scn 0 0 9 9 re f")])),
        ("length_of_itself", document(&[b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(), b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R >>".to_vec(), b"<< /Length 4 0 R >>\nstream\n0 0 9 9 re f\nendstream".to_vec()])),
        ("reference_to_itself", document(&[b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), b"2 0 R".to_vec()])),
        ("deep_arrays", page_with(&[deep(200_000), b" 0 0 9 9 re f".to_vec()].concat(), "", &[])),
        ("deep_objects", page_with(b"0 0 9 9 re f", &format!("/A {}", String::from_utf8(deep(200_000)).unwrap()), &[])),
        ("deep_states", page_with(&shapes(3_000_000, "q "), "", &[])),
        ("deep_clips", page_with(&shapes(300_000, "0 0 600 800 re W n q "), "", &[])),
        ("flate_bomb", image(&format!("/Width 20000 /Height 20000 {rgb} /Filter /FlateDecode"), &zeros(2_000_000_000))),
        ("flate_bomb_beside", two(&format!("/Width 20000 /Height 20000 {rgb} /Filter /FlateDecode"), &zeros(2_000_000_000))),
        ("flate_bomb_as_words", document(&[b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(), b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R >>".to_vec(), stream("/Filter /FlateDecode", &zeros(4_000_000_000))])),
        ("a_small_picture_of_much", two(&format!("/Width 20 /Height 20 {rgb} /Filter /FlateDecode"), &zeros(2_000_000_000))),
        ("runs", two(&format!("/Width 30000 /Height 30000 {rgb} /Filter /RunLengthDecode"), &[0x81, 7].repeat(1_000_000))),
        ("runs_of_runs", two(&format!("/Width 30000 /Height 30000 {rgb} /Filter [/RunLengthDecode /RunLengthDecode]"), &[0x81, 0x81].repeat(1_000_000))),
        ("a_huge_picture_of_nothing", two(&format!("/Width 2000000000 /Height 2000000000 {rgb}"), b"")),
        ("a_fax_of_nothing", two("/Width 60000 /Height 60000 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns 60000 /Rows 60000 >>", &[0xFF; 9000])),
        ("jbig2_bomb", two("/Width 60000 /Height 60000 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode", &jbig2(60_000, 60_000))),
        ("jbig2_larger", image("/Width 100 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode", &jbig2(u32::MAX, u32::MAX))),
        ("tiny_tiles", page_with(tiled, "/Pattern << /P 5 0 R >>", &[tile("0.001", b"0 0 0.0005 0.0005 re f")])),
        ("tiles_of_many", page_with(tiled, "/Pattern << /P 5 0 R >>", &[tile("1", &shapes(20_000, "0 0 0.5 0.5 re f "))])),
        ("huge_tiles", page_with(tiled, "/Pattern << /P 5 0 R >>", &[tile("1000000", b"0 0 900000 900000 re f")])),
        ("huge_page", boxed("[0 0 100000000 100000000]")),
        ("page_of_nothing", boxed("[0 0 0 0]")),
        ("page_out_of_numbers", boxed("[-1e38 -1e38 1e38 1e38]")),
        ("a_line_of_a_page", boxed("[0 0 100000000 0.001]")),
        ("shapes", page_with(&shapes(3_000_000, "9 9 5 5 re f "), "", &[])),
        ("large_shapes", page_with(&shapes(200_000, "0 0 600 800 re f "), "", &[])),
        ("one_wild_path", page_with(format!("0 0 m {wild}f").as_bytes(), "", &[])),
        ("one_wild_line", page_with(format!("20 w 1 J 1 j 0 0 m {wild}S").as_bytes(), "", &[])),
        ("dashes", page_with(b"[0.00001] 0 d 0 0 m 600 800 l S", "", &[])),
        ("dashes_on_curves", page_with(&shapes(500, "[0.01 0.01] 0 d 0 0 m 600 0 0 800 600 800 c S "), "", &[])),
        ("groups", groups(5000)),
        ("a_function_of_much", page_with(b"/S sh", "/Shading << /S << /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] /Matrix [600 0 0 800 0 0] /Function 5 0 R >> >>", &[stream("/FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1]", format!("{{ {} 0 }}", "dup sin cos sqrt ".repeat(20_000)).as_bytes())])),
        ("functions_double", page_with(b"/S sh", "/Shading << /S << /ShadingType 2 /ColorSpace /DeviceGray /Coords [0 0 600 800] /Function 5 0 R >> >>", &functions)),
        ("a_wide_mesh", page_with(b"/S sh", "/Shading << /S 5 0 R >>", &[stream("/ShadingType 5 /VerticesPerRow 2 /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 /Decode [0 600 0 800 0 1 0 1 0 1]", &[200, 3, 90, 77, 5].repeat(1_000_000))])),
        ("many_pages", document(&[b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(), format!("<< /Type /Pages /Count 9 /Kids [{}] >>", "3 0 R ".repeat(2_000_000)).into_bytes(), b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] >>".to_vec()])),
    ]
}

/// The words of a refusal, or the size of the page; and how long it took.
fn tried(file: &Path) -> (Result<(u32, u32), Error>, Duration) {
    let begun = Instant::now();
    let got = Store::open(file, PLENTY).and_then(|store| store.load(&store.frame()?).map(|_| store.held_size()));
    (got, begun.elapsed())
}

const CHILD: &str = "DFV_TEST_PDF_CHILD";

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

/// Small files that ask for much: each is drawn or refused in words, in 4 GB more
/// than the program has, and with a cancel heard at any time.
#[test]
fn files_made_to_do_harm() {
    let _alone = ALONE.write().unwrap_or_else(PoisonError::into_inner);
    child("files_made_to_do_harm_child");
}

#[test]
#[ignore = "run by files_made_to_do_harm, in a process of its own"]
fn files_made_to_do_harm_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let dir = folder("harm");
    let file = dir.join("a.pdf");
    let job = job::Job::of_this_process();
    let from = std::env::var("DFV_FROM").unwrap_or_default();
    // Another file is opened, as when one goes on, and all that the last one took is
    // given back soon, its drawings that were told to stop among it.
    let longest = Duration::from_secs(if cfg!(target_os = "macos") { 60 } else { 10 });
    // (A drawing that was told to stop may hold gigabytes for a moment more: on a Mac with
    // 7 GB the next file was refused right after `a_fax_of_nothing`, which had taken 3.4, run
    // 52042108247. The viewer waits for such memory and opens once more; so does this, and
    // memory that doesn't come back is a fault still.)
    let open_next = |name: &str| {
        let begun = Instant::now();
        while let Err(e) = page_of(&made("one_grey.pdf"), 0) {
            assert!(e.kind == ErrorKind::Memory && begun.elapsed() < longest, "one_grey.pdf after {name}, {} ms: {e:?}", begun.elapsed().as_millis());
            std::thread::sleep(Duration::from_millis(5));
        }
        if begun.elapsed() > Duration::from_secs(1) {
            println!("told: after {name}: the next file was open after {} ms", begun.elapsed().as_millis());
        }
    };
    let given_back = |name: &str, most: Option<u64>| {
        open_next(name);
        let begun = Instant::now();
        while most.is_some_and(|most| job::committed() > most) {
            // (Drawings told to stop go on for 0.7 s here after `one_wild_line`, in the middle of
            // one shape, with up to 630 MB; ten times as long on GitHub's Intel Mac, several of
            // them at once: 946 MB in use after 5 s, gone some seconds later, run 51968295572. So
            // there it may last a minute. And macOS counts as this program's what its allocator
            // keeps of freed blocks (485 MB on an M1 after `large_shapes`, with 61 in use): where
            // that is all, what is in use is held to the limit, and the same page once more may
            // not leave another such heap, each time anew. (What it keeps depends on how the threads
            // met: 485 and then 531 to 535 MB in two runs, 606 in run 52077272613, and no more than
            // 567 after all that came later. A leak grows with every round; that doesn't.)
            #[cfg(target_os = "macos")]
            if begun.elapsed() > Duration::from_secs(5) {
                let mut kept = job::committed();
                job::settle();
                let used = job::in_use();
                println!("told: after {name}: {} MB kept after {} s, {} once the allocator was asked, {:?} in use", kept >> 20, begun.elapsed().as_secs(), job::committed() >> 20, used.map(|n| n >> 20));
                if used.is_some_and(|used| most.is_some_and(|most| used < most)) {
                    for round in 1.. {
                        let _ = tried(&file);
                        open_next(name);
                        std::thread::sleep(Duration::from_secs(5));
                        let again = job::committed();
                        println!("told: after {name}: {} MB kept after the same again", again >> 20);
                        if again < kept + (100 << 20) {
                            break;
                        }
                        assert!(round < 3, "after {name}: {} MB kept, then {}, and more each time", kept >> 20, again >> 20);
                        kept = again;
                    }
                    break;
                }
                std::thread::sleep(Duration::from_secs(4));
            }
            assert!(begun.elapsed() < longest, "after {name}: {} MB kept", job::committed() >> 20);
            std::thread::sleep(Duration::from_millis(5));
        }
        begun.elapsed()
    };
    given_back("", None);
    let start = job::committed();
    for (name, data) in harmful().into_iter().skip_while(|(name, _)| !name.contains(&from)) {
        // (The thread that was told to stop has the last one open until it does.)
        let begun = Instant::now();
        while let Err(e) = std::fs::write(&file, &data) {
            assert!(begun.elapsed() < Duration::from_secs(5), "{name}: {e}");
            std::thread::sleep(Duration::from_millis(5));
        }
        let before = job::committed();
        job.set(Some(before + (4 << 30)));
        let (got, took) = tried(&file);
        let most = job::peak().saturating_sub(before) >> 20;
        let said = match &got {
            Ok(size) => format!("drawn, {size:?}"),
            Err(e) => {
                assert!(matches!(e.kind, ErrorKind::TooBig | ErrorKind::Memory | ErrorKind::Damaged | ErrorKind::Unreadable), "{name}: {e:?}");
                assert!(!e.reason.is_empty());
                e.reason.clone()
            }
        };
        println!("{name}: {} KB, {} ms, at most {most} MB so far, {said}", data.len() >> 10, took.as_millis());
        assert!(took < Duration::from_secs(70), "{name}: {took:?}");
        // Whenever one goes on to another picture: this one is let go at once.
        for after in [5, 60, 300] {
            if took < Duration::from_millis(after + 50) {
                continue;
            }
            tries::within(name, Duration::from_millis(100), 2, || late(&file, How::default(), Duration::from_millis(after)));
        }
        job.set(None);
        let back = given_back(name, Some(start + (400 << 20)));
        if back > Duration::from_millis(100) {
            println!("    given back after {} ms", back.as_millis());
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
    println!("child ok");
}

/// How long after a cancel `after` its beginning the drawing ends (the open can't be
/// cancelled from outside, and doesn't count); None: it was done before.
fn late(file: &Path, how: How, after: Duration) -> Option<Duration> {
    let store = Arc::new(Store::open_how(file, PLENTY, how).ok()?);
    let frame = store.frame().ok()?;
    let stopper = store.clone();
    let stop = std::thread::spawn(move || {
        std::thread::sleep(after);
        stopper.status().cancel();
        Instant::now()
    });
    let got = store.load(&frame);
    let ended = Instant::now();
    let late = ended.saturating_duration_since(stop.join().unwrap());
    got.is_err_and(|e| e.kind == ErrorKind::Cancelled).then_some(late)
}

/// 2,000 files, each cut, with other bytes, other numbers, or a piece missing or there
/// several times.
#[test]
fn damaged_files() {
    let _others = ALONE.read().unwrap_or_else(PoisonError::into_inner);
    let names = ["text_standard", "text_embedded", "scan_jpeg", "scan_ccitt", "scan_jbig2", "drawing", "rotated", "locked_empty", "one_flate", "one_table", "notes", "asian", "sizes"];
    let mut all: Vec<(&str, Vec<u8>)> = names.iter().map(|name| (*name, std::fs::read(made(&format!("{name}.pdf"))).unwrap())).collect();
    all.push(("tiles", harmful().into_iter().find(|(name, _)| *name == "tiny_tiles").unwrap().1));
    let next = AtomicUsize::new(0);
    let slowest = Mutex::new((Duration::ZERO, String::new()));
    let counts = [const { AtomicUsize::new(0) }; 3];
    let dir = folder("damaged");
    std::thread::scope(|s| {
        for t in 0..4 {
            let (all, next, slowest, counts, dir) = (&all, &next, &slowest, &counts, &dir);
            s.spawn(move || loop {
                let seed = next.fetch_add(1, Ordering::Relaxed);
                if seed >= 2000 {
                    break;
                }
                let (name, data) = &all[seed % all.len()];
                let mut data = data.clone();
                let mut chance = Chance(seed as u64 * 7919 + 1);
                let mut at = |data: &Vec<u8>| chance.next() as usize % data.len();
                match seed / all.len() % 4 {
                    0 => data.truncate(at(&data)),
                    1 => {
                        for _ in 0..1 + seed % 9 {
                            let i = at(&data);
                            data[i] = at(&data) as u8;
                        }
                    }
                    // Digits for digits: other sizes, places and numbers of things.
                    2 => {
                        for _ in 0..200 {
                            let i = at(&data);
                            if data[i].is_ascii_digit() {
                                data[i] = b"0123456789.- "[at(&data) % 13];
                            }
                        }
                    }
                    _ => {
                        let from = at(&data);
                        let upto = (from + 1 + at(&data) % 300).min(data.len());
                        if at(&data) % 2 == 0 {
                            data.drain(from..upto);
                        } else {
                            let piece = data[from..upto].to_vec();
                            let to = at(&data);
                            data.splice(to..to, piece.iter().copied().cycle().take(piece.len() * 5));
                        }
                    }
                }
                let file = dir.join(format!("{t}.pdf"));
                std::fs::write(&file, &data).unwrap();
                let begun = Instant::now();
                let got = Store::open(&file, Budget { workers: 2, ..PLENTY }).and_then(load);
                let took = begun.elapsed();
                match got {
                    Ok((_, _, None)) => counts[0].fetch_add(1, Ordering::Relaxed),
                    Ok(_) => counts[1].fetch_add(1, Ordering::Relaxed),
                    Err(e) => {
                        assert!(!matches!(e.kind, ErrorKind::Internal), "{name} {seed}: {e:?}");
                        assert!(!e.reason.is_empty());
                        counts[2].fetch_add(1, Ordering::Relaxed)
                    }
                };
                let mut slowest = slowest.lock().unwrap();
                if took > slowest.0 {
                    if took > Duration::from_secs(2) {
                        std::fs::write(std::env::temp_dir().join(format!("dfv_pdf_slow_{seed}.pdf")), &data).unwrap();
                    }
                    *slowest = (took, format!("{name}, {seed}"));
                }
            });
        }
    });
    std::fs::remove_dir_all(dir).unwrap();
    let slowest = slowest.into_inner().unwrap();
    let [whole, partly, refused] = counts.map(AtomicUsize::into_inner);
    println!("{whole} drawn, {partly} with a warning, {refused} refused, slowest {slowest:?}, peak {} MB", job::peak() >> 20);
    assert!(slowest.0 < Duration::from_secs(20), "{slowest:?}");
}

/// Less and less memory: a page is whole or refused in words, and the program goes on.
#[test]
#[cfg_attr(not(windows), ignore = "no limit there is like a full PC")]
fn little_memory_ends_in_words() {
    let _alone = ALONE.write().unwrap_or_else(PoisonError::into_inner);
    child("little_memory_child");
}

#[test]
#[ignore = "run by little_memory_ends_in_words, in a process of its own"]
fn little_memory_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    dfv_engine::sys::guard();
    let job = job::Job::of_this_process();
    for name in ["text_embedded.pdf", "drawing.pdf", "scan_jpeg.pdf", "scan_jbig2.pdf"] {
        let file = made(name);
        let want = open(&file);
        let mut counts = [0; 2];
        for mb in (0..40).rev().map(|i| i * i / 4 + 1) {
            job.set(Some(job::committed() + (mb << 20)));
            let got = page_of(&file, 0);
            job.set(None);
            match got {
                Ok((_, rgb, None)) => {
                    assert!(rgb == want.1, "{name} in {mb} MB");
                    counts[0] += 1;
                }
                Ok((_, _, Some(_))) => counts[0] += 1,
                Err(e) => {
                    assert!(matches!(e.kind, ErrorKind::Memory | ErrorKind::TooBig), "{name} in {mb} MB: {e:?}");
                    counts[1] += 1;
                }
            }
        }
        println!("{name}: {} times whole, {} times refused", counts[0], counts[1]);
        assert!(counts[0] > 0, "{name}");
        assert!(open(&file).1 == want.1);
    }
    println!("child ok");
}
