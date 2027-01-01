//! FITS (SPEED_PLAN 1.6; T17): a port of `_plan_fits` and `_fits_filler`
//! (imaging.py:1196-1215, 1503-1517) and of `formats.fits_open`,
//! `_fits_cards`, `fits_stretch` (formats.py:1496-1610, 1809-1862).
//!
//! - The header is walked as `fits_open` walks it: 2880-byte blocks of
//!   80-character cards, HDU after HDU, until the first image (or a
//!   tile-compressed image, `tiles.rs`). Its numbers follow Python's `int()`.
//! - The pixels are read from the mapped file (big-endian, as stored), or
//!   from the tiles unpacked at open, a band at a time on the pool.
//! - Display bytes come from `fits_stretch`: 8-bit files as they are (turned
//!   over for a negative BSCALE), the rest through the auto-stretch of
//!   `tiff::tone` (black and white points from a sample, the midtones curve),
//!   with BLANK pixels black; 16-bit files through a lookup table.
//!
//! Every error is final (`_plan_fits` marks it so: a FITS file is not handed
//! to another reader). Numbers too big for 128 bits and file positions past
//! 2**63 are a damaged header's.

mod tiles;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::budget::Budget;
use crate::error::Error;
use crate::mapped::Mapped;
use crate::messages;
use crate::sniff::Kind;
use crate::store::{Fill, Header, Plan};
use crate::text::py_strip;
use crate::tiff::tone::{black_white, tone, Stretch};
use crate::work::{spread, workers_for_in};
use crate::{BAND, RAM_SHARE};

/// `formats._FITS_BAD_HEADER`.
pub const BAD_HEADER: &str = "This FITS file's header is damaged (what it says about the picture makes no sense), so it can't be opened. Get a fresh copy of the file.";

/// fits_open's refusal when the blocks run out before an image.
pub const NO_PICTURE: &str = "There is no picture in this FITS file: it holds only tables or notes, or it was cut short before the picture began.";

const BLOCK: usize = 2880;

/// A card's value, as `_fits_cards` makes it.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i128),
    /// A whole number too big for i128 (Python keeps it exactly); true: negative.
    Big(bool),
    Float(f64),
    Str(String),
}

/// Why a header number could not be had.
#[derive(Debug, PartialEq)]
pub(crate) enum Bad {
    /// Python's ValueError, TypeError or OverflowError, or a number no file can
    /// have: the header is damaged.
    Header,
}

pub(crate) type Cards = HashMap<String, Value>;

/// The characters of a block as Python's `decode("ascii", "replace")` gives them.
fn chars(bytes: &[u8]) -> Vec<char> {
    bytes.iter().map(|&b| if b < 0x80 { b as char } else { '\u{FFFD}' }).collect()
}

/// `_fits_cards(block)`: the cards of one block, and whether END was among them.
pub fn cards_of(block: &[u8]) -> (Vec<(String, Value)>, bool) {
    let mut out = Vec::new();
    for card in block.chunks(80) {
        let card = chars(card);
        let key: String = card.iter().take(8).collect();
        let key = py_strip(&key).to_string();
        if key == "END" {
            return (out, true);
        }
        let eq: String = card.iter().skip(8).take(2).collect();
        if eq != "= " {
            continue;
        }
        let text: String = card.iter().skip(10).collect();
        let text = py_strip(&text);
        let value = if let Some(rest) = text.strip_prefix('\'') {
            // text[1:close if close > 0 else None].strip()
            let inner = match rest.find('\'') {
                Some(close) => &rest[..close],
                None => rest,
            };
            Value::Str(py_strip(inner).to_string())
        } else {
            let text = py_strip(text.split('/').next().unwrap_or(""));
            if text == "T" || text == "F" {
                Value::Bool(text == "T")
            } else if let Some(v) = py_int_text(text) {
                v
            } else if let Some(f) = py_float_text(&text.replace('D', "E")) {
                Value::Float(f)
            } else {
                Value::Str(text.to_string())
            }
        };
        out.push((key, value));
    }
    (out, false)
}

