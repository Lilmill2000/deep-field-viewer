//! Pillow's readers where Python reaches them for the small formats
//! (PHASE5_DESIGN 4.6, P5-6): `_read_pillow` (formats.py:1156-1200) through
//! `_pillow_open` (formats.py:210-220), Pillow 13.0 (the app's), for what
//! imagecodecs turned down (BMP, TGA, QOI: their second reader) and for a
//! file only Pillow recognises (`Kind::Pillow`: a headerless DIB, or a TGA
//! without its extension).
//!
//! - [`open`] is `_pillow_open`'s `Image.open`: the readers of
//!   `PILLOW_FORMATS` in Pillow's own order (its common six first, then the
//!   rest), each one's `_accept` on the file's first 16 bytes; a reader that
//!   raises SyntaxError (or IndexError, TypeError, struct.error, or gives no
//!   size) declines and the next is tried, any other error is Pillow's word
//!   for the file. BMP, DIB, TGA and QOI are ported; CUR, ICO, PCX and IM
//!   as far as they decline or raise on such files; any other reader that
//!   would take the file is `Opened::Unported` (needs_fallback).
//! - [`read`] is `_read_pillow`: its memory check for the mode, then
//!   `ImageFile.load` with the tile the reader set: the raw decoder (its
//!   line and padding bookkeeping, so that a cut file gives Pillow's
//!   "image file is truncated (N bytes not processed)"; the memory-mapped
//!   road for modes L and P), `BmpRleDecoder`, `tga_rle`, `QoiDecoder`;
//!   TGA's `load_end`; then the picture brought to the mode `_read_pillow`
//!   hands on (P and 1 as RGB, past a palette's end black).

use std::path::Path;

use super::{check_need, Decoded, Read, Refused, Samples};
use crate::budget::Budget;
use crate::sniff::Kind;
use crate::{paths, text};

/// Pillow's words when no reader takes the file: `cannot identify image
/// file` and the path as Python's `repr` gives it (formats.decode hands
/// Pillow `long_path(path)`), cut as `plain` cuts.
pub(crate) fn cannot_identify(path: &Path) -> String {
    let file = paths::long_path(&paths::short_path(&paths::abspath(path)));
    let said = format!("cannot identify image file {}", text::py_repr(&paths::py_code_points(&file)));
    text::py_plain_cut(&said)
}

fn u16le(d: &[u8], at: usize) -> u64 {
    u16::from_le_bytes([d[at], d[at + 1]]) as u64
}

fn u32le(d: &[u8], at: usize) -> u64 {
    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]]) as u64
}

fn u32be(d: &[u8], at: usize) -> u64 {
    u32::from_be_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]]) as u64
}

/// A Pillow image's mode, as far as these readers make them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    One,
    L,
    P,
    La,
    Rgb,
    Rgba,
}

impl Mode {
    /// Bytes a pixel in the decoded picture held here.
    pub(crate) fn core(self) -> usize {
        match self {
            Mode::One | Mode::L | Mode::P => 1,
            Mode::La => 2,
            Mode::Rgb => 3,
            Mode::Rgba => 4,
        }
    }

    /// `_read_pillow`'s bytes a pixel for `_check_need`: Pillow's picture,
    /// the array it is copied into, and to_rgb8's result unless that is the
    /// array itself (no EXIF turn in these formats).
    pub(crate) fn per_pixel(self) -> usize {
        match self {
            // target "RGB": 1 + 3 + 0
            Mode::One | Mode::P => 4,
            // target None: 1 + 1 + 3
            Mode::L => 5,
            // target None: 4 + 4 + 3
            Mode::La | Mode::Rgba => 11,
            // target None, "RGB": 4 + 4 + 0
            Mode::Rgb => 8,
        }
    }
}

/// The raw modes these readers' tiles name (Pillow's unpackers).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Raw {
    P1,
    P4,
    P8,
    One,
    L8,
    La,
    Bgr15,
    Bgr16,
    Bgra15z,
    Bgr,
    Bgrx,
    Xbgr,
    Bgxr,
    Abgr,
    Rgba,
    Bgra,
    Bgar,
    /// PCX's bit planes: 2 or 4 planes of 1 bit, each `(w + 7) / 8` bytes.
    P2l,
    P4l,
    /// PCX's 3 planes of 8 bits ("RGB;L").
    RgbL,
}

impl Raw {
    fn bits(self) -> u64 {
        match self {
            Raw::P1 | Raw::One => 1,
            Raw::P2l => 2,
            Raw::P4 | Raw::P4l => 4,
            Raw::P8 | Raw::L8 => 8,
            Raw::La | Raw::Bgr15 | Raw::Bgr16 | Raw::Bgra15z => 16,
            Raw::Bgr | Raw::RgbL => 24,
            _ => 32,
        }
    }

    /// One line of `w` pixels from `src` into `out` (the mode's bytes a pixel).
    fn unpack(self, src: &[u8], w: usize, out: &mut [u8]) {
        let five = |v: u32| (v * 255 / 31) as u8;
        match self {
            Raw::P1 | Raw::One => {
                for x in 0..w {
                    let bit = (src[x >> 3] >> (7 - (x & 7))) & 1;
                    out[x] = if self == Raw::One { bit * 255 } else { bit };
                }
            }
            Raw::P4 => {
                for x in 0..w {
                    let b = src[x >> 1];
                    out[x] = if x & 1 == 0 { b >> 4 } else { b & 15 };
                }
            }
            Raw::P8 | Raw::L8 => out[..w].copy_from_slice(&src[..w]),
            Raw::P2l | Raw::P4l => {
                // unpackP2L / unpackP4L: plane k is (w + 7) / 8 bytes on
                let s = w.div_ceil(8);
                let planes = if self == Raw::P2l { 2 } else { 4 };
                for x in 0..w {
                    let (j, m) = (x >> 3, 0x80u8 >> (x & 7));
                    out[x] = (0..planes).map(|k| ((src[j + k * s] & m != 0) as u8) << k).sum();
                }
            }
            Raw::RgbL => {
                for x in 0..w {
                    out[3 * x..3 * x + 3].copy_from_slice(&[src[x], src[x + w], src[x + 2 * w]]);
                }
            }
            Raw::La => out[..2 * w].copy_from_slice(&src[..2 * w]),
            Raw::Bgr15 | Raw::Bgr16 | Raw::Bgra15z => {
                for x in 0..w {
                    let v = u16::from_le_bytes([src[2 * x], src[2 * x + 1]]) as u32;
                    let px = if self == Raw::Bgr16 {
                        [five((v >> 11) & 31), (((v >> 5) & 63) * 255 / 63) as u8, five(v & 31)]
                    } else {
                        [five((v >> 10) & 31), five((v >> 5) & 31), five(v & 31)]
                    };
                    if self == Raw::Bgra15z {
                        out[4 * x..4 * x + 3].copy_from_slice(&px);
                        out[4 * x + 3] = if v & 0x8000 != 0 { 0 } else { 255 };
                    } else {
                        out[3 * x..3 * x + 3].copy_from_slice(&px);
                    }
                }
            }
            Raw::Bgr => {
                for x in 0..w {
                    out[3 * x..3 * x + 3].copy_from_slice(&[src[3 * x + 2], src[3 * x + 1], src[3 * x]]);
                }
            }
            Raw::Bgrx | Raw::Xbgr | Raw::Bgxr => {
                // (red, green, blue) at these places of each 4 bytes
                let (r, g, b) = match self {
                    Raw::Bgrx => (2, 1, 0),
                    Raw::Xbgr => (3, 2, 1),
                    _ => (3, 1, 0),
                };
                for x in 0..w {
                    let s = &src[4 * x..4 * x + 4];
                    out[3 * x..3 * x + 3].copy_from_slice(&[s[r], s[g], s[b]]);
                }
            }
            Raw::Abgr | Raw::Rgba | Raw::Bgra | Raw::Bgar => {
                let (r, g, b, a) = match self {
                    Raw::Abgr => (3, 2, 1, 0),
                    Raw::Rgba => (0, 1, 2, 3),
                    Raw::Bgra => (2, 1, 0, 3),
                    _ => (3, 1, 0, 2),
                };
                for x in 0..w {
                    let s = &src[4 * x..4 * x + 4];
                    out[4 * x..4 * x + 4].copy_from_slice(&[s[r], s[g], s[b], s[a]]);
                }
            }
        }
    }
}

/// How the pixels are decoded at load (the tile the reader set).
#[derive(Clone, Debug)]
enum Tile {
    /// No tile (TGA's `KeyError: pass`): "cannot load this image".
    None,
    Raw { offset: u64, raw: Raw, stride: u64, ystep: i32 },
    /// A raw mode the image's mode has no unpacker for (a TGA colour-mapped
    /// picture with no colour map is mode L with raw mode P).
    BadRaw,
    BmpRle { offset: u64, rle4: bool, ystep: i32 },
    TgaRle { offset: u64, raw: Raw, ystep: i32, depth: usize },
    Qoi { offset: u64 },
    /// PcxDecode.c: run-length lines of `bytes` (planes x stride).
    Pcx { offset: u64, raw: Raw, bytes: u64 },
}

