//! P6-W3: the PDF writer. A small parser of its own reads the file back as
//! the specification has it (ISO 32000-1): from `startxref` to the table of
//! objects, to the catalogue, to the pages and their pictures.
//!
//! - The table names every object's place; the pages are as big as the
//!   pictures at their ppi, also past what readers take without `/UserUnit`.
//! - The pictures come out exact: a JPEG page is the file that the JPEG
//!   writer makes, a JPEG file put in is its own bytes without what it says
//!   beside its picture, lossless data gives every pixel back.
//! - A turned JPEG stands upright, for each of EXIF's eight ways.
//!
//! Cancel, a full disk and progress: with the other writers in export_extra.rs.
//! The documents are kept in native/target/extra-writers, where
//! `fixtures/check_pdf.py` has another reader (pdfium) draw them.

mod common;

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use common::fixture;
use dfv_engine::export::extra::pdf::Document;
use dfv_engine::export::extra::{self, Page, Pixels};
use dfv_engine::export::geometry::View;
use dfv_engine::export::{jpeg, Refusal};
use dfv_engine::jpeg::segments::read_header;
use dfv_engine::jpeg::turbo::{Layout, Turbo};
use dfv_engine::jpeg::whole::walk_scans;
use dfv_engine::{plain_words, Doing};

fn folder() -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("extra-writers");
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Soft changes, with grain, and a red, a green, a blue and a white corner.
fn picture(w: u32, h: u32) -> Vec<u8> {
    let mut x = w as u64 * 65537 + h as u64;
    let mut v = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h {
        for column in 0..w {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let grain = x >> 40;
            let px = match (column < w / 4, column >= w - w / 4, y < h / 4, y >= h - h / 4) {
                (true, _, true, _) => [220, 30, 30],
                (_, true, true, _) => [30, 200, 30],
                (true, _, _, true) => [30, 30, 220],
                (_, true, _, true) => [255, 255, 255],
                _ => [column / 3, y / 2, (column + y) / 5].map(|c| (c as u8) & 0xFC | (grain & 3) as u8),
            };
            v.extend(px);
        }
    }
    v
}

fn page(data: &[u8], w: u32, h: u32) -> Page<'_> {
    Page { threads: 4, ..Page::new(Pixels::Plain(View { data, stride: w as usize * 3, w, h })) }
}

/// The JPEG file that `jpeg::write` makes of the page.
fn jpeg_file(page: &Page, ppi: f64) -> Vec<u8> {
    static N: AtomicU32 = AtomicU32::new(0);
    let part = folder().join(format!("beside-{}.jpg.part", N.fetch_add(1, Ordering::Relaxed)));
    jpeg::write(&part, &page.plain().unwrap(), page.quality, (1, 1), None, ppi, 2, page.cancel).unwrap();
    let file = std::fs::read(&part).unwrap();
    std::fs::remove_file(&part).unwrap();
    file
}

/// A profile's first bytes are all that the writer reads of it.
fn profile(space: &[u8; 4], size: usize) -> Vec<u8> {
    let mut icc = vec![0x5A; size];
    icc[16..20].copy_from_slice(space);
    icc
}

// -- a reader ----------------------------------------------------------------

struct Pdf {
    data: Vec<u8>,
    objects: Vec<usize>,
}

/// One page as a reader finds it.
struct Sheet {
    size: [f64; 2],
    unit: f64,
    /// The six numbers that place the picture.
    place: [f64; 6],
    /// The picture's dictionary and data.
    dict: String,
    data: Vec<u8>,
}

