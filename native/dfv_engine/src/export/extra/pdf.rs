//! PDF 1.7: a picture a page, each page as big as the picture at its ppi.
//! A page holds a JPEG (written here, or a JPEG file's own, without its EXIF)
//! or, without loss, the zlib stream that dfv_core's PNG writer makes: a PDF
//! reads PNG's row filters itself. F15 makes one document of many files with
//! this.
//!
//! The parts of the file, all in plain text but the pictures' data:
//! - objects 1 and 2, the catalogue and the list of pages, written last;
//! - for each page its picture (with the profile before it, once for pages
//!   that share one), the picture's length, what draws it, and the page;
//! - the table of where every object begins, and where the table is.

use std::cell::Cell;
use std::fmt::{self, Write as _};
use std::io::{self, Write};
use std::ops::Range;
use std::path::Path;

use dfv_core::api::{self, CoreError};

use super::pnm::{start, Picture};
use super::{io_refusal, write_part, Out, Page};
use crate::error::{Error, ErrorKind};
use crate::export::formats::{check_size, save, PNG_EFFORT};
use crate::export::geometry::View;
use crate::export::{jpeg, target, Refusal};
use crate::jpeg::segments::{read_header, segments};

pub const READY: bool = true;

/// The longest side of a page in points (1/72 inch) that readers have to
/// take; a longer page counts in bigger units (`/UserUnit`).
const SIDE_MAX: f64 = 14_400.0;
/// The shortest side that Adobe's readers take. A smaller picture lies in the
/// corner of a page this big.
const SIDE_MIN: f64 = 3.0;
/// The table of objects has ten digits for where one begins.
const SIZE_MAX: u64 = 10_000_000_000;

/// A document of one page.
pub fn write(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let mut document = Document::begin(out)?;
    document.page(page)?;
    document.finish()
}

/// A document of one page that is the JPEG file `jpeg` as it is, written to the
/// `.part` file: whether it is, or its pixels have to be a page
/// (`Document::jpeg`), as those of one in ink do that is wanted in sRGB.
/// `turn`: what the picture is taken to be stored as, whatever its EXIF says.
pub(in crate::export) fn of_jpeg(part: &Path, jpeg: &[u8], turn: u8, ppi: f64, srgb: bool) -> Result<bool, Refusal> {
    let mut taken = false;
    let written = write_part(part, |out| {
        let mut document = Document::begin(out)?;
        taken = document.jpeg_if_it_can(jpeg, turn, ppi, srgb)?;
        document.finish()
    });
    if written.is_ok() && !taken {
        target::remove(part);
    }
    written.map(|()| taken)
}

/// A document written page by page, so that only one picture is held at a time.
pub struct Document<'a> {
    out: Box<dyn Out + 'a>,
    /// Bytes written, and the text that comes after them.
    at: u64,
    text: String,
    /// Where each object begins, that of object 1 first.
    objects: Vec<u64>,
    /// The pages' objects.
    pages: Vec<usize>,
    /// The last profile put in, and its object.
    profile: Option<(Vec<u8>, usize)>,
}