/// A picture Pillow opened.
#[derive(Clone, Debug)]
pub(crate) struct Image {
    pub format: &'static str,
    pub mode: Mode,
    pub width: u64,
    pub height: u64,
    tile: Tile,
    /// The palette's colours (`putpalette`'s entries: the bytes it was given
    /// over the raw mode's size), and whether there are more than 256.
    palette: Option<(Vec<[u8; 3]>, bool)>,
    /// TGA: flipped left to right after decoding, and its footer looked at.
    flip: bool,
    tga: bool,
}

impl Image {
    fn new(format: &'static str, mode: Mode, width: u64, height: u64, tile: Tile) -> Image {
        Image { format, mode, width, height, tile, palette: None, flip: false, tga: false }
    }
}

/// What `Image.open` made of a file.
pub(crate) enum Opened {
    Image(Image),
    /// A reader raised: Pillow's words.
    Raised(String),
    /// No reader took it ("cannot identify image file").
    Declined,
    /// A reader not ported here would take it.
    Unported(&'static str),
}

/// One reader's answer.
enum Step {
    Decline,
    Open(Image),
    Raise(String),
    Unported(&'static str),
}

/// A palette from `bytes` in raw mode `bits` bits an entry (`ImagePalette.raw`
/// then `putpalette`): `len * 8 / bits` entries.
fn palette(bytes: &[u8], entry: usize, convert: impl Fn(&[u8]) -> [u8; 3]) -> (Vec<[u8; 3]>, bool) {
    let n = bytes.len() / entry;
    let colours: Vec<[u8; 3]> = (0..n.min(256)).map(|i| convert(&bytes[i * entry..i * entry + entry])).collect();
    (colours, n > 256)
}

// -- BMP and DIB (BmpImagePlugin) --------------------------------------------

/// `BmpImageFile._bitmap(header, offset)`: the file read from `pos` (the
/// header's place when `header` is non-zero, else where the reader is).
fn bitmap(data: &[u8], format: &'static str, pos: usize, header: u64, offset: u64) -> Step {
    let mut pos = if header != 0 { header as usize } else { pos };
    let rest = |p: usize| data.get(p..).unwrap_or(&[]);
    if rest(pos).len() < 4 {
        return Step::Decline; // i32(read(4)): struct.error
    }
    let header_size = u32le(data, pos);
    pos += 4;
    // _safe_read(fp, header_size - 4)
    let want = header_size.saturating_sub(4);
    if want > rest(pos).len() as u64 {
        return Step::Raise("Truncated File Read".into());
    }
    let hd = &data[pos..pos + want as usize];
    pos += want as usize;
    let (width, height, bits, compression, padding, mut colors, direction);
    let mut masks = None;
    if header_size == 12 {
        width = u16le(hd, 0);
        height = u16le(hd, 2);
        bits = u16le(hd, 6);
        compression = 0;
        padding = 3;
        colors = 0u128;
        direction = -1;
    } else if matches!(header_size, 40 | 52 | 56 | 64 | 108 | 124) {
        let y_flip = hd[7] == 0xFF;
        direction = if y_flip { 1 } else { -1 };
        width = u32le(hd, 0);
        let h = u32le(hd, 4);
        height = if y_flip { (1u64 << 32) - h } else { h };
        bits = u16le(hd, 10);
        compression = u32le(hd, 12);
        colors = u32le(hd, 28) as u128;
        padding = 4;
        if compression == 3 {
            if hd.len() >= 48 {
                let a = if hd.len() >= 52 { u32le(hd, 48) } else { 0 };
                masks = Some([u32le(hd, 36), u32le(hd, 40), u32le(hd, 44), a]);
            } else {
                if rest(pos).len() < 12 {
                    return Step::Decline;
                }
                masks = Some([u32le(data, pos), u32le(data, pos + 4), u32le(data, pos + 8), 0]);
                pos += 12;
            }
        }
    } else {
        return Step::Raise(format!("Unsupported BMP header type ({header_size})"));
    }
    if colors == 0 {
        colors = if bits < 100 { 1u128 << bits } else { u128::MAX };
    }
    let mut offset = offset;
    if offset == 14 + header_size && bits <= 8 {
        offset += padding as u64 * colors as u64;
    }
    let (mut mode, mut raw) = match bits {
        1 => (Mode::P, Raw::P1),
        4 => (Mode::P, Raw::P4),
        8 => (Mode::P, Raw::P8),
        16 => (Mode::Rgb, Raw::Bgr15),
        24 => (Mode::Rgb, Raw::Bgr),
        32 => (Mode::Rgb, Raw::Bgrx),
        _ => return Step::Raise(format!("Unsupported BMP pixel depth ({bits})")),
    };
    let mut rle = None;
    match compression {
        3 => {
            let m = masks.expect("bit fields read their masks");
            let layout = match (bits, m) {
                (32, [0xFF0000, 0xFF00, 0xFF, 0]) => Some(Raw::Bgrx),
                (32, [0xFF000000, 0xFF0000, 0xFF00, 0]) => Some(Raw::Xbgr),
                (32, [0xFF000000, 0xFF00, 0xFF, 0]) => Some(Raw::Bgxr),
                (32, [0xFF000000, 0xFF0000, 0xFF00, 0xFF]) => Some(Raw::Abgr),
                (32, [0xFF, 0xFF00, 0xFF0000, 0xFF000000]) => Some(Raw::Rgba),
                (32, [0xFF0000, 0xFF00, 0xFF, 0xFF000000]) => Some(Raw::Bgra),
                (32, [0xFF000000, 0xFF00, 0xFF, 0xFF0000]) => Some(Raw::Bgar),
                (32, [0, 0, 0, 0]) => Some(Raw::Bgra),
                (24, [0xFF0000, 0xFF00, 0xFF, _]) => Some(Raw::Bgr),
                (16, [0xF800, 0x7E0, 0x1F, _]) => Some(Raw::Bgr16),
                (16, [0x7C00, 0x3E0, 0x1F, _]) => Some(Raw::Bgr15),
                _ => None,
            };
            let Some(r) = layout else { return Step::Raise("Unsupported BMP bitfields layout".into()) };
            raw = r;
            if matches!(r, Raw::Abgr | Raw::Rgba | Raw::Bgra | Raw::Bgar) {
                mode = Mode::Rgba;
            }
        }
        0 => {
            if bits == 32 && header == 22 {
                raw = Raw::Bgra;
                mode = Mode::Rgba;
            }
        }
        1 | 2 => rle = Some(compression == 2),
        _ => return Step::Raise(format!("Unsupported BMP compression ({compression})")),
    }
    let mut pal = None;
    if mode == Mode::P {
        if !(0 < colors && colors <= 65536) {
            return Step::Raise(format!("Unsupported BMP Palette size ({colors})"));
        }
        let n = (padding as usize * colors as usize).min(rest(pos).len());
        let bytes = &data[pos..pos + n];
        pos += n;
        let grey = (0..colors as usize).all(|ind| {
            let val = if colors == 2 { [0u8, 255][ind] } else { ind as u8 };
            let rgb = bytes.get(ind * padding..(ind * padding + 3).min(bytes.len())).unwrap_or(&[]);
            rgb == [val; 3]
        });
        if grey {
            mode = if colors <= 2 { Mode::One } else { Mode::L };
            raw = if colors <= 2 { Raw::One } else { Raw::L8 };
        } else {
            pal = Some(palette(bytes, padding, |e| [e[2], e[1], e[0]]));
        }
    }
    let at = if offset != 0 { offset } else { pos as u64 };
    let tile = match rle {
        Some(rle4) => Tile::BmpRle { offset: at, rle4, ystep: direction },
        None => Tile::Raw { offset: at, raw, stride: ((width as u128 * bits as u128 + 31) >> 3) as u64 & !3, ystep: direction },
    };
    if width == 0 || height == 0 {
        return Step::Decline; // "not identified by this driver"
    }
    let mut img = Image::new(format, mode, width, height, tile);
    img.palette = pal;
    Step::Open(img)
}

/// `BmpImageFile._open`.
fn bmp(data: &[u8]) -> Step {
    if data.len() < 14 {
        return Step::Decline;
    }
    bitmap(data, "BMP", 14, 0, u32le(data, 10))
}

/// CUR's `_open` on a file that starts as one: it declines unless a cursor
/// is listed, then reads the BMP header the entry points at.
fn cur(data: &[u8]) -> Step {
    let count = u16le(data, 4) as usize;
    let mut m: &[u8] = &[];
    let mut pos = 6;
    for _ in 0..count {
        let s = data.get(pos..(pos + 16).min(data.len())).unwrap_or(&[]);
        pos += s.len();
        if m.is_empty() {
            m = s;
        } else if s.len() < 2 {
            return Step::Decline; // s[0]: IndexError
        } else if s[0] > m[0] && s[1] > m[1] {
            m = s;
        }
    }
    if m.is_empty() {
        return Step::Decline; // "No cursors were found" (TypeError)
    }
    if m.len() < 16 {
        return Step::Decline;
    }
    match bitmap(data, "CUR", pos, u32le(m, 12), 0) {
        Step::Open(mut img) => {
            // "patch up the bitmap height": the colours, not the mask below them
            img.height /= 2;
            if img.height == 0 {
                return Step::Decline;
            }
            Step::Open(img)
        }
        other => other,
    }
}

/// ICO's `_open`: declines with no entries; with any, it is an icon.
fn ico(data: &[u8]) -> Step {
    let count = u16le(data, 4) as usize;
    if count == 0 || data.len() < 6 + 16 * count {
        return Step::Decline;
    }
    Step::Unported("ICO")
}

/// `PcxImageFile._open`.
fn pcx(data: &[u8]) -> Step {
    let s = &data[..data.len().min(68)];
    if s.len() < 12 {
        return Step::Decline;
    }
    let (x0, y0, x1, y1) = (u16le(s, 4), u16le(s, 6), u16le(s, 8) + 1, u16le(s, 10) + 1);
    if x1 <= x0 || y1 <= y0 {
        return Step::Decline; // "bad PCX image size"
    }
    if s.len() < 68 {
        return Step::Decline; // s[65], i16(s, 66)
    }
    let (version, bits, planes, provided) = (s[1], s[3] as u64, s[65] as u64, u16le(s, 66));
    let (mode, raw, mut pal) = if bits == 1 && planes == 1 {
        (Mode::One, Raw::One, None)
    } else if bits == 1 && matches!(planes, 2 | 4) {
        let p = palette(&s[16..64], 3, |e| [e[0], e[1], e[2]]);
        (Mode::P, if planes == 2 { Raw::P2l } else { Raw::P4l }, Some(p))
    } else if version == 5 && bits == 8 && planes == 1 {
        // the palette, 769 bytes from the end: seek(-769, SEEK_END)
        if data.len() < 769 {
            return Step::Raise("[Errno 22] Invalid argument".into());
        }
        let t = &data[data.len() - 769..];
        let linear = t[0] != 12 || (0..256).all(|i| t[i * 3 + 1..i * 3 + 4] == [i as u8; 3]);
        if linear {
            (Mode::L, Raw::L8, None)
        } else {
            (Mode::P, Raw::P8, Some(palette(&t[1..], 3, |e| [e[0], e[1], e[2]])))
        }
    } else if version == 5 && bits == 8 && planes == 3 {
        (Mode::Rgb, Raw::RgbL, None)
    } else {
        return Step::Raise("unknown PCX mode".into());
    };
    let (w, h) = (x1 - x0, y1 - y0);
    // "Don't trust the passed in stride" (CVE-2020-35653)
    let mut stride = (w * bits).div_ceil(8);
    if provided != stride {
        stride += stride % 2;
    }
    let mut img = Image::new("PCX", mode, w, h, Tile::Pcx { offset: 128, raw, bytes: planes * stride });
    img.palette = pal.take();
    Step::Open(img)
}

/// PcxDecode.c in ImageFile.load's loop: Err with Pillow's words.
fn pcx_decode(data: &[u8], img: &Image, offset: u64, raw: Raw, bytes: u64, out: &mut [u8]) -> Result<(), String> {
    let (w, h, core) = (img.width as usize, img.height as usize, img.mode.core());
    let src = data.get(offset as usize..).unwrap_or(&[]);
    if src.is_empty() {
        return Err("image file is truncated (0 bytes not processed)".into());
    }
    const OVERRUN: &str = "buffer overrun when reading image file";
    if (img.width * raw.bits()).div_ceil(8) > bytes {
        return Err(OVERRUN.into());
    }
    let bytes = bytes as usize;
    let mut line = vec![0u8; bytes];
    let (mut x, mut y, mut i, mut overrun) = (0usize, 0usize, 0usize, false);
    loop {
        if i >= src.len() {
            return Err("image file is truncated (0 bytes not processed)".into());
        }
        let b = src[i];
        if b & 0xC0 == 0xC0 {
            if i + 1 >= src.len() {
                return Err("image file is truncated (1 bytes not processed)".into());
            }
            for _ in 0..(b & 0x3F) {
                if x >= bytes {
                    overrun = true;
                    break;
                }
                line[x] = src[i + 1];
                x += 1;
            }
            i += 2;
        } else {
            line[x] = b;
            x += 1;
            i += 1;
        }
        if x >= bytes {
            // PcxDecode.c: the planes moved together, each `xsize` bytes on
            // (bit planes: (w + 7) / 8 bytes, one band a bit of the pixel)
            let (xsize, bands) = if matches!(raw, Raw::P2l | Raw::P4l) { (w.div_ceil(8), raw.bits() as usize) } else { (w, bytes / w) };
            if bands > 1 {
                let stride = bytes / bands;
                for k in 1..bands {
                    line.copy_within(k * stride..k * stride + xsize, k * xsize);
                }
            }
            raw.unpack(&line, w, &mut out[y * w * core..(y + 1) * w * core]);
            x = 0;
            y += 1;
            if y >= h {
                return if overrun { Err(OVERRUN.into()) } else { Ok(()) };
            }
        }
    }
}

// -- TGA (TgaImagePlugin) ------------------------------------------------------

fn tga(data: &[u8]) -> Step {
    if data.len() < 18 {
        return Step::Decline; // s[16]: IndexError
    }
    let s = &data[..18];
    let (id_len, colormaptype, imagetype, depth, flags) = (s[0] as usize, s[1], s[2], s[16], s[17]);
    let (width, height) = (u16le(s, 12), u16le(s, 14));
    if colormaptype > 1 || width == 0 || height == 0 || !matches!(depth, 1 | 8 | 16 | 24 | 32) {
        return Step::Decline; // "not a TGA file"
    }
    let mode = match imagetype {
        3 | 11 => match depth {
            1 => Mode::One,
            16 => Mode::La,
            _ => Mode::L,
        },
        1 | 9 => {
            if colormaptype == 1 {
                Mode::P
            } else {
                Mode::L
            }
        }
        2 | 10 => {
            if depth == 24 {
                Mode::Rgb
            } else {
                Mode::Rgba
            }
        }
        _ => return Step::Decline, // "unknown TGA mode"
    };
    let orientation = flags & 0x30;
    let flip = matches!(orientation, 0x10 | 0x30);
    let ystep = if orientation >= 0x20 { 1 } else { -1 };
    let mut pos = 18 + id_len.min(data.len() - 18);
    let mut pal = None;
    if colormaptype == 1 {
        let (start, size, mapdepth) = (u16le(s, 3) as usize, u16le(s, 5) as usize, s[7]);
        let entry = match mapdepth {
            16 => 2,
            24 => 3,
            32 => 4,
            _ => return Step::Decline, // "unknown TGA map depth"
        };
        let n = (entry * size).min(data.len() - pos);
        let mut bytes = vec![0u8; entry * start];
        bytes.extend_from_slice(&data[pos..pos + n]);
        pos += n;
        pal = Some(match entry {
            2 => palette(&bytes, 2, |e| {
                let mut px = [0u8; 4];
                Raw::Bgra15z.unpack(e, 1, &mut px);
                [px[0], px[1], px[2]]
            }),
            _ => palette(&bytes, entry, |e| [e[2], e[1], e[0]]),
        });
    }
    let raw = match (imagetype & 7, depth) {
        (1, 8) => Some(Raw::P8),
        (3, 1) => Some(Raw::One),
        (3, 8) => Some(Raw::L8),
        (3, 16) => Some(Raw::La),
        (2, 16) => Some(Raw::Bgra15z),
        (2, 24) => Some(Raw::Bgr),
        (2, 32) => Some(Raw::Bgra),
        _ => None,
    };
    let offset = pos as u64;
    let tile = match raw {
        None => Tile::None,
        // mode L with raw mode P: no such unpacker
        Some(Raw::P8) if mode == Mode::L => Tile::BadRaw,
        // tga_rle's depth / 8 is 0 for 1-bit pixels: its packets would not move on.
        Some(_) if imagetype & 8 != 0 && depth < 8 => return Step::Unported("TGA"),
        Some(raw) if imagetype & 8 != 0 => Tile::TgaRle { offset, raw, ystep, depth: depth as usize / 8 },
        Some(raw) => Tile::Raw { offset, raw, stride: 0, ystep },
    };
    let mut img = Image::new("TGA", mode, width, height, tile);
    img.palette = pal;
    img.flip = flip;
    img.tga = true;
    Step::Open(img)
}

// -- QOI (QoiImagePlugin) ------------------------------------------------------

fn qoi(data: &[u8]) -> Step {
    if data.len() < 13 {
        return Step::Decline;
    }
    let (w, h) = (u32be(data, 4), u32be(data, 8));
    let mode = if data[12] == 3 { Mode::Rgb } else { Mode::Rgba };
    if w == 0 || h == 0 {
        return Step::Decline;
    }
    Step::Open(Image::new("QOI", mode, w, h, Tile::Qoi { offset: 14 }))
}

// -- GIF (GifImagePlugin and GifDecode.c: the first frame) ---------------------
//
// Python reads a GIF with Pillow where libvips can't open it, or can't
// decode it (`_load_again`). Pillow's size is the logical screen, grown to
// cover the first frame; outside the frame the picture is index 0, or the
// transparent index; a palette that is the grey ramp (index i is i, i, i)
// is no palette, and the picture is mode L (the indices, as grey).

/// What `GifImageFile._open` and `_seek(0)` found.
pub(crate) struct GifOpen {
    pub width: u64,
    pub height: u64,
    mode: Mode,
    palette: Vec<[u8; 3]>,
    transparency: Option<u8>,
    rect: (u64, u64, u64, u64),
    offset: usize,
    bits: u32,
    interlace: bool,
}

/// `_is_palette_needed(p)`; Err for its IndexError (a palette cut inside
/// an entry whose first bytes are the grey ramp's).
fn palette_needed(p: &[u8]) -> Result<bool, ()> {
    let mut i = 0;
    while i < p.len() {
        if p[i] as usize != i / 3 {
            return Ok(true);
        }
        if i + 1 >= p.len() {
            return Err(());
        }
        if p[i + 1] != p[i] {
            return Ok(true);
        }
        if i + 2 >= p.len() {
            return Err(());
        }
        if p[i + 2] != p[i + 1] {
            return Ok(true);
        }
        i += 3;
    }
    Ok(false)
}

/// `GifImageFile._open` with its `_seek(0)`; None where it declines
/// (SyntaxError, EOFError, IndexError, struct.error, or no size).
pub(crate) fn gif_open(data: &[u8]) -> Option<GifOpen> {
    let len = data.len();
    let mut pos = 0usize;
    let read = |n: usize, pos: &mut usize| -> &[u8] {
        let s = &data[(*pos).min(len)..(*pos + n).min(len)];
        *pos += s.len();
        s
    };
    let head = read(13, &mut pos);
    if !(head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a")) || head.len() < 11 {
        return None;
    }
    let (mut w, mut h) = (u16le(head, 6), u16le(head, 8));
    let flags = head[10];
    let mut global: Option<&[u8]> = None;
    if flags & 128 != 0 {
        if head.len() < 12 {
            return None;
        }
        let p = read(3 << ((flags & 7) + 1), &mut pos);
        if palette_needed(p).ok()? {
            global = Some(p);
        }
    }
    // `data()`: a sub-block, or None at a terminator or the end.
    let block = |pos: &mut usize| -> Option<&[u8]> {
        let n = *data.get(*pos)? as usize;
        *pos += 1;
        if n == 0 {
            return None;
        }
        let s = &data[(*pos).min(len)..(*pos + n).min(len)];
        *pos += s.len();
        Some(s)
    };
    let next = |pos: &mut usize| -> Option<u8> {
        let b = data.get(*pos).copied();
        if b.is_some() {
            *pos += 1;
        }
        b
    };
    let mut s = next(&mut pos);
    if matches!(s, None | Some(b';')) {
        return None;
    }
    let mut transparency = None;
    // None: no local table; Some(None): one that is the grey ramp.
    let mut local: Option<Option<&[u8]>> = None;
    let mut found = None;
    loop {
        if s.is_none() {
            s = next(&mut pos);
        }
        match s {
            None | Some(b';') => break,
            Some(b'!') => {
                let label = next(&mut pos);
                let first = block(&mut pos);
                let label = label?;
                if label == 249 && first.is_some() {
                    let b = first.unwrap_or(&[]);
                    let f = *b.first()?;
                    if f & 1 != 0 {
                        transparency = Some(*b.get(3)?);
                    }
                    if b.len() < 3 {
                        return None;
                    }
                } else if label == 254 {
                    let mut b = first;
                    while b.is_some_and(|b| !b.is_empty()) {
                        b = block(&mut pos);
                    }
                    s = None;
                    continue;
                } else if label == 255 && first.is_some_and(|b| b.starts_with(b"NETSCAPE2.0")) {
                    block(&mut pos);
                }
                while block(&mut pos).is_some_and(|b| !b.is_empty()) {}
            }
            Some(b',') => {
                let d = read(9, &mut pos);
                if d.len() < 8 {
                    return None;
                }
                let (x0, y0) = (u16le(d, 0), u16le(d, 2));
                let (x1, y1) = (x0 + u16le(d, 4), y0 + u16le(d, 6));
                if x1 > w || y1 > h {
                    (w, h) = (w.max(x1), h.max(y1));
                }
                let f = *d.get(8)?;
                if f & 128 != 0 {
                    let p = read(3 << ((f & 7) + 1), &mut pos);
                    local = Some(palette_needed(p).ok()?.then_some(p));
                }
                let bits = *read(1, &mut pos).first()? as u32;
                found = Some(((x0, y0, x1, y1), f & 64 != 0, bits, pos));
                break;
            }
            _ => {}
        }
        s = None;
    }
    let (rect, interlace, bits, offset) = found?;
    if w == 0 || h == 0 {
        return None;
    }
    let palette = match local {
        Some(p) => p,
        None => global,
    };
    let (mode, palette) = match palette {
        Some(p) => (Mode::P, p.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect()),
        None => (Mode::L, Vec::new()),
    };
    Some(GifOpen { width: w, height: h, mode, palette, transparency, rect, offset, bits, interlace })
}

/// What GifDecode.c's `ImagingGifDecode` returned.
enum Dec {
    /// Bytes taken: it wants more.
    Took(usize),
    /// The picture is whole.
    Done,
    /// An error code (IMAGING_CODEC_*).
    Failed(i32),
}

const GIFTABLE: usize = 4096;

/// GifDecode.c's state: resumable, as ImageFile.load hands it the file
/// 65536 bytes at a time.
struct GifDecoder {
    state: u8,
    bits: u32,
    interlace: u8,
    step: usize,
    clear: u32,
    end: u32,
    next: u32,
    codesize: u32,
    codemask: u32,
    bitbuffer: u32,
    bitcount: u32,
    blocksize: usize,
    lastdata: u8,
    lastcode: u32,
    data: Vec<u8>,
    link: Vec<u16>,
    buffer: Vec<u8>,
    bufferindex: usize,
    x: usize,
    y: usize,
    xsize: usize,
    ysize: usize,
    xoff: usize,
    yoff: usize,
}

impl GifDecoder {
    fn new(g: &GifOpen) -> GifDecoder {
        let (x0, y0, x1, y1) = g.rect;
        GifDecoder {
            state: 0,
            bits: g.bits,
            interlace: g.interlace as u8,
            step: 1,
            clear: 0,
            end: 0,
            next: 0,
            codesize: 0,
            codemask: 0,
            bitbuffer: 0,
            bitcount: 0,
            blocksize: 0,
            lastdata: 0,
            lastcode: 0,
            data: vec![0; GIFTABLE],
            link: vec![0; GIFTABLE],
            buffer: vec![0; GIFTABLE],
            bufferindex: GIFTABLE,
            x: 0,
            y: 0,
            xsize: (x1 - x0) as usize,
            ysize: (y1 - y0) as usize,
            xoff: x0 as usize,
            yoff: y0 as usize,
        }
    }