impl Pdf {
    fn read(data: Vec<u8>) -> Pdf {
        assert!(data.starts_with(b"%PDF-1.7\n%") && data[10..14].iter().all(|&b| b > 127));
        let tail = String::from_utf8_lossy(&data[data.len() - 60..]).into_owned();
        let table: usize = tail.rsplit_once("startxref\n").unwrap().1.strip_suffix("\n%%EOF\n").unwrap().parse().unwrap();
        let text = std::str::from_utf8(&data[table..]).unwrap();
        let (count, rows) = text.strip_prefix("xref\n0 ").unwrap().split_once('\n').unwrap();
        let count: usize = count.parse().unwrap();
        // Twenty bytes an object, the first a place that is never used.
        let (rows, trailer) = rows.split_at(20 * count);
        assert_eq!(&rows[..20], "0000000000 65535 f \n");
        assert!(trailer.starts_with(&format!("trailer\n<< /Size {count} /Root 1 0 R >>\n")), "{trailer}");
        let mut objects = vec![0];
        for n in 1..count {
            let row = &rows[20 * n..][..20];
            assert_eq!(&row[10..], " 00000 n \n");
            let at: usize = row[..10].parse().unwrap();
            assert!(data[at..].starts_with(format!("{n} 0 obj\n").as_bytes()), "object {n} isn't at {at}");
            objects.push(at);
        }
        Pdf { data, objects }
    }

    /// An object's text, up to its data or its end.
    fn text(&self, n: usize) -> &str {
        let at = self.objects[n] + format!("{n} 0 obj\n").len();
        let rest = &self.data[at..];
        let end = (0..rest.len()).find(|&i| rest[i..].starts_with(b"\nstream\n") || rest[i..].starts_with(b"\nendobj\n"));
        std::str::from_utf8(&rest[..end.unwrap()]).unwrap()
    }

    /// The data of a stream, as long as it says.
    fn stream(&self, n: usize) -> &[u8] {
        let text = self.text(n);
        let start = self.objects[n] + format!("{n} 0 obj\n").len() + text.len() + "\nstream\n".len();
        let length = match after(text, "/Length ").split([' ', '\n']).collect::<Vec<_>>()[..] {
            [object, "0", "R", ..] => self.text(object.parse().unwrap()).parse().unwrap(),
            ref direct => direct[0].parse::<usize>().unwrap(),
        };
        assert!(self.data[start + length..].starts_with(b"\nendstream\nendobj\n"), "object {n}'s length");
        &self.data[start..start + length]
    }

    fn sheets(&self) -> Vec<Sheet> {
        assert_eq!(self.text(1), "<< /Type /Catalog /Pages 2 0 R >>");
        let list = self.text(2);
        let kids = after(list, "/Kids [").split_once(']').unwrap().0;
        let kids: Vec<usize> = kids.split(" 0 R").map(str::trim).filter(|k| !k.is_empty()).map(|k| k.parse().unwrap()).collect();
        assert!(list.contains(&format!("/Type /Pages /Count {} ", kids.len())));
        kids.into_iter()
            .map(|n| {
                let text = self.text(n);
                assert!(text.starts_with("<< /Type /Page /Parent 2 0 R "), "{text}");
                let media = numbers(after(text, "/MediaBox [").split_once(']').unwrap().0);
                assert_eq!(media[..2], [0.0, 0.0]);
                let unit = text.split_once("/UserUnit ").map_or(1.0, |(_, u)| u.split_once(' ').unwrap().0.parse().unwrap());
                let drawing = std::str::from_utf8(self.stream(reference(text, "/Contents "))).unwrap();
                let place = numbers(drawing.strip_prefix("q ").unwrap().strip_suffix(" cm /Im0 Do Q").unwrap());
                let im = reference(text, "/XObject << /Im0 ");
                Sheet {
                    size: [media[2], media[3]],
                    unit,
                    place: place.try_into().unwrap(),
                    dict: self.text(im).to_string(),
                    data: self.stream(im).to_vec(),
                }
            })
            .collect()
    }
}

fn after<'a>(text: &'a str, key: &str) -> &'a str {
    text.split_once(key).unwrap_or_else(|| panic!("no {key} in {text}")).1
}

/// The object that `key` names.
fn reference(text: &str, key: &str) -> usize {
    after(text, key).split_once(" 0 R").unwrap().0.parse().unwrap()
}

