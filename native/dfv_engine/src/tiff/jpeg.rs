//! JPEG inside a TIFF (compression 7, and old-style 6 when its pieces are
//! whole JPEG streams), as Python's `_tiff_plan` reads it: tifffile's
//! `TiffPage.decode` hands each strip or tile alone to imagecodecs'
//! `jpeg_decode` (libjpeg-turbo), and here zune-jpeg (the vendored copy,
//! libjpeg's IDCT and colour) decodes it, within the JPEG limit of 2 levels.
//!
//! What Python does, and so what is done here:
//! - **No JPEGTables.** `_tiff_plan` calls `page.decode(data, i)`, which
//!   passes no `jpegtables`, so a piece is decoded with its own tables
//!   only. The tag is never read: a piece without its quantisation tables
//!   is libjpeg's "Quantization table 0x.. was not defined" error, a piece
//!   without Huffman tables gets libjpeg-turbo's standard ones (tables 0
//!   and 1, as for Motion JPEG). Python's next readers (libvips, or the
//!   whole-TIFF read, which do use the tag) read the file when
//!   the first piece fails.
//! - **Colour** (tifffile's `jpeg_decode_colorspace`): an RGB page with no
//!   ExtraSamples whose first piece has no JFIF marker at byte 6 is decoded
//!   as RGB components, whatever its markers say; otherwise libjpeg-turbo's
//!   own guess, piece by piece (JFIF, then Adobe's transform, then the
//!   component ids). zune is told the answer (`dfv_set_input_colorspace`).
//! - **Shape** (tifffile's `reshape`): a strip may decode taller than its
//!   rows (the rows past them are dropped); anything else that is not
//!   exactly the piece's size is refused here.
//! - **Damage**: libjpeg-turbo draws over most damage without an error
//!   (imagecodecs passes its warnings by), and the Python engine shows that
//!   picture with no warning. zune-jpeg can't promise to draw it the same
//!   way, so a piece that is not clean (no end marker right after its one
//!   scan, an interval `dfv_core`'s Huffman check finds bad, a zune error,
//!   anything unusual in its header: progressive and arithmetic-coded
//!   pieces too) is decoded by libjpeg-turbo itself ([`turbo_piece`],
//!   TurboJPEG; P5-7, PHASE5_DESIGN 4.8), as imagecodecs decodes it: its
//!   pixels are Python's, and what it refuses is the damaged-piece text
//!   (`tiff/mod.rs`). Only what libjpeg surely refuses before decoding (no
//!   data, no SOI, no image, a missing quantisation table) is refused here
//!   without asking it.

use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_jpeg::JpegDecoder;

use crate::jpeg::segments::{segments, WalkError};
use crate::jpeg::two_stage::ALONE_ROWS;
use crate::jpeg::whole::{mcu_count, options, walk_scans, zune_words};

/// How an error of zune-jpeg's road begins when libjpeg-turbo may decode
/// the piece after all (to pixels zune can't promise to match): [`decode`]
/// then asks libjpeg-turbo ([`turbo_piece`]).
const UNSURE: &str = "a JPEG piece libjpeg-turbo may draw differently";

/// How the pieces of a page are decoded, decided once from the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JpegPage {
    /// Components a piece must have: 1 (MinIsBlack) or 3 (RGB).
    pub bands: u8,
    /// tifffile's `colorspace=RGB`: the components are R, G and B.
    pub force_rgb: bool,
    /// Tiles (each exactly its tile's size) rather than strips.
    pub tiled: bool,
}

fn unsure(why: &str) -> String {
    format!("{UNSURE} ({why})")
}

/// What a piece's header says.
#[derive(Debug)]
struct Head {
    width: u32,
    height: u32,
    /// (h, v) sampling per component.
    sampling: Vec<(u8, u8)>,
    /// Where the scan's data starts.
    scan: usize,
    /// The DRI's interval (0: none).
    restart: u16,
    /// A Huffman table 0 or 1 the scan uses and the piece does not define.
    standard_tables: bool,
    /// libjpeg's colour for three components: YCbCr (else RGB).
    ycc: bool,
}