    /// NEWLINE: the next row (the next pass of an interlaced picture);
    /// true when there is none.
    fn newline(&mut self) -> bool {
        self.x = 0;
        self.y += self.step;
        while self.y >= self.ysize {
            match self.interlace {
                1 => {
                    self.y = 4;
                    self.interlace = 2;
                }
                2 => {
                    self.step = 4;
                    self.y = 2;
                    self.interlace = 3;
                }
                3 => {
                    self.step = 2;
                    self.y = 1;
                    self.interlace = 0;
                }
                _ => return true,
            }
        }
        false
    }

    fn decode(&mut self, buf: &[u8], im: &mut [u8], imw: usize) -> Dec {
        let mut ptr = 0usize;
        if self.state == 0 {
            if self.bits > 12 {
                return Dec::Failed(-8);
            }
            self.clear = 1 << self.bits;
            self.end = self.clear + 1;
            if self.interlace != 0 {
                self.interlace = 1;
                self.step = 8;
            } else {
                self.step = 1;
            }
            self.state = 1;
        }
        let mut one = [0u8; 1];
        loop {
            if self.state == 1 {
                self.next = self.clear + 2;
                self.codesize = self.bits + 1;
                self.codemask = (1 << self.codesize) - 1;
                self.bufferindex = GIFTABLE;
                self.state = 2;
            }
            if self.bufferindex < GIFTABLE {
                // The rest of the last code's string, in one go.
                let from = self.bufferindex;
                self.bufferindex = GIFTABLE;
                let string = std::mem::take(&mut self.buffer);
                let done = self.put(&string[from..], im, imw);
                self.buffer = string;
                if let Some(done) = done {
                    return done;
                }
                continue;
            }
            while self.bitcount < self.codesize {
                if self.blocksize > 0 {
                    let c = buf[ptr];
                    ptr += 1;
                    self.blocksize -= 1;
                    self.bitbuffer |= (c as u32) << self.bitcount;
                    self.bitcount += 8;
                } else {
                    let bytes = buf.len() - ptr;
                    if bytes < 1 {
                        return Dec::Took(ptr);
                    }
                    let c = buf[ptr] as usize;
                    if bytes < c + 1 {
                        return Dec::Took(ptr);
                    }
                    self.blocksize = c;
                    ptr += 1;
                }
            }
            let mut c = self.bitbuffer & self.codemask;
            self.bitbuffer >>= self.codesize;
            self.bitcount -= self.codesize;
            if c == self.clear {
                if self.state != 2 {
                    self.state = 1;
                }
                continue;
            }
            if c == self.end {
                return Dec::Took(ptr);
            }
            if self.state == 2 {
                if c > self.clear {
                    return Dec::Failed(-2);
                }
                self.lastdata = c as u8;
                self.lastcode = c;
                self.state = 3;
            } else {
                let thiscode = c;
                if c > self.next {
                    return Dec::Failed(-2);
                }
                if c == self.next {
                    if self.bufferindex == 0 {
                        return Dec::Failed(-2);
                    }
                    self.bufferindex -= 1;
                    self.buffer[self.bufferindex] = self.lastdata;
                    c = self.lastcode;
                }
                while c >= self.clear {
                    if self.bufferindex == 0 || c as usize >= GIFTABLE {
                        return Dec::Failed(-2);
                    }
                    self.bufferindex -= 1;
                    self.buffer[self.bufferindex] = self.data[c as usize];
                    c = self.link[c as usize] as u32;
                }
                self.lastdata = c as u8;
                if (self.next as usize) < GIFTABLE {
                    self.data[self.next as usize] = c as u8;
                    self.link[self.next as usize] = self.lastcode as u16;
                    if self.next == self.codemask && self.codesize < 12 {
                        self.codesize += 1;
                        self.codemask = (1 << self.codesize) - 1;
                    }
                    self.next += 1;
                }
                self.lastcode = thiscode;
            }
            one[0] = self.lastdata;
            if let Some(done) = self.put(&one, im, imw) {
                return done;
            }
        }
    }