fn numbers(text: &str) -> Vec<f64> {
    text.split(' ').map(|n| n.parse().unwrap()).collect()
}

/// The pixels of `/FlateDecode` data with PNG's row filters.
fn unpack(sheet: &Sheet, w: usize, h: usize) -> Vec<u8> {
    let parms = format!("/FlateDecode /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns {w} >>");
    assert!(sheet.dict.contains(&parms), "{}", sheet.dict);
    let raw = dfv_core::api::inflate_zlib(&sheet.data, h * (w * 3 + 1)).unwrap();
    assert_eq!(raw.len(), h * (w * 3 + 1));
    let mut out = vec![0u8; h * w * 3];
    for (y, row) in raw.chunks_exact(w * 3 + 1).enumerate() {
        for x in 0..w * 3 {
            let at = y * w * 3 + x;
            let left = if x >= 3 { out[at - 3] } else { 0 };
            let up = if y > 0 { out[at - w * 3] } else { 0 };
            let corner = if x >= 3 && y > 0 { out[at - w * 3 - 3] } else { 0 };
            let guess = match row[0] {
                0 => 0,
                1 => left,
                2 => up,
                3 => ((left as u16 + up as u16) / 2) as u8,
                4 => {
                    let p = left as i32 + up as i32 - corner as i32;
                    let far = [left, up, corner].map(|v| (p - v as i32).abs());
                    [left, up, corner][if far[0] <= far[1] && far[0] <= far[2] { 0 } else if far[1] <= far[2] { 1 } else { 2 }]
                }
                other => panic!("row filter {other}"),
            };
            out[at] = row[1 + x].wrapping_add(guess);
        }
    }
    out
}

// -- the tests ---------------------------------------------------------------

/// Pages of every kind in one document, each read back.
#[test]
fn several_pages() {
    let sizes = [(1, 1), (2, 3), (333, 211), (1, 999), (999, 1), (2001, 1503), (65_500, 9), (65_536, 2)];
    let pictures: Vec<Vec<u8>> = sizes.iter().map(|&(w, h)| picture(w, h)).collect();
    let (wide, other) = (profile(b"RGB ", 3144), profile(b"RGB ", 560));
    let ppi = [96.0, 300.0, 72.0, 254.0, 300.0, 300.0, 72.0, 100.0];
    let mut out = Cursor::new(Vec::new());
    let mut document = Document::begin(&mut out).unwrap();
    // Each picture as a JPEG and without loss, with a profile, the same one,
    // another, and none.
    let icc = [None, Some(&wide[..]), Some(&wide), Some(&other), None, Some(&other), Some(&wide), None];
    for i in 0..sizes.len() {
        let (w, h) = sizes[i];
        std::fs::write(folder().join(format!("pdf-{w}x{h}.rgb")), &pictures[i]).unwrap();
        for lossless in [false, true] {
            let page = Page { lossless, ppi: ppi[i], icc: icc[i], quality: 80, ..page(&pictures[i], w, h) };
            let r = document.page(&page);
            if w > 65_500 && !lossless {
                let Err(Refusal::Words(e)) = r else { panic!("{r:?}") };
                assert!(plain_words(&e, Doing::Save).contains("65,500 px on a side"));
            } else {
                r.unwrap();
            }
        }
    }
    document.finish().unwrap();
    let file = out.into_inner();
    std::fs::write(folder().join("several.pdf"), &file).unwrap();

    let pdf = Pdf::read(file);
    let mut sheets = pdf.sheets().into_iter();
    let mut profiles = Vec::new();
    for i in 0..sizes.len() {
        let (w, h) = sizes[i];
        for lossless in [false, true] {
            if w > 65_500 && !lossless {
                continue;
            }
            let sheet = sheets.next().unwrap();
            let start = format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace ");
            assert!(sheet.dict.starts_with(&start) && sheet.dict.contains(" /BitsPerComponent 8 "), "{}", sheet.dict);
            // As big as the picture is at its ppi, to a thousandth of a point,
            // and the page no smaller than readers take.
            let [pw, zero, none, ph, 0.0, 0.0] = sheet.place else { panic!("{:?}", sheet.place) };
            assert_eq!([zero, none], [0.0; 2]);
            for ((side, points), pixels) in sheet.size.into_iter().zip([pw, ph]).zip([w, h]) {
                assert!(points > 0.0 && side <= 14_400.0);
                assert!((points * sheet.unit - pixels as f64 * 72.0 / ppi[i]).abs() < 0.001 * sheet.unit, "{:?}", sheet.place);
                assert_eq!(side, points.max(3.0));
            }
            assert_eq!(sheet.unit > 1.0, w as f64 * 72.0 / ppi[i] > 14_400.0);
            if lossless {
                assert!(unpack(&sheet, w as usize, h as usize) == pictures[i], "{w} x {h}: other pixels");
            } else {
                assert!(sheet.dict.contains("/Filter /DCTDecode "));
                let page = Page { quality: 80, ..page(&pictures[i], w, h) };
                assert!(sheet.data == jpeg_file(&page, ppi[i]), "{w} x {h}: another JPEG");
            }
            match icc[i] {
                None => assert!(sheet.dict.contains("/ColorSpace /DeviceRGB ")),
                Some(icc) => {
                    let n = reference(&sheet.dict, "/ColorSpace [/ICCBased ");
                    assert!(pdf.text(n).starts_with("<< /N 3 /Alternate /DeviceRGB "));
                    assert!(pdf.stream(n) == icc);
                    profiles.push(n);
                }
            }
        }
    }
    assert!(sheets.next().is_none());
    // Each profile once, for as long as the pages share it.
    profiles.dedup();
    assert_eq!(profiles.len(), 3, "{profiles:?}");
}