/// Python's `int(text)` for a str: None where it raises ValueError.
fn py_int_text(text: &str) -> Option<Value> {
    let t = py_strip(text);
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let clean = py_digits(digits)?;
    match clean.parse::<i128>() {
        Ok(v) => Some(Value::Int(if neg { -v } else { v })),
        Err(_) => Some(Value::Big(neg)),
    }
}

/// ASCII digits with single underscores between them (Python's literal
/// rules for `int()` and `float()`), underscores taken out; None otherwise.
fn py_digits(s: &str) -> Option<String> {
    let b = s.as_bytes();
    if b.is_empty() || !b[0].is_ascii_digit() || !b[b.len() - 1].is_ascii_digit() {
        return None;
    }
    let mut out = String::with_capacity(b.len());
    let mut last_us = false;
    for &c in b {
        if c == b'_' {
            if last_us {
                return None;
            }
            last_us = true;
        } else if c.is_ascii_digit() {
            last_us = false;
            out.push(c as char);
        } else {
            return None;
        }
    }
    Some(out)
}

/// Python's `float(text)` for a str: None where it raises ValueError.
fn py_float_text(text: &str) -> Option<f64> {
    let t = py_strip(text);
    let lower = t.to_ascii_lowercase();
    let (sign, body) = match lower.as_bytes().first() {
        Some(b'-') => (-1.0, &lower[1..]),
        Some(b'+') => (1.0, &lower[1..]),
        _ => (1.0, lower.as_str()),
    };
    match body {
        "inf" | "infinity" => return Some(sign * f64::INFINITY),
        "nan" => return Some(f64::NAN),
        _ => {}
    }
    // digits[.digits][e[+-]digits], each run of digits with Python's underscores.
    let (mant, exp) = match body.find('e') {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    let (int_part, frac) = match mant.find('.') {
        Some(i) => (&mant[..i], Some(&mant[i + 1..])),
        None => (mant, None),
    };
    let int_clean = if int_part.is_empty() { String::new() } else { py_digits(int_part)? };
    let frac_clean = match frac {
        Some("") | None => String::new(),
        Some(f) => py_digits(f)?,
    };
    if int_clean.is_empty() && frac_clean.is_empty() {
        return None;
    }
    let mut s = format!("{int_clean}.{frac_clean}");
    if s == "." {
        return None;
    }
    if s.ends_with('.') {
        s.push('0');
    }
    if s.starts_with('.') {
        s.insert(0, '0');
    }
    if let Some(e) = exp {
        let (es, ed) = match e.as_bytes().first() {
            Some(b'-') => ("-", &e[1..]),
            Some(b'+') => ("", &e[1..]),
            _ => ("", e),
        };
        let ed = py_digits(ed)?;
        s = format!("{s}e{es}{ed}");
    }
    let v: f64 = s.parse().ok()?;
    Some(sign * v)
}

/// Python's `int(value)` for a card's value (`default` when missing).
pub(crate) fn int_of(cards: &Cards, key: &str, default: i128) -> Result<i128, Bad> {
    match cards.get(key) {
        None => Ok(default),
        Some(v) => int_value(v),
    }
}

pub(crate) fn int_value(v: &Value) -> Result<i128, Bad> {
    match v {
        Value::Bool(b) => Ok(*b as i128),
        Value::Int(i) => Ok(*i),
        Value::Big(_) => Err(Bad::Header),
        Value::Float(f) => {
            if f.is_nan() {
                Err(Bad::Header)
            } else if f.abs() >= 1.7e38 {
                Err(Bad::Header)
            } else {
                Ok(f.trunc() as i128)
            }
        }
        Value::Str(s) => match py_int_text(s) {
            Some(Value::Int(i)) => Ok(i),
            Some(_) => Err(Bad::Header),
            None => Err(Bad::Header),
        },
    }
}

/// Python's `str(value).strip()` where only a str can matter (the others
/// never equal the words compared with): None for a value that isn't one.
pub(crate) fn str_of<'a>(cards: &'a Cards, key: &str) -> Option<&'a str> {
    match cards.get(key) {
        Some(Value::Str(s)) => Some(py_strip(s)),
        _ => None,
    }
}