    /// The bytes `p` into the picture from where the decoder is; Some when
    /// the decode ends there (the picture whole, or an overrun).
    fn put(&mut self, p: &[u8], im: &mut [u8], imw: usize) -> Option<Dec> {
        if self.y >= self.ysize {
            return Some(Dec::Failed(-1));
        }
        for &v in p {
            im[(self.y + self.yoff) * imw + self.xoff + self.x] = v;
            self.x += 1;
            if self.x >= self.xsize && self.newline() {
                return Some(Dec::Done);
            }
        }
        None
    }
}

/// ImageFile.load for a GIF's tile: the picture's indices (or grey), or
/// Pillow's words.
fn gif_load(data: &[u8], g: &GifOpen) -> Result<Vec<u8>, String> {
    let (w, h) = (g.width as usize, g.height as usize);
    let mut im = Vec::new();
    im.try_reserve_exact(w * h).map_err(|_| "not enough memory".to_string())?;
    im.resize(w * h, g.transparency.unwrap_or(0));
    let (x0, y0, x1, y1) = g.rect;
    if x1 <= x0 || y1 <= y0 || x1 > g.width || y1 > g.height {
        return Err("tile cannot extend outside image".into());
    }
    let mut dec = GifDecoder::new(g);
    let mut pos = g.offset.min(data.len());
    let mut b: Vec<u8> = Vec::new();
    loop {
        let end = (pos + 65536).min(data.len());
        if end == pos {
            return Err(format!("image file is truncated ({} bytes not processed)", b.len()));
        }
        b.extend_from_slice(&data[pos..end]);
        pos = end;
        match dec.decode(&b, &mut im, w) {
            Dec::Took(n) => {
                b.drain(..n);
            }
            Dec::Done => return Ok(im),
            Dec::Failed(code) => {
                let what = match code {
                    -1 => "buffer overrun",
                    -2 => "broken data stream",
                    _ => "codec configuration error",
                };
                return Err(format!("{what} when reading image file"));
            }
        }
    }
}

/// `_read_pillow` for a GIF (`gif_open` having taken it): the memory check
/// for its mode, the load, and the pixels as handed on (P as RGB, or RGBA
/// when it has a transparent index; L as it is). Err: Pillow's words, or
/// the memory check's TooBig.
pub(crate) fn read_gif_opened(data: &[u8], g: &GifOpen, budget: Budget) -> Read {
    let per_pixel = match (g.mode, g.transparency) {
        (Mode::P, Some(_)) => 8,
        (Mode::P, None) => 4,
        _ => 5,
    };
    check_need(g.width as usize, g.height as usize, per_pixel, 16, budget, "GIF")?;
    let im = gif_load(data, g).map_err(Refused::Said)?;
    let colour = |i: u8| g.palette.get(i as usize).copied().unwrap_or([0; 3]);
    let (samples, channels) = match (g.mode, g.transparency) {
        (Mode::P, Some(t)) => {
            let mut v = Vec::with_capacity(im.len() * 4);
            for &i in &im {
                let [r, gg, b] = colour(i);
                v.extend_from_slice(&[r, gg, b, if i == t { 0 } else { 255 }]);
            }
            (v, 4)
        }
        (Mode::P, None) => (im.iter().flat_map(|&i| colour(i)).collect(), 3),
        _ => (im, 1),
    };
    Ok(Decoded { width: g.width as usize, height: g.height as usize, channels, samples: Samples::U8(samples), warning: None })
}

/// `_read_pillow(path)` for a GIF.
pub(crate) fn read_gif(path: &Path, data: &[u8], budget: Budget) -> Read {
    match gif_open(data) {
        Some(g) => read_gif_opened(data, &g, budget),
        None => Err(Refused::Said(cannot_identify(path))),
    }
}

// -- Image.open ----------------------------------------------------------------

/// The readers `_pillow_open` lets a file reach, in its order: Image.preinit's
/// six, then the rest in the order `Image.init` imports them.
const READERS: [&str; 27] = [
    "BMP", "DIB", "GIF", "JPEG", "PPM", "PNG", // Image.preinit's, tried first
    "AVIF", "BLP", "CUR", "PCX", "DCX", "DDS", "JPEG2000", "ICNS", "ICO", "IM", "TIFF", "MSP", "PCD", "PSD", "QOI",
    "SGI", "SUN", "TGA", "WEBP", "XBM", "XPM",
];

fn try_reader(name: &'static str, data: &[u8]) -> Step {
    let p = &data[..data.len().min(16)];
    let starts = |m: &[u8]| p.starts_with(m);
    let unported = |yes: bool| if yes { Step::Unported(name) } else { Step::Decline };
    match name {
        "BMP" if starts(b"BM") => bmp(data),
        "DIB" if p.len() >= 4 && matches!(u32le(p, 0), 12 | 40 | 52 | 56 | 64 | 108 | 124) => bitmap(data, "DIB", 0, 0, 0),
        "GIF" => unported(starts(b"GIF87a") || starts(b"GIF89a")),
        "JPEG" => unported(starts(b"\xFF\xD8\xFF")),
        "PPM" => unported(p.len() >= 2 && p[0] == b'P' && b"0123456fy".contains(&p[1])),
        "PNG" => unported(starts(b"\x89PNG\r\n\x1a\n")),
        "AVIF" => unported(p.get(4..8) == Some(b"ftyp") && matches!(p.get(8..12), Some(b"avif" | b"avis" | b"mif1" | b"msf1"))),
        "BLP" => unported(starts(b"BLP1") || starts(b"BLP2")),
        "CUR" if starts(b"\0\0\x02\0") => cur(data),
        "PCX" if p.len() >= 2 && p[0] == 10 && matches!(p[1], 0 | 2 | 3 | 5) => pcx(data),
        "DCX" => unported(p.len() >= 4 && u32le(p, 0) == 0x3ADE68B1),
        "DDS" => unported(starts(b"DDS ")),
        "JPEG2000" => unported(starts(b"\xff\x4f\xff\x51") || starts(b"\x00\x00\x00\x0cjP  \x0d\x0a\x87\x0a")),
        "ICNS" => unported(starts(b"icns")),
        "ICO" if starts(b"\0\0\x01\0") => ico(data),
        // IM has no accept: its header is lines of text ("Image type: ..."),
        // which no BMP, DIB, TGA or QOI begins with.
        "IM" => Step::Decline,
        "TIFF" => unported([&b"MM\x00\x2a"[..], b"II\x2a\x00", b"MM\x2a\x00", b"II\x00\x2a", b"MM\x00\x2b", b"II\x2b\x00"].iter().any(|m| starts(m))),
        "MSP" => unported(starts(b"DanM") || starts(b"LinS")),
        // PCD has no accept: "PCD_" 2048 bytes in.
        "PCD" => unported(data.get(2048..2052) == Some(b"PCD_")),
        "PSD" => unported(starts(b"8BPS")),
        "QOI" if starts(b"qoif") => qoi(data),
        "SGI" => unported(p.len() >= 2 && u16::from_be_bytes([p[0], p[1]]) == 474),
        "SUN" => unported(p.len() >= 4 && u32be(p, 0) == 0x59A66A95),
        "TGA" => tga(data),
        "WEBP" => unported(starts(b"RIFF") && p.get(8..12) == Some(b"WEBP")),
        // XBM's accept also takes "/*", but its parser wants the header's
        // "#define ..._width" first: a C comment is not XBM (an XPM is next).
        "XBM" => unported((starts(b"#define") || starts(b"\n#define") || starts(b"/*")) && xbm_head(data)),
        "XPM" => unported(starts(b"/* XPM */")),
        _ => Step::Decline,
    }
}

/// Whether the first 512 bytes match the start of `XbmImagePlugin.xbm_head`
/// (leading whitespace, `#define ..._width N`, `#define ..._height N`, and
/// `_bits[]` after them): the files Pillow's XBM reader opens.
fn xbm_head(data: &[u8]) -> bool {
    let head = &data[..data.len().min(512)];
    let mut at = head.iter().take_while(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)).count();
    for word in [&b"_width"[..], b"_height"] {
        let Some(rest) = head.get(at..) else { return false };
        if !rest.starts_with(b"#define") || !matches!(rest.get(7), Some(b' ' | b'\t')) {
            return false;
        }
        let line_end = rest.iter().position(|&b| b == b'\n' || b == b'\r').unwrap_or(rest.len());
        let line = &rest[..line_end];
        let Some(w) = line.windows(word.len()).rposition(|w| w == word) else { return false };
        let tail = &line[w + word.len()..];
        let spaces = tail.iter().take_while(|b| matches!(b, b' ' | b'\t')).count();
        let digits = tail[spaces..].iter().take_while(|b| b.is_ascii_digit()).count();
        if spaces == 0 || digits == 0 || spaces + digits != tail.len() || line_end == rest.len() {
            return false;
        }
        at += line_end + rest[line_end..].iter().take_while(|b| matches!(b, b'\n' | b'\r')).count();
    }
    head[at..].windows(7).any(|w| w == b"_bits[]")
}

/// The readers Pillow's `Image.open` imports for the file's extension
/// before it tries any (`_import_plugin_for_extension`, Pillow 12): in a
/// session that has not needed `Image.init` yet they are tried straight
/// after preinit's six, before the rest. Checked against Pillow in a fresh
/// process for every extension it registers (P5-6). The order differs
/// where two readers take the same file: a TGA with a 10-byte ID and no
/// colour map is a PCX to Pillow, but a `.tga` file is tried as TGA first.
fn first_for_extension(ext: &str) -> &'static [&'static str] {
    match ext {
        "avif" | "avifs" => &["AVIF"],
        "blp" => &["BLP"],
        "bw" | "rgb" | "rgba" | "sgi" => &["SGI"],
        "cur" => &["CUR"],
        "dcx" => &["PCX", "DCX"],
        "dds" => &["DDS"],
        "icb" | "tga" | "vda" | "vst" => &["TGA"],
        "icns" => &["JPEG2000", "ICNS"],
        "ico" => &["ICO"],
        "im" => &["IM"],
        "j2c" | "j2k" | "jp2" | "jpc" | "jpf" | "jpx" => &["JPEG2000"],
        "mpo" | "tif" | "tiff" => &["TIFF"],
        "msp" => &["MSP"],
        "pcd" => &["PCD"],
        "pcx" => &["PCX"],
        "psd" => &["PSD"],
        "qoi" => &["QOI"],
        "ras" => &["SUN"],
        "webp" => &["WEBP"],
        "xbm" => &["XBM"],
        "xpm" => &["XPM"],
        _ => &[],
    }
}