/// Walk a piece's header as libjpeg would before decoding it.
fn head(data: &[u8], page: JpegPage) -> Result<Head, String> {
    if data.is_empty() {
        return Err("Empty input file".into());
    }
    if data.len() < 2 {
        return Err(unsure("one byte"));
    }
    if data[..2] != [0xFF, 0xD8] {
        return Err(format!("Not a JPEG file: starts with 0x{:02x} 0x{:02x}", data[0], data[1]));
    }
    let segs = match segments(data) {
        Ok(s) => s,
        Err(WalkError::NoImageData) => return Err("JPEG datastream contains no image".into()),
        Err(e) => return Err(unsure(e.words())),
    };
    let bad = |what: &str| Err(unsure(what));
    let mut frame: Option<(u32, u32, Vec<(u8, u8, u8, u8)>)> = None; // (w, h, [(id, h, v, tq)])
    let mut quant = [false; 4];
    let mut huff = [[false; 4]; 2]; // [DC, AC][table]
    let (mut jfif, mut adobe, mut restart) = (false, None::<u8>, 0u16);
    let mut scan: Option<Vec<(u8, u8, u8)>> = None; // (id, td, ta)
    for s in &segs {
        let p = &data[s.start..s.end];
        match s.marker {
            0xC0 | 0xC1 => {
                if frame.is_some() || p.len() < 6 {
                    return bad("a second or short frame header");
                }
                let n = p[5] as usize;
                if p[0] != 8 || p.len() != 6 + 3 * n {
                    return bad("not an 8-bit frame");
                }
                let comps = (0..n).map(|c| (p[6 + 3 * c], p[7 + 3 * c] >> 4, p[7 + 3 * c] & 15, p[8 + 3 * c])).collect();
                frame = Some((u16::from_be_bytes([p[3], p[4]]) as u32, u16::from_be_bytes([p[1], p[2]]) as u32, comps));
            }
            0xC2..=0xCF if !matches!(s.marker, 0xC4 | 0xC8 | 0xCC) => return bad("not a sequential Huffman frame"),
            0xDB => {
                let mut i = 0;
                while i < p.len() {
                    let (pq, tq) = (p[i] >> 4, (p[i] & 15) as usize);
                    let n = 64 * (pq as usize + 1);
                    if pq > 1 || tq > 3 || i + 1 + n > p.len() {
                        return bad("an odd quantisation table");
                    }
                    quant[tq] = true;
                    i += 1 + n;
                }
            }
            0xC4 => {
                let mut i = 0;
                while i < p.len() {
                    let (tc, th) = ((p[i] >> 4) as usize, (p[i] & 15) as usize);
                    if tc > 1 || th > 3 || i + 17 > p.len() {
                        return bad("an odd Huffman table");
                    }
                    let n: usize = p[i + 1..i + 17].iter().map(|&c| c as usize).sum();
                    if n > 256 || i + 17 + n > p.len() {
                        return bad("an odd Huffman table");
                    }
                    huff[tc][th] = true;
                    i += 17 + n;
                }
            }
            0xDD => {
                if p.len() != 2 {
                    return bad("an odd restart interval");
                }
                restart = u16::from_be_bytes([p[0], p[1]]);
            }
            0xE0 => jfif |= p.len() >= 14 && p.starts_with(b"JFIF\0"),
            0xEE if p.len() >= 12 && p.starts_with(b"Adobe") => adobe = Some(p[11]),
            0xDA => {
                let n = *p.first().unwrap_or(&0) as usize;
                if n == 0 || p.len() != 4 + 2 * n || p[1 + 2 * n..] != [0, 63, 0] {
                    return bad("not a baseline scan header");
                }
                scan = Some((0..n).map(|c| (p[1 + 2 * c], p[2 + 2 * c] >> 4, p[2 + 2 * c] & 15)).collect());
            }
            _ => {}
        }
    }
    let Some((width, height, comps)) = frame else { return bad("no frame header before the scan") };
    let scan_comps = scan.expect("the walk ends at the scan header");
    // One scan holding every component, in the frame's order.
    if comps.len() != page.bands as usize
        || scan_comps.len() != comps.len()
        || scan_comps.iter().zip(&comps).any(|(s, c)| s.0 != c.0)
        || comps.iter().enumerate().any(|(k, c)| comps[..k].iter().any(|o| o.0 == c.0))
    {
        return bad("not one scan holding the page's components");
    }
    if comps.iter().any(|c| !(1..=4).contains(&c.1) || !(1..=4).contains(&c.2)) {
        return bad("odd sampling factors");
    }
    if width == 0 || height == 0 {
        return bad("no size in its frame header");
    }
    // libjpeg latches the quantisation tables before reading any data.
    if let Some(c) = comps.iter().find(|c| c.3 > 3 || !quant[c.3 as usize]) {
        return Err(format!("Quantization table 0x{:02x} was not defined", c.3));
    }
    let mut standard_tables = false;
    for &(_, td, ta) in &scan_comps {
        for (tc, t) in [(0, td), (1, ta)] {
            if t > 3 {
                return bad("a Huffman table number over 3");
            }
            if !huff[tc][t as usize] {
                if t > 1 {
                    return bad("a Huffman table it does not define");
                }
                standard_tables = true;
            }
        }
    }
    // jdapimin.c's default_decompress_parms, for three components.
    let ids: Vec<u8> = comps.iter().map(|c| c.0).collect();
    let ycc = if page.force_rgb {
        false
    } else if jfif {
        true
    } else if let Some(t) = adobe {
        t != 0
    } else {
        ids != [82, 71, 66]
    };
    let sampling = comps.iter().map(|c| (c.1, c.2)).collect();
    Ok(Head { width, height, sampling, scan: segs.last().map_or(0, |s| s.end), restart, standard_tables, ycc })
}