/// The writer of one page, on any number of threads, and a profile that
/// speaks of other colours.
#[test]
fn one_page() {
    let (w, h) = (1501, 1207);
    let pixels = picture(w, h);
    for lossless in [false, true] {
        let grey = profile(b"GRAY", 400);
        let page = Page { lossless, icc: Some(&grey), ppi: 300.0, ..page(&pixels, w, h) };
        let files = [1, 2, 16].map(|threads| {
            let mut out = Cursor::new(Vec::new());
            extra::of("pdf").unwrap().write.unwrap()(&Page { threads, ..page }, &mut out).unwrap();
            out.into_inner()
        });
        assert!(files[0] == files[1] && files[1] == files[2]);
        let sheets = Pdf::read(files[0].clone()).sheets();
        assert_eq!((sheets.len(), sheets[0].size), (1, [360.24, 289.68]));
        assert!(sheets[0].dict.contains("/ColorSpace /DeviceRGB "));
    }
}

/// `jpeg` with a segment put in after its first two bytes.
fn with_segment(jpeg: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
    [&jpeg[..2], &[0xFF, marker], &(payload.len() as u16 + 2).to_be_bytes(), payload, &jpeg[2..]].concat()
}

/// EXIF that says only how the picture is turned.
fn turned(jpeg: &[u8], turn: u8) -> Vec<u8> {
    with_segment(jpeg, 0xE1, &[&b"Exif\0\0MM\0\x2A\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0"[..], &[turn, 0, 0, 0, 0, 0, 0]].concat())
}

/// A JPEG file put in as it is.
fn one_jpeg(file: &[u8]) -> Result<Sheet, Refusal> {
    let mut out = Cursor::new(Vec::new());
    let mut document = Document::begin(&mut out)?;
    document.jpeg(file, 96.0)?;
    document.finish()?;
    Ok(Pdf::read(out.into_inner()).sheets().remove(0))
}