/// Bytes a sample of each BITPIX, as `_FITS_DTYPES` has them.
pub(crate) fn dtype_size(bitpix: i128) -> Option<usize> {
    match bitpix {
        8 => Some(1),
        16 => Some(2),
        32 => Some(4),
        64 => Some(8),
        -32 => Some(4),
        -64 => Some(8),
        _ => None,
    }
}

/// Where the pixels are: big-endian, planes x rows x columns.
pub(crate) enum Pixels {
    /// The file, mapped; the image starts at this offset.
    Mapped(Arc<Mapped>, usize),
    /// Unpacked from tiles (stored big-endian too, so one reader serves both).
    /// (Empty where only the header is wanted: `How::facts`.)
    Packed(Vec<u8>),
}

impl Pixels {
    fn bytes(&self) -> &[u8] {
        match self {
            Pixels::Mapped(m, at) => &m.bytes()[*at..],
            Pixels::Packed(v) => v,
        }
    }
}

/// What `fits_open` hands back.
pub struct Info {
    pub width: usize,
    pub height: usize,
    /// 3 (red, green, blue) or 1.
    pub planes: usize,
    pub bitpix: i32,
    pub top_down: bool,
    /// The stored whole number that means "no value" (integer files only).
    pub blank: Option<i128>,
    pub invert: bool,
    /// The file held its pixels as compressed tiles.
    pub packed: bool,
    pixels: Pixels,
}

fn bad_to_error(b: Bad) -> Error {
    match b {
        Bad::Header => Error::damaged(BAD_HEADER),
    }
}

/// What one HDU's header says to do next.
enum Step {
    /// A tile-compressed image: unpack it (`_fits_tiles`).
    Tiles,
    /// The image: BITPIX and the axis lengths.
    Image(i128, Vec<i128>),
    /// Not an image: the next header starts here.
    Next(i128),
}

/// The body of `fits_open`'s `try` for one HDU (formats.py:1569-1587).
fn hdu_step(cards: &Cards, offset: usize) -> Result<Step, Bad> {
    let too_big = Bad::Header;
    let bitpix = int_of(cards, "BITPIX", 0)?;
    let naxis = int_of(cards, "NAXIS", 0)?;
    if !(0..=999).contains(&naxis) {
        // the FITS standard's own limit; it is a loop count here
        return Err(Bad::Header);
    }
    let mut dims = Vec::with_capacity(naxis as usize);
    for i in 0..naxis {
        dims.push(int_of(cards, &format!("NAXIS{}", i + 1), 0)?);
    }
    let kind = match cards.get("XTENSION") {
        None => Some("IMAGE"),
        Some(Value::Str(s)) => Some(py_strip(s)),
        Some(_) => None,
    };
    if kind == Some("BINTABLE") && cards.get("ZIMAGE") == Some(&Value::Bool(true)) {
        return Ok(Step::Tiles);
    }
    if kind == Some("IMAGE") && dims.len() >= 2 && dims.iter().all(|&d| d > 0) && dtype_size(bitpix).is_some() {
        return Ok(Step::Image(bitpix, dims));
    }
    let count: i128 = if dims.is_empty() { 0 } else { dims.iter().try_fold(1i128, |a, &d| a.checked_mul(d)).ok_or(Bad::Header)? };
    let gcount = int_of(cards, "GCOUNT", 1)?;
    let pcount = int_of(cards, "PCOUNT", 0)?;
    // abs(bitpix) // 8 * GCOUNT * (PCOUNT + count)
    let skip = (bitpix.checked_abs().ok_or(Bad::Header)? / 8)
        .checked_mul(gcount)
        .and_then(|v| pcount.checked_add(count).and_then(|p| v.checked_mul(p)))
        .ok_or(Bad::Header)?;
    if skip < 0 {
        // would step backwards and read this header again, for ever
        return Err(Bad::Header);
    }
    let next = (skip / BLOCK as i128 + (skip % BLOCK as i128 != 0) as i128)
        .checked_mul(BLOCK as i128)
        .and_then(|v| v.checked_add(offset as i128))
        .ok_or(too_big)?;
    if next > i64::MAX as i128 {
        // Python's seek fails there (OverflowError), outside its try.
        return Err(Bad::Header);
    }
    Ok(Step::Next(next))
}