/// An APP0 `AVI1` segment: zune then fills Huffman tables 0 and 1 the
/// piece leaves out with the standard ones (its Motion JPEG rule), as
/// libjpeg-turbo does for any JPEG.
const AVI1: [u8; 9] = [0xFF, 0xE0, 0x00, 0x07, b'A', b'V', b'I', b'1', 0x00];

/// Decode one piece (`rows` x `cols` pixels of `page.bands` samples) into
/// `out`, with `scratch` for a decoder's whole frame: zune-jpeg when the
/// piece is clean, else libjpeg-turbo. Err: libjpeg's words.
pub fn decode(page: JpegPage, data: &[u8], rows: usize, cols: usize, scratch: &mut Vec<u8>, out: &mut [u8]) -> Result<(), String> {
    match zune_decode(page, data, rows, cols, scratch, out) {
        Err(e) if e.starts_with(UNSURE) => {
            let colour = if page.force_rgb { Colour::Rgb } else { Colour::Guess };
            let want = rows * cols * page.bands as usize;
            // imagecodecs passes libjpeg's warnings by.
            turbo_piece(data, None, page.bands, colour, Fit::Tifffile { tiled: page.tiled }, rows, cols, scratch, &mut out[..want])
                .map(|_| ())
        }
        done => done,
    }
}

/// How libjpeg is told to take a piece's components.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    /// imagecodecs' default: libjpeg's own guess (JFIF, Adobe, the ids).
    Guess,
    /// imagecodecs' `colorspace=RGB` (tifffile's `jpeg_decode_colorspace`
    /// for an RGB page whose first piece is not JFIF), and libtiff's
    /// `JCS_UNKNOWN` for a page that is not YCbCr: the components are the
    /// samples, as they are.
    Rgb,
    /// libtiff's `JPEGCOLORMODE_RGB` for a YCbCr page (libvips' pictures of one are RGB):
    /// the components are YCbCr, whatever the piece's markers say.
    Ycc,
}

/// Which sizes of a piece's picture are taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// tifffile's `reshape`: a tile exactly its size, a strip as wide and at
    /// least as tall (the rows past it dropped).
    Tifffile { tiled: bool },
    /// libtiff's `JPEGPreDecode`, against the segment (a tile, or the
    /// strip's rows within the picture): a picture smaller either way is
    /// warned of and read, what it does not reach left black; the
    /// picture's last strip (`last`, never a tile) may be taller, which is
    /// warned of too, and no row past the segment's is asked for; any other
    /// that is wider or taller is an error. Then its samples: as many
    /// components as the page has, 8 bits each, the first one sampled as
    /// `sampling` says (the page's YCbCrSubSampling; None: not looked at)
    /// and the others 1 x 1.
    Libtiff { last: bool, sampling: Option<(u8, u8)> },
}