/// Where a photo was taken, and all else a file says beside its picture, stays
/// out of the PDF; what its colours hang on goes in.
#[test]
fn a_jpeg_goes_in_without_its_details() {
    let pixels = picture(240, 160);
    // (Without a ppi, which the JPEG writer puts in EXIF.)
    let plain = jpeg_file(&Page { quality: 95, ..page(&pixels, 240, 160) }, 0.0);
    let icc = [&b"ICC_PROFILE\0\x01\x01"[..], &profile(b"RGB ", 300)].concat();
    let adobe = b"Adobe\0\x64\0\0\0\0\x01";
    // (`with_segment` puts each before those put in already.)
    let wanted = [(0xEE, &adobe[..]), (0xE2, &icc)].iter().fold(plain.clone(), |f, (m, p)| with_segment(&f, *m, p));
    let details: [(u8, &[u8]); 9] = [
        (0xFE, b"Taken at SECRET"),
        (0xED, b"Photoshop 3.0\08BIM SECRET"),
        (0xE0, b"JFXX\0\x13 SECRET"),
        (0xE2, b"MPF\0 SECRET"),
        (0xE1, b"http://ns.adobe.com/xmp/extension/\0 SECRET"),
        (0xE1, b"http://ns.adobe.com/xap/1.0/\0 SECRET"),
        (0xE3, b"Meta SECRET"),
        (0xEE, b"SECRET"),
        (0xEF, b"SECRET"),
    ];
    let mut file = details.iter().fold(wanted.clone(), |f, (m, p)| with_segment(&f, *m, p));
    file = turned(&file, 6);
    // What phones put after the picture: a second one with EXIF of its own, a film.
    file.extend(with_segment(&plain, 0xE1, b"Exif\0\0 SECRET"));
    file.extend(b"\0\0\0\x18ftypmp42 SECRET");
    let sheet = one_jpeg(&file).unwrap();
    assert!(sheet.data == wanted, "{} bytes, not {}", sheet.data.len(), wanted.len());
    assert_eq!(sheet.place, [0.0, -180.0, 120.0, 0.0, 0.0, 180.0]);
    assert!(sheet.dict.contains("/ICCBased"));
}

/// Details can stand between a progressive JPEG's scans, and in what JFIF's
/// segment holds beside the resolution: they are left out there too.
#[test]
fn details_in_odd_places_stay_out() {
    let details = [
        [&b"\xFF\xE1\0\x0E"[..], b"Exif\0\0SECRET"].concat(),
        b"\xFF\xFE\0\x08SECRET".to_vec(),
        // (With fill bytes before it, and what is in no segment behind it.)
        b"\xFF\xFF\xFF\xED\0\x08SECRETSECRET\xFF\0".to_vec(),
    ]
    .concat();
    let mut places = 0;
    for name in ["jpeg_progressive.jpg", "jpeg_progressive_422_even.jpg", "jpeg_cmyk_progressive.jpg", "jpeg_progressive_noise_420_no_eoi.jpg"] {
        let file = std::fs::read(fixture::dir().join(name)).unwrap();
        let plain = one_jpeg(&file).unwrap().data;
        let mut scan = read_header(&file).unwrap().scan;
        let mut with = file[..scan].to_vec();
        // Behind each scan's data, and behind each table that follows.
        loop {
            let walk = walk_scans(&file, scan);
            with.extend(&file[scan..walk.first_end]);
            let Some(marker) = walk.first_marker else { break };
            with.extend(&details);
            places += 1;
            let at = walk.first_end;
            if marker == 0xD9 {
                with.extend(&file[at..]);
                break;
            }
            scan = at + 2 + u16::from_be_bytes([file[at + 2], file[at + 3]]) as usize;
            with.extend(&file[at..scan]);
        }
        let got = one_jpeg(&with).unwrap().data;
        assert!(!got.windows(6).any(|w| w == b"SECRET"), "{name}");
        // (Its two fill bytes stay before the next marker, in a scan's data; all else is the same.)
        let without_fill = |b: &[u8]| b.iter().enumerate().filter(|(i, &x)| x != 0xFF || b.get(i + 1) != Some(&0xFF)).map(|(_, &x)| x).collect::<Vec<_>>();
        assert!(without_fill(&got) == without_fill(&plain), "{name}: {} bytes, not {}", got.len(), plain.len());
        // Another picture behind it, whether or not this one has its end.
        for first in [&file[..], file.strip_suffix(b"\xFF\xD9").unwrap_or(&file)] {
            let two = [first, b"\xFF\xD8", &details, &file[2..]].concat();
            assert!(one_jpeg(&two).unwrap().data == one_jpeg(first).unwrap().data, "{name}");
        }
        // One that the file's end cuts off.
        let cut = [&file[..file.len() - 2], b"\xFF\xE1\xFF\xFFExif\0\0SECRET"].concat();
        assert!(!one_jpeg(&cut).unwrap().data.windows(6).any(|w| w == b"SECRET"), "{name}");
    }
    assert!(places > 30, "{places}");

    let pixels = picture(240, 160);
    let plain = jpeg_file(&Page { quality: 95, ..page(&pixels, 240, 160) }, 0.0);
    assert_eq!(&plain[..11], b"\xFF\xD8\xFF\xE0\0\x10JFIF\0");
    // (Its last two bytes are the small picture's size: 4 x 1 pixels.)
    let small = [&plain[..4], &[0, 16 + 12], &plain[6..18], &[4, 1], b"SECRETSECRET", &plain[20..]].concat();
    assert!(one_jpeg(&small).unwrap().data == plain);
    let adobe = with_segment(&plain, 0xEE, b"Adobe\0\x64\0\0\0\0\x01SECRET");
    assert!(one_jpeg(&adobe).unwrap().data == with_segment(&plain, 0xEE, b"Adobe\0\x64\0\0\0\0\x01"));
}