/// `_pillow_open(path)` on the file's bytes, as the first Pillow open of a
/// session tries the readers (`first_for_extension`): `ext` is the file's
/// extension, lower case, without its dot.
pub(crate) fn open(data: &[u8], ext: &str) -> Opened {
    let first = first_for_extension(ext);
    let order = READERS[..6].iter().chain(first).chain(READERS[6..].iter().filter(|r| !first.contains(r)));
    for &name in order {
        // IM has no test of its own: Pillow parses any file as IM, and its
        // first check is a line feed in the first 100 bytes. A `.im` file
        // that passes it is IM, a kind dropped here (PHASE5_DESIGN 4.10).
        if name == "IM" && ext == "im" && data[..data.len().min(100)].contains(&b'\n') {
            return Opened::Unported("IM");
        }
        match try_reader(name, data) {
            Step::Decline => {}
            Step::Open(img) => return Opened::Image(img),
            Step::Raise(why) => return Opened::Raised(why),
            Step::Unported(what) => return Opened::Unported(what),
        }
    }
    Opened::Declined
}

// -- ImageFile.load --------------------------------------------------------------

/// The raw decoder (RawDecode.c) on the file from `offset`: lines of
/// `(w * bits + 7) / 8` bytes, `stride - that` bytes of padding after each
/// but the last, in ImageFile.load's loop: a file that ends first is
/// "image file is truncated (N bytes not processed)", N being what the
/// decoder had not taken (the start of a line or of its padding).
fn raw_decode(data: &[u8], img: &Image, offset: u64, raw: Raw, stride: u64, ystep: i32, out: &mut [u8]) -> Result<(), String> {
    let (w, h) = (img.width as usize, img.height as usize);
    let core = img.mode.core();
    let avail = data.len().saturating_sub(offset.min(data.len() as u64) as usize);
    if avail == 0 {
        return Err("image file is truncated (0 bytes not processed)".into());
    }
    let bytes = (img.width as u128 * raw.bits() as u128).div_ceil(8) as u64;
    let skip = if stride != 0 {
        if stride < bytes {
            return Err("codec configuration error when reading image file".into());
        }
        stride - bytes
    } else {
        0
    };
    let src = &data[offset as usize..];
    let mut pos = 0usize;
    for k in 0..h {
        if ((avail - pos) as u64) < bytes {
            return Err(format!("image file is truncated ({} bytes not processed)", avail - pos));
        }
        let y = if ystep < 0 { h - 1 - k } else { k };
        raw.unpack(&src[pos..pos + bytes as usize], w, &mut out[y * w * core..(y + 1) * w * core]);
        pos += bytes as usize;
        if k + 1 < h {
            if ((avail - pos) as u64) < skip {
                return Err(format!("image file is truncated ({} bytes not processed)", avail - pos));
            }
            pos += skip as usize;
        }
    }
    Ok(())
}