/// The piece's markers before its first scan, with JPEGTables' segments
/// (`tables`, a stream of its own: its SOI and EOI left out) in front, and
/// the colour markers made to say `colour`: libjpeg's guess is left alone,
/// or every APP0 and APP14 segment is dropped and one is put in its place
/// that makes libjpeg take the components as asked (Adobe's transform 0:
/// RGB; JFIF: YCbCr), as TurboJPEG can't be told the colour space itself.
/// None: as it is. Err: no memory for the copy.
fn patched(data: &[u8], tables: Option<&[u8]>, colour: Colour) -> Result<Option<Vec<u8>>, String> {
    if tables.is_none() && colour == Colour::Guess {
        return Ok(None);
    }
    if data.len() < 2 || data[..2] != [0xFF, 0xD8] {
        return Ok(None); // libjpeg's own words for that
    }
    let mut out = Vec::new();
    out.try_reserve_exact(data.len() + tables.map_or(0, |t| t.len()) + 18).map_err(|_| NO_ROOM.to_string())?;
    out.extend_from_slice(&data[..2]);
    match colour {
        Colour::Guess => {}
        Colour::Rgb => out.extend_from_slice(&[0xFF, 0xEE, 0, 14, b'A', b'd', b'o', b'b', b'e', 0, 100, 0, 0, 0, 0, 0]),
        Colour::Ycc => out.extend_from_slice(&[0xFF, 0xE0, 0, 16, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0]),
    }
    let drop_colour = |m: u8| colour != Colour::Guess && matches!(m, 0xE0 | 0xEE);
    if let Some(t) = tables {
        let end = if t.len() >= 4 && t[t.len() - 2..] == [0xFF, 0xD9] { t.len() - 2 } else { t.len() };
        let from = if t.len() >= 2 && t[..2] == [0xFF, 0xD8] { 2 } else { 0 };
        let t = &t[from..end.max(from)];
        let mut at = 0;
        for (start, stop, m) in header_segments(t) {
            if !drop_colour(m) {
                out.extend_from_slice(&t[start..stop]);
            }
            at = stop;
        }
        out.extend_from_slice(&t[at..]);
    }
    let mut at = 2;
    for (start, stop, m) in header_segments(&data[2..]) {
        if !drop_colour(m) {
            out.extend_from_slice(&data[2 + start..2 + stop]);
        }
        at = 2 + stop;
    }
    out.extend_from_slice(&data[at..]);
    Ok(Some(out))
}

/// What a piece's decoder says when it can't get the memory it needs.
pub(super) const NO_ROOM: &str = "there is not enough memory to decode a piece";

/// The marker segments at the start of `data` (after an SOI), as (start,
/// end, marker), up to the first scan header or anything that is not a
/// marker segment.
fn header_segments(data: &[u8]) -> Vec<(usize, usize, u8)> {
    let mut segs = Vec::new();
    let mut at = 0;
    while at + 1 < data.len() && data[at] == 0xFF {
        let mut m = at + 1;
        while m < data.len() && data[m] == 0xFF {
            m += 1; // fill bytes
        }
        let Some(&marker) = data.get(m) else { break };
        if marker == 0xDA || marker == 0 || marker == 0xD9 {
            break;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD7) {
            segs.push((at, m + 1, marker));
            at = m + 1;
            continue;
        }
        let Some(len) = data.get(m + 1..m + 3).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize) else { break };
        let end = m + 1 + len;
        if len < 2 || end > data.len() {
            break;
        }
        segs.push((at, end, marker));
        at = end;
    }
    segs
}

/// How each component is sampled (across, down), from the frame header of
/// a JPEG stream; None when it has none before its first scan.
pub(super) fn sampling_factors(data: &[u8]) -> Option<Vec<(u8, u8)>> {
    let body = data.get(2..)?;
    let (start, stop, _) = header_segments(body).into_iter().find(|&(_, _, m)| matches!(m, 0xC0..=0xCF) && !matches!(m, 0xC4 | 0xC8 | 0xCC))?;
    // (Fill bytes may come before the marker's code.)
    let code = body[start..stop].iter().position(|&b| b != 0xFF)?;
    let p = &body[start + code + 1..stop]; // length, precision, height, width, components
    let n = *p.get(7)? as usize;
    (0..n).map(|c| p.get(9 + 3 * c).map(|&hv| (hv >> 4, hv & 15))).collect()
}