impl<'a> Document<'a> {
    pub fn begin(out: impl Out + 'a) -> Result<Document<'a>, Refusal> {
        Document::begin_in(Box::new(out))
    }

    fn begin_in(mut out: Box<dyn Out + 'a>) -> Result<Document<'a>, Refusal> {
        // (Four bytes over 127 tell those who look that this is no text.)
        start(&mut *out, b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n")?;
        let mut document =
            Document { out, at: 0, text: String::new(), objects: vec![0; 2], pages: Vec::new(), profile: None };
        document.flush()?;
        Ok(document)
    }

    /// Add a page: as a JPEG of `page.quality`, or exact with `page.lossless`.
    pub fn page(&mut self, page: &Page) -> Result<(), Refusal> {
        self.page_of(page, &mut |out| data(page, out))
    }

    /// `page`, with what its picture is when it is made (`data`).
    pub(in crate::export) fn page_of(&mut self, page: &Page, data: &mut dyn FnMut(&mut dyn Out) -> Result<(), Refusal>) -> Result<(), Refusal> {
        // (Which refuses a picture without pixels.)
        Picture::of(page, false)?;
        let v = page.plain()?;
        let (width, height) = (v.w, v.h);
        let filter = if page.lossless {
            format!(
                "/FlateDecode /DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns {width} >>"
            )
        } else {
            check_size(save("pdf").expect("a save format"), width as u64, height as u64, Some(false)).map_err(Refusal::Words)?;
            "/DCTDecode".into()
        };
        let colour = self.colour(page.icc, 3)?;
        self.picture((width, height), 1, page.ppi, &colour, &filter, data)
    }

    /// Add a page that is a JPEG file already, its picture as it is
    /// (`picture_alone`). It is shown upright and in its own colours. Refused,
    /// in words, when it is of a kind PDF doesn't take (its pixels can be a
    /// page all the same).
    pub fn jpeg(&mut self, jpeg: &[u8], ppi: f64) -> Result<(), Refusal> {
        self.jpeg_stored_as(jpeg, None, ppi)
    }

    /// `jpeg` for a file whose picture is stored as `turn` says, whatever its EXIF does.
    /// False: its pixels have to be a page, and nothing is changed.
    pub(in crate::export) fn jpeg_if_it_can(&mut self, jpeg: &[u8], turn: u8, ppi: f64, srgb: bool) -> Result<bool, Refusal> {
        let ink = || read_header(jpeg).is_ok_and(|head| head.frame.is_none_or(|f| f.bands == 4));
        if srgb && ink() {
            return Ok(false);
        }
        match self.jpeg_stored_as(jpeg, Some(turn), ppi) {
            Err(Refusal::Words(e)) if e.kind == ErrorKind::Value => Ok(false),
            r => r.map(|()| true),
        }
    }

    fn jpeg_stored_as(&mut self, jpeg: &[u8], turn: Option<u8>, ppi: f64) -> Result<(), Refusal> {
        let words = |why: String| Refusal::Words(Error::value(format!("This JPEG can't be put in a PDF as it is: {why}.")));
        let head = read_header(jpeg).map_err(|e| words(e.words().into()))?;
        let frame = head.frame.ok_or_else(|| words("it holds no picture".into()))?;
        let (width, height, bands) = (frame.width, frame.height, frame.bands);
        if !matches!(frame.sof, 0xC0..=0xC2) || frame.precision != 8 || !matches!(bands, 1 | 3 | 4) || width == 0 || height == 0 {
            return Err(words(format!("SOF{}, {} bits, {bands} channels", frame.sof - 0xC0, frame.precision)));
        }
        let colour = self.colour(head.facts.icc.as_deref(), bands)?;
        // Adobe's programs store ink upside down, and mark the file as theirs.
        let inks = if bands == 4 && head.facts.adobe_transform.is_some() { " /Decode [1 0 1 0 1 0 1 0]" } else { "" };
        let filter = format!("/DCTDecode{inks}");
        self.picture((width, height), turn.unwrap_or(head.facts.turn), ppi, &colour, &filter, &mut |out| {
            picture_alone(jpeg, head.scan).into_iter().try_for_each(|piece| start(out, piece))
        })
    }

    /// The list of pages and the table that ends the file.
    pub fn finish(mut self) -> Result<(), Refusal> {
        self.objects[0] = self.end();
        self.put(format_args!("1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n"));
        self.objects[1] = self.end();
        self.put(format_args!("2 0 obj\n<< /Type /Pages /Count {} /Kids [", self.pages.len()));
        for page in std::mem::take(&mut self.pages) {
            self.put(format_args!("{page} 0 R\n"));
        }
        self.put(format_args!("] >>\nendobj\n"));
        let table = self.end();
        let size = self.objects.len() + 1;
        self.put(format_args!("xref\n0 {size}\n0000000000 65535 f \n"));
        for at in std::mem::take(&mut self.objects) {
            self.put(format_args!("{at:010} 00000 n \n"));
        }
        self.put(format_args!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n"));
        self.flush()?;
        self.out.flush().map_err(io_refusal)
    }

    #[inline(never)]
    fn put(&mut self, text: fmt::Arguments) {
        self.text.write_fmt(text).expect("a String takes everything");
    }

    /// Where the next byte goes.
    fn end(&self) -> u64 {
        self.at + self.text.len() as u64
    }

    /// Write the text, and see how long the file is.
    fn flush(&mut self) -> Result<(), Refusal> {
        start(&mut *self.out, self.text.as_bytes())?;
        self.text.clear();
        self.at = self.out.stream_position().map_err(io_refusal)?;
        if self.at >= SIZE_MAX {
            let words = "A PDF can't be bigger than 10 GB. Put fewer pictures in it, or save them as JPEG.";
            return Err(Refusal::Words(Error::value(words)));
        }
        Ok(())
    }

    /// Begin the next object; its number.
    fn object(&mut self) -> usize {
        self.objects.push(self.end());
        let number = self.objects.len();
        self.put(format_args!("{number} 0 obj\n"));
        number
    }

    /// The colours of `bands` channels, as a picture names them: those of
    /// `icc`, put in as an object, when it speaks of that many.
    fn colour(&mut self, icc: Option<&[u8]>, bands: u8) -> Result<String, Refusal> {
        let (plain, space): (&str, &[u8]) = match bands {
            1 => ("/DeviceGray", b"GRAY"),
            4 => ("/DeviceCMYK", b"CMYK"),
            _ => ("/DeviceRGB", b"RGB "),
        };
        let Some(icc) = icc.filter(|icc| icc.get(16..20) == Some(space)) else { return Ok(plain.into()) };
        let number = match &self.profile {
            Some((last, number)) if last == icc => *number,
            _ => {
                let number = self.object();
                self.put(format_args!("<< /N {bands} /Alternate {plain} /Length {} >>\nstream\n", icc.len()));
                self.flush()?;
                start(&mut *self.out, icc)?;
                self.flush()?;
                self.put(format_args!("\nendstream\nendobj\n"));
                self.profile = Some((crate::room::copied(icc).map_err(|_| Refusal::Words(Error::memory(crate::messages::NO_MEMORY_SAVE)))?, number));
                number
            }
        };
        Ok(format!("[/ICCBased {number} 0 R]"))
    }

    /// The page of a picture that `data` writes, `width` x `height` pixels
    /// that EXIF's `turn` puts upright.
    fn picture(
        &mut self,
        (width, height): (u32, u32),
        turn: u8,
        ppi: f64,
        colour: &str,
        filter: &str,
        data: &mut dyn FnMut(&mut dyn Out) -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let picture = self.object();
        // (The length is the next object: it isn't known yet.)
        self.put(format_args!(
            "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace {colour} \
             /BitsPerComponent 8 /Filter {filter} /Length {} 0 R >>\nstream\n",
            picture + 1
        ));
        self.flush()?;
        let from = self.at;
        data(&mut *self.out)?;
        self.flush()?;
        let length = self.at - from;
        self.put(format_args!("\nendstream\nendobj\n"));
        self.object();
        self.put(format_args!("{length}\nendobj\n"));

        let (across, down) = if turn >= 5 { (height, width) } else { (width, height) };
        // (Without a ppi, a pixel is a point.)
        let ppi = if ppi > 0.0 { ppi } else { 72.0 };
        let points = |pixels: u32| pixels as f64 * 72.0 / ppi;
        let unit = (points(across.max(down)) / SIDE_MAX).ceil().max(1.0);
        // (Never nothing.)
        let [w, h] = [across, down].map(|pixels| (points(pixels) / unit).max(1e-4));
        // The picture is drawn on the square from 0, 0 to 1, 1, its first row
        // on top, which these six numbers put on the page: times its width,
        // height, width, height, width and height.
        let turns: [[i8; 6]; 8] = [
            [1, 0, 0, 1, 0, 0],
            [-1, 0, 0, 1, 1, 0],
            [-1, 0, 0, -1, 1, 1],
            [1, 0, 0, -1, 0, 1],
            [0, -1, -1, 0, 1, 1],
            [0, -1, 1, 0, 0, 1],
            [0, 1, 1, 0, 0, 0],
            [0, 1, -1, 0, 1, 0],
        ];
        let mut content = String::from("q ");
        for (sign, side) in turns[(turn - 1) as usize].into_iter().zip([w, h, w, h, w, h]) {
            content += &format!("{:.4} ", sign as f64 * side);
        }
        content += "cm /Im0 Do Q";
        let drawing = self.object();
        self.put(format_args!("<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n", content.len()));
        let page = self.object();
        let [w, h] = [w, h].map(|side| side.max(SIDE_MIN));
        self.put(format_args!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w:.4} {h:.4}] /UserUnit {unit} /Contents {drawing} 0 R \
             /Resources << /XObject << /Im0 {picture} 0 R >> >> >>\nendobj\n"
        ));
        self.pages.push(page);
        Ok(())
    }
}

/// The pieces of a JPEG file that its picture is made of. A PDF keeps no EXIF,
/// XMP or IPTC (6.2), which say where a photo was taken, so they are left out,
/// wherever they stand (some do between a progressive one's scans), as are
/// comments, other programs' segments, the small picture that JFIF's may hold, and
/// what comes after the picture: phones put a second one there, with EXIF of its
/// own, or a film.
/// `scan`: where the first scan's data begins.
fn picture_alone(jpeg: &[u8], scan: usize) -> Vec<&[u8]> {
    // Frames, tables and scans.
    let of_the_picture = |marker| matches!(marker, 0xC0..=0xC7 | 0xC9..=0xCF | 0xDA..=0xDD);
    let mut pieces = vec![&jpeg[..2]];
    for s in segments(&jpeg[..scan]).unwrap_or_default() {
        let said = &jpeg[s.start..s.end];
        match s.marker {
            // What the colours hang on.
            0xE0 if said.starts_with(b"JFIF\0") && said.len() >= 14 => {
                pieces.extend([&b"\xFF\xE0\0\x10"[..], &said[..12], &[0, 0]]);
            }
            0xEE if said.starts_with(b"Adobe") && said.len() >= 12 => pieces.extend([&b"\xFF\xEE\0\x0E"[..], &said[..12]]),
            0xE2 if said.starts_with(b"ICC_PROFILE") => pieces.push(&jpeg[s.start - 4..s.end]),
            marker if of_the_picture(marker) => pieces.push(&jpeg[s.start - 4..s.end]),
            _ => {}
        }
    }
    // From here on in ranges, one for what follows on another.
    let mut kept: Vec<Range<usize>> = Vec::new();
    let mut keep = |from: usize, to: usize| match kept.last_mut() {
        Some(last) if last.end == from => last.end = to,
        _ => kept.push(from..to),
    };
    let (mut at, mut data) = (scan, true);
    loop {
        // (What stands between two segments, and in no scan, isn't the picture's.)
        let p = next_marker(jpeg, at).unwrap_or(jpeg.len());
        if data {
            keep(at, p);
        }
        let Some(&marker) = jpeg.get(p + 1) else { break };
        let long = match (marker, jpeg.get(p + 2..p + 4)) {
            (0xD9 | 0x01, _) => 0,
            // (The next picture, where this one's end is missing.)
            (0xD8, _) => break,
            (_, Some(&[a, b])) if (a, b) > (0, 1) => u16::from_be_bytes([a, b]) as usize,
            _ => break,
        };
        // (One that the file's end cuts off is as good as none, and may say anything.)
        let next = p + 2 + long;
        if next > jpeg.len() {
            break;
        }
        if marker == 0xD9 || of_the_picture(marker) {
            keep(p, next);
        }
        if marker == 0xD9 {
            break;
        }
        (at, data) = (next, marker == 0xDA);
    }
    pieces.extend(kept.into_iter().map(|r| &jpeg[r]));
    pieces
}

/// Where the next marker is in `jpeg` from `at` on, in or behind a scan's data.
fn next_marker(jpeg: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let p = at + jpeg.get(at..)?.iter().position(|&b| b == 0xFF)?;
        at = match jpeg.get(p + 1)? {
            0x00 | 0xD0..=0xD7 => p + 2,
            0xFF => p + 1,
            _ => return Some(p),
        };
    }
}