/// The memory-mapped road ImageFile.load takes for a raw tile whose raw
/// mode is the image's mode L or P: when the file holds `height` lines of
/// `max(stride, width)` bytes, each line is the `width` bytes at its
/// stride (which may overlap the next when the stride is shorter: a 4-bit
/// grey BMP), with no padding bookkeeping. None: the file is too short
/// ("buffer is not large enough", caught), the raw decoder reads it.
fn mapped_decode(data: &[u8], img: &Image, offset: u64, stride: u64, ystep: i32, out: &mut [u8]) -> Option<()> {
    let (w, h) = (img.width as u128, img.height as u128);
    let line = (stride as u128).max(w);
    if offset as u128 + h * line > data.len() as u128 {
        return None;
    }
    let (w, h) = (w as usize, h as usize);
    // map_buffer's stride: the tile's, or the width when it is 0
    let stride = if stride == 0 { w } else { stride as usize };
    for k in 0..h {
        let y = if ystep < 0 { h - 1 - k } else { k };
        let at = offset as usize + k * stride;
        out[y * w..(y + 1) * w].copy_from_slice(&data[at..at + w]);
    }
    Some(())
}

/// Python's `BmpRleDecoder.decode`, then `set_as_raw` ("not enough image
/// data" when the file ends first).
fn bmp_rle(data: &[u8], img: &Image, offset: u64, rle4: bool, ystep: i32, out: &mut [u8]) -> Result<(), String> {
    let (xsize, ysize) = (img.width as usize, img.height as usize);
    let dest = xsize * ysize;
    let mut fd = offset.min(data.len() as u64) as usize;
    let read = |fd: &mut usize, n: usize| -> &[u8] {
        let s = &data[*fd..(*fd + n).min(data.len())];
        *fd += s.len();
        s
    };
    let mut buf: Vec<u8> = Vec::with_capacity(dest);
    let mut x = 0usize;
    while buf.len() < dest {
        let pixels = read(&mut fd, 1).first().copied();
        let byte = read(&mut fd, 1).first().copied();
        let (Some(num), Some(byte)) = (pixels, byte) else { break };
        let mut num = num as usize;
        if num != 0 {
            if x + num > xsize {
                num = xsize.saturating_sub(x);
            }
            if rle4 {
                for i in 0..num {
                    buf.push(if i % 2 == 0 { byte >> 4 } else { byte & 15 });
                }
            } else {
                buf.extend(std::iter::repeat_n(byte, num));
            }
            x += num;
        } else if byte == 0 {
            while buf.len() % xsize != 0 {
                buf.push(0);
            }
            x = 0;
        } else if byte == 1 {
            break;
        } else if byte == 2 {
            let d = read(&mut fd, 2);
            if d.len() < 2 {
                break;
            }
            let (right, up) = (d[0] as usize, d[1] as usize);
            let n = (dest - buf.len()).min(right + up * xsize);
            buf.extend(std::iter::repeat_n(0, n));
            x = buf.len() % xsize;
        } else {
            let count = (dest - buf.len()).min(byte as usize);
            let byte_count = if rle4 { count.div_ceil(2) } else { count };
            let got = read(&mut fd, byte_count);
            if rle4 {
                for (i, &b) in got.iter().enumerate() {
                    buf.push(b >> 4);
                    if i * 2 + 1 < count {
                        buf.push(b & 15);
                    }
                }
            } else {
                buf.extend_from_slice(got);
            }
            if got.len() < byte_count || buf.len() == dest {
                break;
            }
            x += byte as usize;
            if fd % 2 != 0 {
                fd += 1; // seek(1, SEEK_CUR), past the end too
            }
        }
    }
    if !matches!(img.mode, Mode::P | Mode::One | Mode::L) {
        return Err("unknown raw mode for given image mode".into());
    }
    if buf.len() < dest {
        return Err("not enough image data".into());
    }
    for k in 0..ysize {
        let y = if ystep < 0 { ysize - 1 - k } else { k };
        let line = &buf[k * xsize..(k + 1) * xsize];
        let row = &mut out[y * xsize..(y + 1) * xsize];
        if img.mode == Mode::One {
            // raw mode L into a mode 1 picture: anything but 0 is white
            for (o, &v) in row.iter_mut().zip(line) {
                *o = if v != 0 { 255 } else { 0 };
            }
        } else {
            row.copy_from_slice(line);
        }
    }
    Ok(())
}