/// Decode a piece with libjpeg-turbo (TurboJPEG, libjpeg's defaults: the
/// slow integer IDCT and fancy upsampling, as imagecodecs and libtiff leave
/// them) into `out` (`rows` x `cols` pixels of `bands` samples, 1: grey, 3:
/// RGB, 4: CMYK), with `tables` (JPEGTables) when the reader uses them. Ok: what was
/// warned of, libtiff's word on the size and libjpeg's first warning
/// (imagecodecs passes it by; libtiff logs it). Err: libjpeg's words, or
/// what tifffile or libtiff would refuse.
#[allow(clippy::too_many_arguments)]
pub fn turbo_piece(
    data: &[u8],
    tables: Option<&[u8]>,
    bands: u8,
    colour: Colour,
    fit: Fit,
    rows: usize,
    cols: usize,
    scratch: &mut Vec<u8>,
    out: &mut [u8],
) -> Result<Vec<String>, String> {
    use crate::jpeg::turbo::{Layout, Turbo};
    let spliced = patched(data, tables, colour)?;
    let stream = spliced.as_deref().unwrap_or(data);
    let mut t = Turbo::new()?;
    let f = t.header(stream)?;
    let comps = match f.colorspace {
        c if c == turbojpeg_sys::TJCS_TJCS_GRAY as i32 => 1,
        c if c == turbojpeg_sys::TJCS_TJCS_RGB as i32 || c == turbojpeg_sys::TJCS_TJCS_YCbCr as i32 => 3,
        _ => 4,
    };
    let (w, h) = (f.width as usize, f.height as usize);
    let layout = match bands {
        1 => Layout::Grey,
        4 => Layout::Cmyk,
        _ => Layout::Rgb,
    };
    let b = bands as usize;
    let want = rows * cols * b;
    let mut said = Vec::new();
    match fit {
        Fit::Tifffile { tiled } => {
            if comps != bands {
                return Err(format!("a JPEG of {comps} components in a piece of {bands} samples a pixel"));
            }
            if f.precision != 8 {
                return Err(format!("a {}-bit JPEG in a piece of 8-bit samples", f.precision));
            }
            if w != cols || h < rows || (tiled && h > rows) {
                return Err(format!("a {w} x {h} JPEG in a {cols} x {rows} piece"));
            }
        }
        Fit::Libtiff { last, sampling } => {
            let sizes = format!("expected {cols}x{rows}, got {w}x{h}");
            if w > cols || (h > rows && !(last && w == cols)) {
                return Err(format!("JPEG strip/tile size exceeds expected dimensions, {sizes}"));
            }
            if comps != bands {
                return Err("Improper JPEG component count".into());
            }
            if f.precision != 8 {
                return Err("Improper JPEG data precision".into());
            }
            if let (Some(want), Some(got)) = (sampling, sampling_factors(data)) {
                if let Some(&(sh, sv)) = got.first().filter(|&&g| g != want) {
                    return Err(format!("Improper JPEG sampling factors {sh},{sv}\nApparently should be {},{}.", want.0, want.1));
                }
                if got.iter().skip(1).any(|&g| g != (1, 1)) {
                    return Err("Improper JPEG sampling factors".into());
                }
            }
            if w < cols || h < rows {
                out[..want].fill(0);
                said.push(format!("Improper JPEG strip/tile size, {sizes}"));
            } else if h > rows {
                said.push(format!("JPEG strip size exceeds expected dimensions, {sizes}"));
                if let Some(heard) = t.decode8_top(stream, &mut out[..want], cols * b, layout, rows)? {
                    said.extend(heard);
                    return Ok(said);
                }
            }
        }
    }
    if h <= rows {
        said.extend(t.decode8(stream, &mut out[..want], cols * b, layout)?);
        return Ok(said);
    }
    let size = w * h * b;
    if scratch.len() < size {
        if scratch.try_reserve_exact(size - scratch.len()).is_err() {
            return Err(NO_ROOM.into());
        }
        scratch.resize(size, 0);
    }
    said.extend(t.decode8(stream, &mut scratch[..size], w * b, layout)?);
    out[..want].copy_from_slice(&scratch[..want]);
    Ok(said)
}