/// The picture of a page, as it is in the document.
pub(in crate::export) fn data(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let v = page.plain()?;
    if page.lossless { exact(page, &v, out) } else { encode(page, &v, out) }
}

/// The pixels as a JPEG, the file that `jpeg::write` makes (at 4:4:4, without
/// the profile, which the PDF holds).
fn encode(page: &Page, v: &View, out: &mut dyn Out) -> Result<(), Refusal> {
    let high = v.h as f64;
    let told = |x| (page.rows_done)((high * x) as u32);
    let times = &mut jpeg::Times::default();
    jpeg::encode(out, v, page.quality.clamp(1, 100), 1, 1, None, page.ppi, &[], page.threads.max(1), page.cancel, times, &told)
        .map(drop)
        .map_err(|stop| jpeg::refusal(stop, page.cancel))
}

/// The pixels without loss: the zlib stream of the PNG that dfv_core writes.
fn exact(page: &Page, v: &View, out: &mut dyn Out) -> Result<(), Refusal> {
    // The PNG writer's own rule for how many rows are packed at a time.
    let rows = 128 * ((4 << 20) / (v.w as usize * 3 * 128)).clamp(1, 32) as u32;
    let done = Cell::new(0);
    let mut data = PngData {
        out,
        skip: 8,
        head: Vec::with_capacity(8),
        left: 0,
        wanted: false,
        packed: &|| {
            done.set(v.h.min(done.get() + rows));
            (page.rows_done)(done.get());
        },
        failed: None,
    };
    let threads = page.threads.clamp(1, i32::MAX as usize) as i32;
    // (Filter 5 and codec 0: what a PNG file is written with.)
    let r = api::png_write(
        &mut data, v.data, v.stride, v.w, v.h, None, 0.0, 5, 0, PNG_EFFORT as i32, rows, threads, page.cancel,
    );
    match (r, data.failed) {
        (Ok(_), _) => Ok(()),
        (Err(_), Some(e)) => Err(io_refusal(e)),
        (Err(e), None) => Err(core_refusal(e)),
    }
}