/// The files of the fixtures that a PDF takes: their pictures are the same
/// ones as before, those of damaged files too.
#[test]
fn real_jpeg_files_keep_their_pictures() {
    let mut taken = 0;
    let mut shorter = 0;
    for entry in std::fs::read_dir(fixture::dir()).unwrap() {
        let path = entry.unwrap().path();
        if !path.extension().is_some_and(|e| e == "jpg" || e == "jpeg") {
            continue;
        }
        let file = std::fs::read(&path).unwrap();
        let Ok(sheet) = one_jpeg(&file) else { continue };
        let decode = |data: &[u8]| {
            let mut turbo = Turbo::new().unwrap();
            let f = turbo.header(data)?;
            let layout = match read_header(&file).unwrap().frame.unwrap().bands {
                1 => Layout::Grey,
                3 => Layout::Rgb,
                _ => Layout::Cmyk,
            };
            let pitch = f.width as usize * layout.channels();
            let mut out = vec![0; pitch * f.height as usize];
            let said = turbo.decode8(data, &mut out, pitch, layout)?;
            Ok::<_, String>((f, said, out))
        };
        assert!(decode(&sheet.data) == decode(&file), "{}: another picture", path.display());
        for name in [&b"Exif\0\0"[..], b"http://ns.adobe.com/", b"Photoshop 3.0"] {
            assert!(!sheet.data.windows(name.len()).any(|w| w == name), "{}", path.display());
        }
        taken += 1;
        shorter += (sheet.data.len() < file.len()) as u32;
    }
    println!("{taken} files, {shorter} of them with something left out");
    assert!(taken > 60 && shorter > 10, "{taken}, {shorter}");
}