/// zune-jpeg's road for a clean piece; an [`UNSURE`] error for any other.
fn zune_decode(page: JpegPage, data: &[u8], rows: usize, cols: usize, scratch: &mut Vec<u8>, out: &mut [u8]) -> Result<(), String> {
    let h = head(data, page)?;
    let (w, ht) = (h.width as usize, h.height as usize);
    let fits = if page.tiled { (w, ht) == (cols, rows) } else { w == cols && ht >= rows };
    if !fits {
        return Err(unsure(&format!("a {w} x {ht} picture in a {cols} x {rows} piece")));
    }
    let walk = walk_scans(data, h.scan);
    if walk.first_marker != Some(0xD9) {
        return Err(unsure("no end marker right after its scan"));
    }
    if crate::jpeg::damage_check() {
        let mcus = mcu_count(h.width, h.height, &h.sampling, page.bands);
        let restart = if h.restart > 0 { h.restart as u64 } else { mcus };
        match dfv_core::api::jpeg_check(&data[..h.scan], &data[h.scan..walk.first_end], restart.max(1) as usize, mcus) {
            Ok(0) => {}
            Ok(n) => return Err(unsure(&format!("{n} damaged restart intervals"))),
            Err(e) => return Err(unsure(&format!("its data can't be checked ({e})"))),
        }
    }
    let mut spliced = Vec::new();
    let stream = if h.standard_tables {
        spliced.try_reserve_exact(data.len() + AVI1.len()).map_err(|_| NO_ROOM.to_string())?;
        [&data[..2], &AVI1[..], &data[2..]].iter().for_each(|part| spliced.extend_from_slice(part));
        &spliced[..]
    } else {
        data
    };
    let bands = page.bands as usize;
    let size = w * ht * bands;
    let mut room = |n: usize| -> Result<(), String> {
        if scratch.len() < n {
            if scratch.try_reserve_exact(n - scratch.len()).is_err() {
                return Err(NO_ROOM.into());
            }
            scratch.resize(n, 0);
        }
        Ok(())
    };
    let want = rows * cols * bands;
    let (h_max, v_max) = h.sampling.iter().fold((1, 1), |(a, b), s| (a.max(s.0), b.max(s.1)));
    if bands == 3 && h.sampling.iter().any(|&s| s != (h_max, v_max)) {
        // Colour to upsample: zune's own upsampling is not libjpeg's (up to
        // 3 levels off), the two stages' is. Its first `rows` rows go
        // straight into `out`, with no piece-sized copy.
        let cs = if h.ycc { ColorSpace::YCbCr } else { ColorSpace::RGB };
        return match crate::jpeg::two_stage::decode_alone(stream, Some(cs), &mut out[..want]) {
            Ok(true) => Ok(()),
            Ok(false) => Err(unsure("the two-stage decoder does not take it")),
            Err(e) => Err(unsure(&e.reason)),
        };
    }
    let (out_cs, in_cs) = match (bands, h.ycc) {
        (1, _) => (ColorSpace::Luma, ColorSpace::Luma),
        (_, true) => (ColorSpace::RGB, ColorSpace::YCbCr),
        _ => (ColorSpace::RGB, ColorSpace::RGB),
    };
    let zune = |e: zune_jpeg::errors::DecodeErrors| unsure(&format!("zune-jpeg: {}", zune_words(&e)));
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(stream), options().jpeg_set_out_colorspace(out_cs));
    dec.decode_headers().map_err(zune)?;
    if dec.dimensions() != Some((w, ht)) {
        return Err(unsure("zune-jpeg reads another size"));
    }
    dec.dfv_set_input_colorspace(in_cs);
    if dec.output_buffer_size() != Some(size) {
        return Err(unsure("zune-jpeg gives another size"));
    }
    if want == size {
        dec.decode_into(&mut out[..size]).map_err(zune)?;
        return Ok(());
    }
    // Coded taller than its rows: the whole frame, then its rows.
    room(size)?;
    dec.decode_into(&mut scratch[..size]).map_err(zune)?;
    out[..want].copy_from_slice(&scratch[..want]);
    Ok(())
}