/// TgaRleDecode.c (Pillow 13's) in ImageFile.load's loop: packets of a
/// repeated pixel or of literal pixels. A repeat packet may not run past
/// the end of its line ("buffer overrun"); a literal packet goes on into
/// the next lines (what is past the last line is dropped). A file that
/// ends first is "image file is truncated (N bytes not processed)", N the
/// bytes of the packet it ended in.
fn tga_rle(data: &[u8], img: &Image, offset: u64, raw: Raw, ystep: i32, depth: usize, out: &mut [u8]) -> Result<(), String> {
    let (w, h) = (img.width as usize, img.height as usize);
    let core = img.mode.core();
    let line = (w * raw.bits() as usize).div_ceil(8);
    let start = offset.min(data.len() as u64) as usize;
    let src = &data[start..];
    if src.is_empty() {
        return Err("image file is truncated (0 bytes not processed)".into());
    }
    let mut buffer = vec![0u8; line];
    let (mut x, mut k, mut p) = (0usize, 0usize, 0usize);
    loop {
        if p >= src.len() {
            return Err("image file is truncated (0 bytes not processed)".into());
        }
        let n = depth * ((src[p] & 0x7f) as usize + 1);
        let run = src[p] & 0x80 != 0;
        let need = 1 + if run { depth } else { n };
        if src.len() - p < need {
            return Err(format!("image file is truncated ({} bytes not processed)", src.len() - p));
        }
        if run && x + n > line {
            return Err("buffer overrun when reading image file".into());
        }
        let body = &src[p + 1..p + need];
        p += need;
        let mut j = 0;
        while j < n {
            let take = (n - j).min(line - x);
            for i in 0..take {
                buffer[x + i] = if run { body[(j + i) % depth] } else { body[j + i] };
            }
            x += take;
            j += take;
            if x >= line {
                let y = if ystep < 0 { h - 1 - k } else { k };
                raw.unpack(&buffer, w, &mut out[y * w * core..(y + 1) * w * core]);
                x = 0;
                k += 1;
                if k >= h {
                    return Ok(());
                }
            }
        }
    }
}

/// Python's `QoiDecoder.decode`, then `set_as_raw`.
fn qoi_decode(data: &[u8], img: &Image, offset: u64, out: &mut [u8]) -> Result<(), String> {
    let bands = img.mode.core();
    let dest = img.width as usize * img.height as usize * bands;
    let mut seen: [Option<[u8; 4]>; 64] = [None; 64];
    let mut prev = [0u8, 0, 0, 255];
    let mut fd = (offset as usize).min(data.len());
    let mut n = 0usize;
    let put = |out: &mut [u8], n: &mut usize, v: &[u8; 4]| {
        if *n < dest {
            let k = bands.min(dest - *n);
            out[*n..*n + k].copy_from_slice(&v[..k]);
        }
        *n += bands;
    };
    while n < dest {
        let Some(&byte) = data.get(fd) else { break };
        fd += 1;
        let value: [u8; 4];
        if byte == 0xFE {
            let Some(rgb) = data.get(fd..fd + 3) else { break };
            fd += 3;
            value = [rgb[0], rgb[1], rgb[2], prev[3]];
        } else if byte == 0xFF {
            let Some(v) = data.get(fd..fd + 4) else { break };
            fd += 4;
            value = [v[0], v[1], v[2], v[3]];
        } else {
            match byte >> 6 {
                0 => value = seen[(byte & 63) as usize].unwrap_or([0, 0, 0, 0]),
                1 => {
                    let d = |v: u8, s: u8| v.wrapping_add((byte >> s) & 3).wrapping_sub(2);
                    value = [d(prev[0], 4), d(prev[1], 2), d(prev[2], 0), prev[3]];
                }
                2 => {
                    let Some(&second) = data.get(fd) else { break };
                    fd += 1;
                    let dg = (byte & 63) as i32 - 32;
                    let dr = (second >> 4) as i32 - 8;
                    let db = (second & 15) as i32 - 8;
                    let f = |v: u8, d: i32| (v as i32 + dg + d).rem_euclid(256) as u8;
                    value = [f(prev[0], dr), f(prev[1], 0), f(prev[2], db), prev[3]];
                }
                _ => {
                    for _ in 0..(byte & 63) as usize + 1 {
                        put(out, &mut n, &prev);
                    }
                    continue;
                }
            }
        }
        prev = value;
        let hash = (value[0] as usize * 3 + value[1] as usize * 5 + value[2] as usize * 7 + value[3] as usize * 11) % 64;
        seen[hash] = Some(value);
        put(out, &mut n, &value);
    }
    if n < dest {
        return Err("not enough image data".into());
    }
    Ok(())
}

/// `ImageFile.load` for a picture `open` gave: the picture in the mode's
/// bytes a pixel, or Pillow's words.
fn load(data: &[u8], img: &Image) -> Result<Vec<u8>, String> {
    if matches!(img.tile, Tile::None) {
        return Err("cannot load this image".into());
    }
    if img.palette.as_ref().is_some_and(|p| p.1) && img.mode == Mode::P {
        return Err("invalid palette size".into());
    }
    let n = img.width as usize * img.height as usize * img.mode.core();
    let mut out = Vec::new();
    out.try_reserve_exact(n).map_err(|_| "not enough memory".to_string())?;
    out.resize(n, 0);
    match img.tile {
        Tile::None => unreachable!(),
        Tile::BadRaw => return Err("unknown raw mode for given image mode".into()),
        Tile::Raw { offset, raw, stride, ystep } => {
            let mapped = matches!((img.mode, raw), (Mode::L, Raw::L8) | (Mode::P, Raw::P8));
            if !(mapped && mapped_decode(data, img, offset, stride, ystep, &mut out).is_some()) {
                raw_decode(data, img, offset, raw, stride, ystep, &mut out)?;
            }
        }
        Tile::BmpRle { offset, rle4, ystep } => bmp_rle(data, img, offset, rle4, ystep, &mut out)?,
        Tile::TgaRle { offset, raw, ystep, depth } => tga_rle(data, img, offset, raw, ystep, depth, &mut out)?,
        Tile::Qoi { offset } => qoi_decode(data, img, offset, &mut out)?,
        Tile::Pcx { offset, raw, bytes } => pcx_decode(data, img, offset, raw, bytes, &mut out)?,
    }
    if img.tga {
        // load_end: a TGA 2.0 footer whose extension says the alpha is no
        // attribute makes it opaque; then the left-to-right flip.
        if img.mode == Mode::Rgba {
            if data.len() < 26 {
                return Err("[Errno 22] Invalid argument".into());
            }
            let footer = &data[data.len() - 26..];
            if footer.ends_with(b"TRUEVISION-XFILE.\x00") {
                let ext = u32le(footer, 0) as usize;
                if ext != 0 && data.get(ext + 494) == Some(&0) {
                    out.chunks_exact_mut(4).for_each(|p| p[3] = 255);
                }
            }
        }
        if img.flip {
            let (w, c) = (img.width as usize, img.mode.core());
            for row in out.chunks_exact_mut(w * c) {
                for x in 0..w / 2 {
                    for k in 0..c {
                        row.swap(x * c + k, (w - 1 - x) * c + k);
                    }
                }
            }
        }
        if img.palette.is_some() && !matches!(img.mode, Mode::P | Mode::L | Mode::La) {
            // Image.load realising the palette of a picture that has no use for one
            return Err("unrecognized image mode".into());
        }
    }
    Ok(out)
}