/// A JPEG file is put in as it is, and stands upright.
#[test]
fn jpeg_files_as_they_are() {
    let (w, h) = (240u32, 160u32);
    let pixels = picture(w, h);
    // (No ppi in it: JFIF, so that the EXIF put in is its only one.)
    let plain = jpeg_file(&Page { quality: 95, ..page(&pixels, w, h) }, 0.0);
    let mut out = Cursor::new(Vec::new());
    let mut document = Document::begin(&mut out).unwrap();
    let files: Vec<Vec<u8>> = (0..=9).map(|turn| if turn == 0 { plain.clone() } else { turned(&plain, turn) }).collect();
    for file in &files {
        document.jpeg(file, 72.0).unwrap();
    }
    document.finish().unwrap();
    let file = out.into_inner();
    std::fs::write(folder().join("turned.pdf"), &file).unwrap();
    std::fs::write(folder().join("turned.jpg"), &plain).unwrap();
    std::fs::write(folder().join("turned.rgb"), &pixels).unwrap();

    let sheets = Pdf::read(file).sheets();
    assert_eq!(sheets.len(), files.len());
    for (turn, sheet) in sheets.iter().enumerate() {
        // (The turn is the page's now, and the EXIF that said it is gone.)
        assert!(sheet.data == plain, "turn {turn}");
        let [a, b, c, d, e, f] = sheet.place;
        let [pw, ph] = sheet.size;
        assert_eq!([pw, ph], if (5..=8).contains(&turn) { [160.0, 240.0] } else { [240.0, 160.0] });
        // Where the stored picture's first pixel and the end of its first row
        // go: EXIF 2.32, "Orientation". (The square's 0, 1 and 1, 1.)
        let at = |x: f64, y: f64| (a * x + c * y + e, b * x + d * y + f);
        let (left_top, right_top, left_low, right_low) = ((0.0, ph), (pw, ph), (0.0, 0.0), (pw, 0.0));
        let want = match turn {
            2 => (right_top, left_top),
            3 => (right_low, left_low),
            4 => (left_low, right_low),
            5 => (left_top, left_low),
            6 => (right_top, right_low),
            7 => (right_low, right_top),
            8 => (left_low, left_top),
            _ => (left_top, right_top),
        };
        assert_eq!((at(0.0, 1.0), at(1.0, 1.0)), want, "turn {turn}");
        // The rest follows: no slant, and the whole page.
        let far = (left_top.0 + right_low.0 - at(0.0, 1.0).0, left_top.1 + right_low.1 - at(0.0, 1.0).1);
        assert_eq!(at(1.0, 0.0), far, "turn {turn}");
    }
}

/// The colours a JPEG file speaks of, from its header alone, and the kinds
/// that PDF doesn't take.
#[test]
fn kinds_of_jpeg() {
    let jpeg = |sof: u8, bits: u8, bands: u8| {
        let mut frame = vec![bits, 0, 7, 0, 5, bands];
        frame.extend((1..=bands).flat_map(|c| [c, 0x11, 0]));
        let bare = with_segment(&[0xFF, 0xD8, 0xFF, 0xDA, 0, 3, 0, 0xFF, 0xD9], sof, &frame);
        bare
    };
    let put = |file: &[u8]| -> Result<Pdf, Refusal> {
        let mut out = Cursor::new(Vec::new());
        let mut document = Document::begin(&mut out)?;
        document.jpeg(file, 96.0)?;
        document.finish()?;
        Ok(Pdf::read(out.into_inner()))
    };
    let adobe = b"Adobe\0\x64\0\0\0\0\x02";
    let icc = |space| [&b"ICC_PROFILE\0\x01\x01"[..], &profile(space, 300)].concat();
    let cases = [
        (jpeg(0xC0, 8, 1), "/DeviceGray", false),
        (jpeg(0xC1, 8, 3), "/DeviceRGB", false),
        (jpeg(0xC2, 8, 4), "/DeviceCMYK", false),
        (with_segment(&jpeg(0xC0, 8, 4), 0xEE, adobe), "/DeviceCMYK", true),
        (with_segment(&jpeg(0xC0, 8, 1), 0xE2, &icc(b"GRAY")), "[/ICCBased 3 0 R]", false),
        (with_segment(&jpeg(0xC0, 8, 4), 0xE2, &icc(b"CMYK")), "[/ICCBased 3 0 R]", false),
        (with_segment(&jpeg(0xC0, 8, 3), 0xE2, &icc(b"GRAY")), "/DeviceRGB", false),
    ];
    for (n, (file, colour, upside_down)) in cases.into_iter().enumerate() {
        let sheet = put(&file).unwrap_or_else(|e| panic!("{n}: {e:?}")).sheets().remove(0);
        assert!(sheet.data == file);
        assert!(sheet.dict.contains(&format!("/Width 5 /Height 7 /ColorSpace {colour} ")), "{n}: {}", sheet.dict);
        assert_eq!(sheet.dict.contains("/Decode [1 0 1 0 1 0 1 0]"), upside_down, "{n}: {}", sheet.dict);
    }
    for file in [jpeg(0xC3, 8, 3), jpeg(0xC1, 12, 3), jpeg(0xC9, 8, 3), jpeg(0xC0, 8, 2), b"\x89PNG".to_vec(), vec![]] {
        let r = put(&file);
        let Err(Refusal::Words(e)) = r else { panic!("taken") };
        assert!(e.reason.starts_with("This JPEG can't be put in a PDF as it is: "), "{}", e.reason);
    }
}