/// `formats.fits_open(path, budget, threads)` on the file's bytes (`size`
/// is the file's size). Errors are those `fits_open` raises.
pub fn fits_open(data: Arc<Mapped>, budget: Option<f64>, threads: usize) -> Result<Info, Error> {
    let bytes = data.bytes();
    let size = bytes.len();
    if bytes.len() < 6 || &bytes[..6] != b"SIMPLE" {
        return Err(Error::value("not a FITS file"));
    }
    let mut pos: usize = 0;
    let mut packed: Option<Vec<u8>> = None;
    let (cards, offset, bitpix, dims) = loop {
        let mut cards: Cards = HashMap::new();
        loop {
            let Some(block) = pos.checked_add(BLOCK).and_then(|end| bytes.get(pos..end)) else {
                return Err(Error::damaged(NO_PICTURE));
            };
            pos += BLOCK;
            let (part, end) = cards_of(block);
            for (k, v) in part {
                cards.insert(k, v);
            }
            if end {
                break;
            }
        }
        let offset = pos;
        match hdu_step(&cards, offset).map_err(bad_to_error)? {
            Step::Tiles => {
                let (bp, dims, out) = tiles::unpack(bytes, &cards, offset, size, budget, threads)?;
                packed = Some(out);
                break (cards, offset, bp, dims);
            }
            Step::Image(bp, dims) => break (cards, offset, bp, dims),
            Step::Next(next) => {
                // A position past the end: the next read comes back short.
                pos = next.min(size as i128 + 1) as usize;
            }
        }
    };
    let (width, height) = (dims[0], dims[1]);
    let planes: i128 = if dims.len() > 2 {
        dims[2..].iter().try_fold(1i128, |a, &d| a.checked_mul(d)).ok_or_else(|| bad_to_error(Bad::Header))?
    } else {
        1
    };
    let bpp = dtype_size(bitpix).expect("checked") as i128;
    let pixels = match packed {
        None => {
            let need = planes
                .checked_mul(height)
                .and_then(|v| v.checked_mul(width))
                .and_then(|v| v.checked_mul(bpp))
                .and_then(|v| v.checked_add(offset as i128))
                .ok_or_else(|| bad_to_error(Bad::Header))?;
            if need > size as i128 {
                return Err(Error::damaged(messages::incomplete("FITS", size as u64, need as u128)));
            }
            Pixels::Mapped(data.clone(), offset)
        }
        Some(out) => Pixels::Packed(out),
    };
    let blank = match cards.get("BLANK") {
        Some(Value::Int(i)) if bitpix > 0 => Some(*i),
        // A whole number past 128 bits never equals a stored one.
        Some(Value::Big(_)) if bitpix > 0 => Some(i128::MAX),
        _ => None,
    };
    let invert = match cards.get("BSCALE") {
        Some(Value::Int(i)) => *i < 0,
        Some(Value::Big(neg)) => *neg,
        Some(Value::Float(f)) => *f < 0.0,
        _ => false,
    };
    let top_down = matches!(cards.get("ROWORDER"), Some(Value::Str(s)) if py_strip(s).to_uppercase() == "TOP-DOWN");
    if width > u32::MAX as i128 || height > u32::MAX as i128 {
        let need = width as f64 * height as f64 * 3.0;
        return Err(Error::too_big(messages::check_need("FITS", width as u64, height as u64, need, budget.unwrap_or(0.0))));
    }
    Ok(Info {
        width: width as usize,
        height: height as usize,
        planes: if planes == 3 || planes == 4 { 3 } else { 1 },
        bitpix: bitpix as i32,
        top_down,
        blank,
        invert,
        packed: matches!(pixels, Pixels::Packed(_)),
        pixels,
    })
}

// -- fits_stretch (formats.py:1809-1862) ------------------------------------------------

/// How raw values become display bytes.
#[derive(Clone)]
pub enum Shown {
    /// 8-bit files: as stored, or 255 - stored.
    Bytes { invert: bool },
    /// 16-bit files: every one of the 65,536 values looked up.
    Lut(Arc<Vec<u8>>),
    /// 32 and 64-bit whole numbers and floats: the curve for each value.
    Curve { s: Stretch, invert: bool, blank: Option<i128>, base: i64 },
}