/// What a refusal of dfv_core's means here.
fn core_refusal(e: CoreError) -> Refusal {
    match e.code {
        dfv_core::CANCELLED => Refusal::Cancelled,
        dfv_core::ERR_MEMORY => Refusal::Words(Error::memory(e.message)),
        _ => Refusal::Words(Error::value(e.message)),
    }
}

/// Takes in a PNG file and hands on what its IDAT chunks hold.
struct PngData<'a> {
    out: &'a mut dyn Out,
    /// Bytes to leave out before the next chunk: the signature, a checksum.
    skip: usize,
    /// The next chunk's length and name, as far as they have come.
    head: Vec<u8>,
    /// Bytes to come of this chunk, and whether it is an IDAT.
    left: usize,
    wanted: bool,
    /// Called after each IDAT.
    packed: &'a dyn Fn(),
    /// Why `out` failed: the PNG writer keeps only the words.
    failed: Option<io::Error>,
}

impl Write for PngData<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut rest = buf;
        while !rest.is_empty() {
            let part;
            if self.skip > 0 {
                (part, rest) = rest.split_at(self.skip.min(rest.len()));
                self.skip -= part.len();
            } else if self.left > 0 {
                (part, rest) = rest.split_at(self.left.min(rest.len()));
                self.left -= part.len();
                if self.wanted {
                    if let Err(e) = self.out.write_all(part) {
                        let words = io::Error::other(e.to_string());
                        self.failed = Some(e);
                        return Err(words);
                    }
                }
                if self.left == 0 {
                    self.skip = 4;
                    if self.wanted {
                        (self.packed)();
                    }
                }
            } else {
                (part, rest) = rest.split_at((8 - self.head.len()).min(rest.len()));
                self.head.extend(part);
                if let [a, b, c, d, ref name @ ..] = self.head[..] {
                    if name.len() == 4 {
                        self.left = u32::from_be_bytes([a, b, c, d]) as usize;
                        self.wanted = name == b"IDAT";
                        self.skip = if self.left == 0 { 4 } else { 0 };
                        self.head.clear();
                    }
                }
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