/// Memory [`decode`] takes for a piece beyond the `rows` x `cols` samples
/// it writes (an estimate for the plan, from the piece's header; 0 when
/// the header can't be read, as such a piece is not decoded):
/// - colour to upsample (the two stages): the whole piece's DCT
///   coefficients, 2 bytes each, every component padded to whole MCUs,
///   and stage two's planes and rows for [`ALONE_ROWS`] rows;
/// - otherwise (zune): the whole frame when it is coded taller than its
///   rows, and zune's own buffers, at most one MCU row of every component
///   in 2-byte samples, counted here as two.
pub fn extra_memory(page: JpegPage, data: &[u8], rows: usize, cols: usize) -> u64 {
    let Ok(h) = head(data, page) else { return 0 };
    let (w, ht) = (h.width as u64, h.height as u64);
    let bands = page.bands as u64;
    let (h_max, v_max) = h.sampling.iter().fold((1u64, 1u64), |(a, b), s| (a.max(s.0 as u64), b.max(s.1 as u64)));
    let (mcu_w, mcu_h) = (8 * h_max, 8 * v_max);
    let (across, down) = (w.div_ceil(mcu_w), ht.div_ceil(mcu_h));
    // Samples of every component in one MCU row.
    let mcu_row: u64 = h.sampling.iter().map(|&(sh, sv)| across * sh as u64 * 8 * sv as u64 * 8).sum();
    if bands == 3 && h.sampling.iter().any(|&s| (s.0 as u64, s.1 as u64) != (h_max, v_max)) {
        let rows_at_once = (ALONE_ROWS as u64).div_ceil(mcu_h) * mcu_h + 2 * mcu_h;
        return 2 * down * mcu_row + 2 * rows_at_once * across * mcu_w * bands;
    }
    let whole = if ht as usize > rows || w as usize != cols { w * ht * bands } else { 0 };
    whole + 2 * 2 * mcu_row
}

/// tifffile's `is_jfif`: the page's first piece (by its tags, listed or
/// not) has `JFIF` at byte 6. False when its offset is 0, its count under
/// 11, or the bytes are not in the file.
pub fn is_jfif(file: &[u8], offsets: &[u64], counts: &[u64]) -> bool {
    let (Some(&o), Some(&c)) = (offsets.first(), counts.first()) else { return false };
    if o == 0 || c < 11 {
        return false;
    }
    let at = o.saturating_add(6);
    at.checked_add(4).is_some_and(|end| end <= file.len() as u64) && &file[at as usize..at as usize + 4] == b"JFIF"
}

#[cfg(test)]
mod tests {
    use super::*;

    const GREY: JpegPage = JpegPage { bands: 1, force_rgb: false, tiled: false };

    #[test]
    fn what_libjpeg_surely_refuses() {
        let mut s = Vec::new();
        let mut out = [0u8; 4];
        assert_eq!(decode(GREY, b"", 1, 1, &mut s, &mut out), Err("Empty input file".into()));
        assert_eq!(decode(GREY, b"\0\0\xff\xd8", 1, 1, &mut s, &mut out), Err("Not a JPEG file: starts with 0x00 0x00".into()));
        // What zune's road is unsure of goes to libjpeg-turbo, whose words come back.
        assert!(zune_decode(GREY, b"\xff", 1, 1, &mut s, &mut out).unwrap_err().starts_with(UNSURE));
        // (libjpeg's memory source makes up an end marker past the data;
        // imagecodecs' says "0xff 0xff" too.)
        assert_eq!(decode(GREY, b"\xff", 1, 1, &mut s, &mut out), Err("Not a JPEG file: starts with 0xff 0xff".into()));
        assert_eq!(decode(GREY, b"\xff\xd8\xff\xd9\0\0", 1, 1, &mut s, &mut out), Err("JPEG datastream contains no image".into()));
        assert!(zune_decode(GREY, b"\xff\xd8\xff\xdb\x00", 1, 1, &mut s, &mut out).unwrap_err().starts_with(UNSURE));
        assert_eq!(decode(GREY, b"\xff\xd8\xff\xdb\x00", 1, 1, &mut s, &mut out), Err("Bogus DQT index 9".into()));
        // A frame and scan but no DQT: table 0 is missing.
        let sof = [0xFF, 0xC0, 0, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0];
        let sos = [0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0];
        let piece = [&[0xFF, 0xD8][..], &sof, &sos, &[0x00, 0xFF, 0xD9]].concat();
        assert_eq!(decode(GREY, &piece, 8, 8, &mut s, &mut out), Err("Quantization table 0x00 was not defined".into()));
    }

    #[test]
    fn jfif_at_byte_six_of_the_first_piece() {
        let mut f = vec![0u8; 40];
        f[16..20].copy_from_slice(b"JFIF");
        assert!(is_jfif(&f, &[10], &[20]));
        assert!(!is_jfif(&f, &[10], &[10]));
        assert!(!is_jfif(&f, &[0], &[20]));
        assert!(!is_jfif(&f, &[], &[]));
        assert!(!is_jfif(&f, &[37], &[20]));
    }
}