impl Info {
    fn value_at(&self, plane: usize, row: usize, col: usize) -> &[u8] {
        let bpp = dtype_size(self.bitpix as i128).expect("checked");
        let at = ((plane * self.height + row) * self.width + col) * bpp;
        &self.pixels.bytes()[at..at + bpp]
    }
}

/// A raw big-endian value as an i64 (whole-number files).
#[inline]
fn int_be(s: &[u8]) -> i64 {
    match s.len() {
        1 => s[0] as i64,
        2 => i16::from_be_bytes([s[0], s[1]]) as i64,
        4 => i32::from_be_bytes([s[0], s[1], s[2], s[3]]) as i64,
        _ => i64::from_be_bytes(s.try_into().expect("8 bytes")),
    }
}

/// A raw value as float64, as numpy's `astype(float64)` gives it.
#[inline]
fn f64_be(bitpix: i32, s: &[u8]) -> f64 {
    match bitpix {
        -32 => f32::from_be_bytes(s.try_into().expect("4 bytes")) as f64,
        -64 => f64::from_be_bytes(s.try_into().expect("8 bytes")),
        _ => int_be(s) as f64,
    }
}

/// Numbers the stretch looks at that are worth one more thread: 2 ms of one here.
const SAMPLE_WORKER: usize = 1 << 17;

/// `formats.fits_stretch(info)`, on `workers` threads at most: the numbers it
/// looks at are read, and gone through, in parts (P6-N4: on one thread that
/// was most of the time a FITS takes to open). The scale is the same.
pub fn fits_stretch(info: &Info, workers: usize) -> Result<Shown, Error> {
    let (bitpix, blank, invert) = (info.bitpix, info.blank, info.invert);
    if bitpix == 8 {
        return Ok(Shown::Bytes { invert });
    }
    let (h, w, planes) = (info.height, info.width, info.planes);
    let step = sample_step(h, w, planes);
    // data[:planes, ::step, ::step], some rows of it at a time
    let (across, down) = (w.div_ceil(step), h.div_ceil(step));
    let workers = workers_for_in(planes * down * across, SAMPLE_WORKER, workers);
    let each = (SAMPLE_WORKER / 8).div_ceil(across);
    let value = |r: usize, x: usize| info.value_at(r / down, r % down * step, x * step);
    let missing = |v: &[u8]| blank.is_some_and(|b| int_be(v) as i128 == b);
    let mut sample = crate::room::filled::<f64>(planes * down * across)?;
    let mut base = 0;
    if bitpix == 64 {
        // Unsigned 64-bit files sit near -2**63: take the smallest off as
        // whole numbers first.
        let whole = (0..sample.len()).map(|i| value(i / across, i % across));
        base = whole.filter(|v| !missing(v)).map(int_be).min().unwrap_or(0);
    }
    // (What is not a number doesn't count below: so are BLANK values left out.)
    let parts: Vec<Mutex<&mut [f64]>> = sample.chunks_mut(each * across).map(Mutex::new).collect();
    spread(parts.len(), workers, |part| {
        for (r, row) in parts[part].lock().unwrap_or_else(|p| p.into_inner()).chunks_mut(across).enumerate() {
            for (x, out) in row.iter_mut().enumerate() {
                let v = value(part * each + r, x);
                let v = match bitpix {
                    _ if missing(v) => f64::NAN,
                    64 => int_be(v).wrapping_sub(base) as u64 as f64,
                    _ => f64_be(bitpix, v),
                };
                *out = if invert { -v } else { v };
            }
        }
    });
    drop(parts);
    let (lo, mut hi) = black_white(&sample, workers);
    if hi <= lo {
        hi = lo + 1.0;
    }
    let (c0, m) = tone(&sample, lo, hi, workers);
    let s = Stretch { lo, hi, c0, m, f32: bitpix == 16 || bitpix == -32 };
    if bitpix == 16 {
        let lut: Vec<u8> = (-32768i32..32768)
            .map(|v| {
                if blank == Some(v as i128) {
                    0
                } else {
                    s.byte(if invert { -(v as f64) } else { v as f64 })
                }
            })
            .collect();
        return Ok(Shown::Lut(Arc::new(lut)));
    }
    Ok(Shown::Curve { s, invert, blank, base })
}