/// `struct.error`'s words for `unpack_from` of `need` bytes from `have`.
fn struct_words(need: usize, have: usize) -> String {
    format!("unpack_from requires a buffer of at least {need} bytes for unpacking {need} bytes at offset 0 (actual buffer size is {have})")
}

/// `BmpImagePlugin.DibImageFile` on the file from `at`, as `IcoFile.frame`
/// opens a picture that is not a PNG: the picture with its height halved
/// (the rows below are the AND mask), and where its rows start. Err: the
/// words Pillow raises with.
///
/// Err: the words, and whether Pillow raised them as a SyntaxError (its
/// struct.error and the like at open), which `Image.open` takes as "not
/// this format" when the icon is opened through it.
pub(crate) fn ico_dib(data: &[u8], at: usize) -> Result<(Image, u64), (String, bool)> {
    let declined = |why: String| (why, true);
    match bitmap(data, "DIB", at, 0, 0) {
        Step::Open(mut img) => {
            img.height /= 2; // int(size[1] / 2)
            let offset = match img.tile {
                Tile::Raw { offset, .. } | Tile::BmpRle { offset, .. } => offset,
                _ => 0,
            };
            Ok((img, offset))
        }
        Step::Raise(why) => Err((why, false)),
        Step::Unported(what) => Err((format!("{what} is not ported"), false)),
        Step::Decline => {
            // bitmap() declines on struct.error (the header's size, or the
            // bit-field masks) and on a size of nothing.
            let rest = data.get(at..).unwrap_or(&[]);
            if rest.len() < 4 {
                return Err(declined(struct_words(4, rest.len())));
            }
            let size = u32le(rest, 0) as usize;
            if size >= 40 && rest.len() >= size && u32le(rest, 16) == 3 && size - 4 < 48 {
                return Err(declined(struct_words(4, rest.len().saturating_sub(size).min(4))));
            }
            Err(declined("not identified by this driver".into()))
        }
    }
}

/// `ImageFile.load` of an opened picture, then `convert("RGBA")`.
pub(crate) fn load_rgba(data: &[u8], img: &Image) -> Result<Vec<u8>, String> {
    let pixels = load(data, img)?;
    let colours = img.palette.as_ref().map(|p| &p.0[..]).unwrap_or(&[]);
    Ok(match img.mode {
        Mode::P => pixels.iter().flat_map(|&i| {
            let [r, g, b] = colours.get(i as usize).copied().unwrap_or([0; 3]);
            [r, g, b, 255]
        }).collect(),
        Mode::One | Mode::L => pixels.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        Mode::La => pixels.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        Mode::Rgb => pixels.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        Mode::Rgba => pixels,
    })
}

/// `_read_pillow` for a picture `open` gave: its memory check, `load`, and
/// the pixels as it hands them on (P and 1 as RGB). Err: Pillow's words
/// (`Refused::Said`), or the memory check's TooBig.
pub(crate) fn read_image(data: &[u8], img: &Image, budget: Budget) -> Read {
    check_need(img.width as usize, img.height as usize, img.mode.per_pixel(), 16, budget, img.format)?;
    let pixels = load(data, img).map_err(Refused::Said)?;
    let (pixels, channels) = match img.mode {
        Mode::P => {
            let colours = img.palette.as_ref().map(|p| &p.0[..]).unwrap_or(&[]);
            let rgb = pixels.iter().flat_map(|&i| colours.get(i as usize).copied().unwrap_or([0; 3])).collect();
            (rgb, 3)
        }
        Mode::One => (pixels.iter().flat_map(|&v| [v; 3]).collect(), 3),
        m => (pixels, m.core()),
    };
    Ok(Decoded { width: img.width as usize, height: img.height as usize, channels, samples: Samples::U8(pixels), warning: None })
}

/// `_read_pillow(path)`: `open`, then `read_image`. Ok: the pixels and
/// Pillow's name for the format.
pub(crate) fn read(path: &Path, data: &[u8], budget: Budget) -> Result<(Decoded, &'static str), Refused> {
    match open(data, &extension(path)) {
        Opened::Image(img) => Ok((read_image(data, &img, budget)?, img.format)),
        Opened::Raised(why) => Err(Refused::Said(why)),
        Opened::Declined => Err(Refused::Said(cannot_identify(path))),
        Opened::Unported(what) => Err(super::later(format!("Pillow's {what} reader would read it (not ported)"))),
    }
}

/// `formats.identify`'s `_pillow_open` for a file nothing else names:
/// `Kind::Pillow` when Pillow opens it with a reader ported here; the kind
/// when the reader that takes it is one of a kind this version drops
/// (PHASE5_DESIGN 4.10, its own test in Pillow's order); else None.
pub(crate) fn identify(path: &Path, data: &[u8]) -> Option<Kind> {
    match open(data, &extension(path)) {
        Opened::Image(_) => Some(Kind::Pillow),
        Opened::Unported(name) => dropped_kind(name),
        Opened::Raised(_) | Opened::Declined => None,
    }
}

/// The dropped kind Pillow's reader `name` reads, if it is one.
fn dropped_kind(name: &str) -> Option<Kind> {
    Some(match name {
        "ICNS" => Kind::Icns,
        "SGI" => Kind::Sgi,
        "XBM" => Kind::Xbm,
        "XPM" => Kind::Xpm,
        "SUN" => Kind::Sun,
        "MSP" => Kind::Msp,
        "DCX" => Kind::Dcx,
        "BLP" => Kind::Blp,
        "IM" => Kind::Im,
        "PCD" => Kind::Pcd,
        _ => return None,
    })
}

/// The file's extension as `os.path.splitext` gives it, lower case, without
/// its dot.
fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_decoder_leaves_the_partial_line() {
        // 3 x 2, 24-bit, stride 12 (9 bytes and 3 of padding): 20 bytes in
        // is one line, its padding and 8 bytes of the next.
        let img = Image::new("BMP", Mode::Rgb, 3, 2, Tile::None);
        let data = vec![7u8; 20];
        let mut out = vec![0u8; 18];
        let e = raw_decode(&data, &img, 0, Raw::Bgr, 12, -1, &mut out).unwrap_err();
        assert_eq!(e, "image file is truncated (8 bytes not processed)");
        let e = raw_decode(&data[..10], &img, 0, Raw::Bgr, 12, -1, &mut out).unwrap_err();
        assert_eq!(e, "image file is truncated (1 bytes not processed)");
        assert!(raw_decode(&vec![7u8; 21], &img, 0, Raw::Bgr, 12, -1, &mut out).is_ok());
    }

    #[test]
    fn readers_in_pillows_order() {
        // A TGA with a 10-byte ID and no colour map is a PCX to Pillow first.
        let mut t = vec![10u8, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 2, 0, 24, 0];
        t.extend_from_slice(&[0u8; 10 + 12 + 60]);
        assert!(matches!(open(&t, "pcx"), Opened::Raised(w) if w == "unknown PCX mode"));
        // ... unless it is called .tga, and Pillow has imported its TGA reader first.
        assert!(matches!(open(&t, "tga"), Opened::Image(i) if i.format == "TGA"));
        // One with no ID starts as a CUR with no cursors: TGA reads it.
        t[0] = 0;
        assert!(matches!(open(&t, ""), Opened::Image(i) if i.format == "TGA" && i.mode == Mode::Rgb));
        // A headerless DIB.
        let mut d = vec![40u8, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 1, 0, 24, 0];
        d.extend_from_slice(&[0u8; 24 + 8]);
        assert!(matches!(open(&d, "dib"), Opened::Image(i) if i.format == "DIB"));
        assert!(matches!(open(b"BM\0\0", "bmp"), Opened::Declined));
    }
}