/// `cargo test --release -p dfv_engine --test export_pdf -- --ignored --nocapture speed`
/// (DFV_RAW as in export_extra.rs)
#[test]
#[ignore = "a measurement"]
fn speed() {
    let (pixels, w, h) = match std::env::var("DFV_RAW") {
        Ok(v) => {
            let mut v = v.split(';');
            let pixels = std::fs::read(v.next().unwrap()).unwrap();
            (pixels, v.next().unwrap().parse().unwrap(), v.next().unwrap().parse().unwrap())
        }
        Err(_) => (picture(5202, 3464), 5202, 3464),
    };
    let write = extra::of("pdf").unwrap().write.unwrap();
    let part = folder().join("speed.pdf.part");
    println!("{w} x {h}; medians of 9, ms: to memory, to a file; the JPEG writer's file");
    for lossless in [false, true] {
        for threads in [1, 2, 16] {
            let page = Page { threads, lossless, ..page(&pixels, w, h) };
            let mut size = 0;
            let mut t = [(); 3].map(|_| Vec::new());
            for _ in 0..9 {
                let mut out = Cursor::new(Vec::new());
                let mut clock = Instant::now();
                let mut lap = |t: &mut Vec<f64>| {
                    t.push(clock.elapsed().as_secs_f64() * 1e3);
                    clock = Instant::now();
                };
                write(&page, &mut out).unwrap();
                lap(&mut t[0]);
                extra::save(&part, "pdf", &page).unwrap();
                lap(&mut t[1]);
                jpeg::write(&part, &page.plain().unwrap(), 90, (1, 1), None, 96.0, threads, page.cancel).unwrap();
                lap(&mut t[2]);
                size = out.into_inner().len();
            }
            t.iter_mut().for_each(|t| t.sort_by(f64::total_cmp));
            println!(
                "lossless {lossless:<5} threads {threads:>2}: {:.1} {:.1}; {:.1}; {:.1} MB",
                t[0][4], t[1][4], t[2][4], size as f64 / 1e6
            );
        }
    }
    let _ = std::fs::remove_file(&part);

    // A JPEG file put in as it is.
    let file = jpeg_file(&Page { quality: 95, ..page(&pixels, w, h) }, 300.0);
    let mut t = Vec::new();
    for _ in 0..9 {
        let clock = Instant::now();
        let mut out = Cursor::new(Vec::with_capacity(file.len() + 9999));
        let mut document = Document::begin(&mut out).unwrap();
        document.jpeg(&file, 300.0).unwrap();
        document.finish().unwrap();
        t.push(clock.elapsed().as_secs_f64() * 1e3);
    }
    t.sort_by(f64::total_cmp);
    println!("a JPEG file of {:.1} MB: {:.1}", file.len() as f64 / 1e6, t[4]);
}