impl Shown {
    /// The display byte of one raw big-endian value of a file of `bitpix`.
    #[inline]
    pub fn byte(&self, bitpix: i32, v: &[u8]) -> u8 {
        match self {
            Shown::Bytes { invert } => {
                if *invert {
                    255 - v[0]
                } else {
                    v[0]
                }
            }
            Shown::Lut(lut) => lut[(i16::from_be_bytes([v[0], v[1]]) as i32 + 32768) as usize],
            Shown::Curve { s, invert, blank, base } => {
                if let Some(b) = blank {
                    if bitpix > 0 && int_be(v) as i128 == *b {
                        return 0;
                    }
                }
                let x = if bitpix == 64 {
                    int_be(v).max(*base).wrapping_sub(*base) as u64 as f64
                } else {
                    f64_be(bitpix, v)
                };
                s.byte(if *invert { -x } else { x })
            }
        }
    }
}

// -- _plan_fits and _fits_filler ----------------------------------------------------------

/// What opening and loading the picture takes, for a look (`how::decodes`):
/// the numbers unpacked from tiles, and what the stretch looks at, which is
/// gone before the frame comes.
fn takes(width: usize, height: usize, planes: usize, bitpix: i32, packed: bool) -> Result<(), Error> {
    let px = width as u128 * height as u128;
    let held = if packed { px * planes as u128 * (bitpix.unsigned_abs() / 8) as u128 } else { 0 };
    let step = sample_step(height, width, planes.min(3));
    let looked_at = height.div_ceil(step) as u128 * width.div_ceil(step) as u128 * planes.min(3) as u128 * 48;
    crate::how::decodes(width, height, held + looked_at.max(px * 3), scratch(width), true)
}

/// How far apart the numbers are that the stretch looks at.
fn sample_step(height: usize, width: usize, planes: usize) -> usize {
    ((height as f64 * width as f64 * planes as f64 / 2_000_000.0).sqrt() as usize).max(1)
}

/// A worker's own share: the band's raw numbers as float64, and the stretch's workings.
fn scratch(width: usize) -> u128 {
    BAND as u128 * width as u128 * 16
}

/// `_plan_fits` (imaging.py:1196-1215): None unless the file starts with
/// `SIMPLE`; then every error is final.
pub(crate) fn plan_fits(path: &Path, kind: Kind, budget: Budget) -> Result<Option<(Header, Plan)>, Error> {
    let mut header = Header::new(path, kind);
    let data = Arc::new(Mapped::open_later(&header.file, budget.ram, "FITS")?);
    if data.len() < 6 || &data[..6] != b"SIMPLE" {
        return Ok(None);
    }
    let info = fits_open(data, Some(budget.ram as f64 * RAM_SHARE), budget.workers).map_err(|e| e.final_())?;
    header.width = info.width as u32;
    header.height = info.height as u32;
    header.bits = info.bitpix.unsigned_abs() as u8;
    header.icc = None;
    header.ppi = None;
    header.grey = false;
    header.band_h = BAND;
    header.how = format!("{}-bit FITS{}", header.bits, if info.packed { ", unpacked" } else { "" });
    // (The header has every fact; how bright the pixels are shown isn't one.)
    let facts = crate::how::asked().facts;
    if info.bitpix != 8 && !facts {
        takes(info.width, info.height, info.planes, info.bitpix, false)?;
    }
    let shown = if facts { Shown::Bytes { invert: info.invert } } else { fits_stretch(&info, budget.workers)? };
    let scratch = scratch(info.width);
    Ok(Some((header, Plan::Bands { fill: Box::new(FitsFill { info, shown }), scratch })))
}

struct FitsFill {
    info: Info,
    shown: Shown,
}

impl Fill for FitsFill {
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        let i = &self.info;
        let bpp = dtype_size(i.bitpix as i128).expect("checked");
        let bytes = i.pixels.bytes();
        let (w, h) = (i.width, i.height);
        for y in y0 as usize..y1 as usize {
            // FITS counts rows from the bottom, unless the file says otherwise.
            let stored = if i.top_down { y } else { h - 1 - y };
            let out = &mut rows[(y - y0 as usize) * stride..][..w * 3];
            for c in 0..i.planes {
                let src = &bytes[((c * h + stored) * w) * bpp..][..w * bpp];
                for (x, v) in src.chunks_exact(bpp).enumerate() {
                    out[x * 3 + c] = self.shown.byte(i.bitpix, v);
                }
            }
            if i.planes == 1 {
                for px in out.chunks_exact_mut(3) {
                    px[1] = px[0];
                    px[2] = px[0];
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(k: &str, v: &str) -> Vec<u8> {
        format!("{k:<8}= {v:>20}").bytes().chain(std::iter::repeat(b' ')).take(80).collect()
    }

    #[test]
    fn cards_as_python_reads_them() {
        let mut block = Vec::new();
        for (k, v) in [
            ("BITPIX", "16"),
            ("NAXIS", "+2"),
            ("A", "1_000"),
            ("B", "1__0"),
            ("C", "2.5D3"),
            ("D", "T"),
            ("E", "'IMAGE   ' / c"),
            ("F", "'open"),
            ("G", "nan"),
            ("H", "-Infinity"),
            ("I", "12 / note"),
            ("J", "1e5"),
            ("K", ".5"),
            ("L", "5."),
            ("M", "99999999999999999999999999999999999999999"),
        ] {
            block.extend(card(k, v));
        }
        block.extend(b"COMMENT no equals sign here".iter().copied().chain(std::iter::repeat(b' ')).take(80));
        block.extend(b"END".iter().copied().chain(std::iter::repeat(b' ')).take(80));
        block.extend(card("AFTER", "1"));
        let (cards, end) = cards_of(&block);
        assert!(end);
        let c: HashMap<_, _> = cards.into_iter().collect();
        assert_eq!(c["BITPIX"], Value::Int(16));
        assert_eq!(c["NAXIS"], Value::Int(2));
        assert_eq!(c["A"], Value::Int(1000));
        assert_eq!(c["B"], Value::Str("1__0".into()));
        assert_eq!(c["C"], Value::Float(2500.0));
        assert_eq!(c["D"], Value::Bool(true));
        assert_eq!(c["E"], Value::Str("IMAGE".into()));
        assert_eq!(c["F"], Value::Str("open".into()));
        assert!(matches!(c["G"], Value::Float(f) if f.is_nan()));
        assert_eq!(c["H"], Value::Float(f64::NEG_INFINITY));
        assert_eq!(c["I"], Value::Int(12));
        assert_eq!(c["J"], Value::Float(1e5));
        assert_eq!(c["K"], Value::Float(0.5));
        assert_eq!(c["L"], Value::Float(5.0));
        assert_eq!(c["M"], Value::Big(false));
        assert!(!c.contains_key("AFTER") && !c.contains_key("COMMENT"));
        // int() of each
        assert_eq!(int_value(&Value::Float(2.9)), Ok(2));
        assert_eq!(int_value(&Value::Float(-2.9)), Ok(-2));
        assert_eq!(int_value(&Value::Float(f64::NAN)), Err(Bad::Header));
        assert_eq!(int_value(&Value::Float(f64::INFINITY)), Err(Bad::Header));
        assert_eq!(int_value(&Value::Bool(true)), Ok(1));
        assert_eq!(int_value(&Value::Str("16".into())), Ok(16));
        assert_eq!(int_value(&Value::Str("1E12".into())), Err(Bad::Header));
    }

    #[test]
    fn python_float_words() {
        for (t, v) in [("1.5", 1.5), ("-1e-3", -1e-3), ("1_0.2_5", 10.25), ("+.5e+1", 5.0), ("INF", f64::INFINITY)] {
            assert_eq!(py_float_text(t), Some(v), "{t}");
        }
        for t in ["", ".", "e5", "1e", "1_", "_1", "1..2", "abc", "0x10"] {
            assert_eq!(py_float_text(t), None, "{t}");
        }
    }
}
