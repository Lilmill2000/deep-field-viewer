//! DICOM, the pictures of hospitals (NEMA PS3.3 C.7.6.3, C.11.2 and PS3.5): grey,
//! colours by a table, RGB and YBR, of up to 16 bits, plain or packed by RLE,
//! JPEG (lossless too), JPEG-LS or JPEG 2000. A grey one is shown through the window that
//! the file names, the first if there are several, by its function (LINEAR,
//! LINEAR_EXACT or SIGMOID); without one, 8 bits as they are and more of them from the darkest to
//! the brightest there is. Of several frames any is a page.

use std::sync::atomic::AtomicI32;

use libz_rs_sys as z;

use super::super::jp2::samples as jp2;
use super::super::legacy::rows::{le16, le32, Page};
use super::super::{check_room, incomplete, zeroed, Array, Got, Read, Values};
use super::iff::ByteRun;
use crate::budget::Budget;
use crate::how;
use crate::jls;
use crate::jpeg::turbo::{Layout, Turbo};
use crate::messages;
use crate::room;
use crate::small::{said, Refused};
use crate::tiff::strips::Inflater;

const NAME: &str = "DICOM";

/// 128 bytes that may hold anything, and a word; or, as old files are, the first
/// of its elements at once, which a name has to confirm.
pub fn is(head: &[u8], ext: &str) -> bool {
    head.get(128..132) == Some(b"DICM") || matches!(ext, ".dcm" | ".dicom") && matches!(head, [2 | 8, 0, 0..=24, 0, ..])
}

/// A part of the data: its tag, where its value begins, and how long it is.
struct Element {
    tag: u32,
    at: usize,
    len: usize,
    /// Its value is in words of 16 bits (OW), whatever these hold.
    words: bool,
}

/// A length that isn't said: the part ends with a mark.
const OPEN: usize = u32::MAX as usize;
const PIXELS: u32 = 0x7FE0_0010;
const ITEM: u32 = 0xFFFE_E000;
const ITEM_ENDS: u32 = 0xFFFE_E00D;
const LIST_ENDS: u32 = 0xFFFE_E0DD;

/// How numbers and lengths are written.
#[derive(Clone, Copy)]
struct Syntax {
    big: bool,
    /// The kind of each value is written before it.
    kinds: bool,
}

impl Syntax {
    fn u16(self, d: &[u8], at: usize) -> Option<usize> {
        le16(d, at).map(|v| if self.big { (v as u16).swap_bytes() as usize } else { v })
    }

    fn u32(self, d: &[u8], at: usize) -> Option<usize> {
        le32(d, at).map(|v| if self.big { (v as u32).swap_bytes() as usize } else { v })
    }

    fn element(self, d: &[u8], at: usize) -> Option<Element> {
        let tag = (self.u16(d, at)? as u32) << 16 | self.u16(d, at + 2)? as u32;
        // (The marks of lists have no kind.)
        if !self.kinds || tag >> 16 == 0xFFFE {
            return Some(Element { tag, at: at + 8, len: self.u32(d, at + 4)?, words: false });
        }
        let kind = d.get(at + 4..at + 6)?;
        let words = kind == b"OW";
        Some(match kind {
            b"OB" | b"OD" | b"OF" | b"OL" | b"OV" | b"OW" | b"SQ" | b"SV" | b"UC" | b"UN" | b"UR" | b"UT" | b"UV" => Element { tag, at: at + 12, len: self.u32(d, at + 8)?, words },
            _ => Element { tag, at: at + 8, len: self.u16(d, at + 6)?, words },
        })
    }

    /// Where the list ends that begins at `at` and doesn't say how long it is. What
    /// is in it doesn't matter here.
    fn behind(self, d: &[u8], mut at: usize) -> Option<usize> {
        let mut open = 1;
        while open > 0 {
            let e = self.element(d, at)?;
            at = e.at;
            match e.tag {
                LIST_ENDS | ITEM_ENDS => open -= 1,
                _ if e.len == OPEN => open += 1,
                ITEM => at = at.checked_add(e.len)?,
                _ => at = at.checked_add(e.len)?,
            }
        }
        Some(at)
    }
}

/// How the pixels are packed.
#[derive(Clone, Copy, PartialEq)]
enum Packed {
    No,
    Rle,
    Jpeg,
    JpegLs,
    Jpeg2000,
}

/// What the file says of its picture.
#[derive(Default)]
struct Said<'a> {
    samples: usize,
    colours: &'a [u8],
    planar: bool,
    frames: usize,
    rows: usize,
    columns: usize,
    allocated: usize,
    stored: usize,
    high: Option<usize>,
    signed: bool,
    centre: Option<f64>,
    width: Option<f64>,
    intercept: Option<f64>,
    slope: Option<f64>,
    function: &'a [u8],
    /// Of red, green and blue: how many colours, the first of them and their bits; and the colours.
    tables: [([usize; 3], &'a [u8]); 3],
}

/// A text without the blanks around it.
fn text(v: &[u8]) -> &[u8] {
    v.trim_ascii().split(|b| *b == 0).next().unwrap_or(&[]).trim_ascii()
}

/// The first of the numbers in a text.
fn first(v: &[u8]) -> Option<f64> {
    let one = v.split(|b| *b == b'\\').next()?;
    std::str::from_utf8(text(one)).ok()?.parse().ok().filter(|v: &f64| v.is_finite())
}

pub fn read(data: &[u8], mut budget: Budget) -> Read {
    let unpacked;
    let mut data = data;
    let plain = Syntax { big: false, kinds: true };
    let mut at = if data.get(128..132) == Some(b"DICM") { 132 } else { 0 };
    // What the rest is written in: in a group of its own, first.
    let mut name = &[][..];
    while let Some(e) = plain.element(data, at).filter(|e| e.tag >> 16 == 2 && e.len < data.len()) {
        if e.tag == 0x0002_0010 {
            name = text(data.get(e.at..e.at + e.len).unwrap_or(&[]));
        }
        at = e.at + e.len;
    }
    let kinds = Syntax { big: false, kinds: true };
    let (syntax, packed) = match name.strip_prefix(b"1.2.840.10008.1.2") {
        Some(b"") => (Syntax { kinds: false, ..kinds }, Packed::No),
        // (Nothing said: by what stands where the kind would.)
        None if name.is_empty() => (Syntax { kinds: data.get(at + 4..at + 6).is_some_and(|k| k.iter().all(u8::is_ascii_uppercase)), ..kinds }, Packed::No),
        Some(b".1") => (kinds, Packed::No),
        Some(b".1.99") => {
            unpacked = inflated(data.get(at..).unwrap_or(&[]), budget)?;
            (data, at) = (&unpacked, 0);
            budget.ram = budget.ram.saturating_sub(data.len() as u64);
            (kinds, Packed::No)
        }
        Some(b".2") => (Syntax { big: true, ..kinds }, Packed::No),
        Some(b".5") => (kinds, Packed::Rle),
        Some(b".4.50" | b".4.51" | b".4.57" | b".4.70") => (kinds, Packed::Jpeg),
        Some(b".4.80" | b".4.81") => (kinds, Packed::JpegLs),
        Some(b".4.90" | b".4.91") => (kinds, Packed::Jpeg2000),
        _ => return Err(said(format!("its pixels are packed in a way that isn't read ({})", String::from_utf8_lossy(name)))),
    };

    let mut s = Said { samples: 1, frames: 1, slope: None, ..Said::default() };
    let pixels = loop {
        let e = syntax.element(data, at).ok_or_else(|| said("there is no picture in it"))?;
        if e.tag == PIXELS {
            break e;
        }
        if e.len == OPEN {
            at = syntax.behind(data, e.at).ok_or_else(|| said("it ends too soon"))?;
            continue;
        }
        let value = data.get(e.at..e.at.saturating_add(e.len)).ok_or_else(|| said("it ends too soon"))?;
        at = e.at + e.len;
        let short = || syntax.u16(value, 0).unwrap_or(0);
        match e.tag {
            0x0028_0002 => s.samples = short(),
            0x0028_0004 => s.colours = text(value),
            0x0028_0006 => s.planar = short() == 1,
            0x0028_0008 => s.frames = first(value).map_or(1, |v| v.clamp(1.0, 1e9) as usize),
            0x0028_0010 => s.rows = short(),
            0x0028_0011 => s.columns = short(),
            0x0028_0100 => s.allocated = short(),
            0x0028_0101 => s.stored = short(),
            0x0028_0102 => s.high = Some(short()),
            0x0028_0103 => s.signed = short() == 1,
            0x0028_1050 => s.centre = first(value),
            0x0028_1051 => s.width = first(value),
            0x0028_1052 => s.intercept = first(value),
            0x0028_1053 => s.slope = first(value),
            0x0028_1056 => s.function = text(value),
            0x0028_1101..=0x0028_1103 => s.tables[(e.tag & 3) as usize - 1].0 = [0, 2, 4].map(|i| syntax.u16(value, i).unwrap_or(0)),
            0x0028_1201..=0x0028_1203 => s.tables[(e.tag & 3) as usize - 1].1 = value,
            _ => {}
        }
    };
    show(data, syntax, packed, &pixels, &s, budget)
}

/// What lies behind the head of a "deflated" file (PS3.5, A.5): a bare stream.
fn inflated(from: &[u8], budget: Budget) -> Result<Vec<u8>, Refused> {
    let bad = || said("what is packed in it is damaged");
    // (No picture but an empty one is packed so well that this isn't enough.)
    let most = (from.len().saturating_mul(64)).saturating_add(32 << 20).min(budget.ram as usize / 4);
    let mut stream = Inflater::with_bits(-15).map_err(|_| bad())?;
    let (mut out, mut used, mut made) = (Vec::new(), 0, 0);
    loop {
        let size = (out.len() * 2).max(from.len() * 4).max(1 << 16).min(most);
        if size == out.len() {
            return Err(said("it unpacks to far more than a picture has"));
        }
        out.try_reserve_exact(size - out.len()).map_err(|_| Refused::Error(crate::error::Error::memory(messages::NO_MEMORY_TO_READ)))?;
        out.resize(size, 0);
        while made < out.len() {
            let before = used + made;
            match stream.step(from, &mut used, &mut out, &mut made) {
                z::Z_STREAM_END => {
                    out.truncate(made);
                    return Ok(out);
                }
                z::Z_OK if used + made > before => {}
                _ => return Err(bad()),
            }
        }
    }
}

fn show(data: &[u8], syntax: Syntax, packed: Packed, pixels: &Element, s: &Said, budget: Budget) -> Read {
    let (w, h, samples) = (s.columns, s.rows, s.samples);
    let high = s.high.unwrap_or(s.stored.max(1) - 1);
    if !matches!((samples, s.allocated), (1 | 3, 8 | 16)) || s.stored == 0 || high >= s.allocated || s.stored > high + 1 {
        return Err(said(format!("{samples} samples a pixel, {} bits of {}", s.stored, s.allocated)));
    }
    if w == 0 || h == 0 {
        return Err(said("the picture has no pixels"));
    }
    let asked = how::asked().page as usize;
    if asked >= s.frames {
        return Err(Refused::Error(how::no_such_page(asked as u32, s.frames as u32)));
    }
    // YBR, two pixels having one colour: only plain ones are laid out so.
    let half = samples == 3 && packed == Packed::No && s.colours == b"YBR_FULL_422";
    if half && w % 2 == 1 {
        return Err(said("an odd number of columns with half as many colours"));
    }
    let size = s.allocated / 8;
    let frame = w * h * if half { 2 } else { samples } * size;
    check_room(w, h, samples * size * (2 + (packed != Packed::No) as usize), budget, NAME)?;

    // The numbers, in this computer's order, a pixel's together.
    let mut warned = false;
    let (raw, planar) = if packed == Packed::No {
        let all = &data[pixels.at.min(data.len())..];
        if (asked as u128 + 1) * frame as u128 > all.len() as u128 {
            return Err(incomplete(NAME, all.len() as u64, (asked as u128 + 1) * frame as u128));
        }
        // In the other byte order words are turned round, those that hold two pixels of
        // 8 bits too (PS3.5, 8.1.1 and annex A.3): a frame may begin with the second one.
        let words = syntax.big && (size == 2 || pixels.words);
        let odd = if words { asked * frame % 2 } else { 0 };
        let begin = asked * frame - odd;
        let mut own = zeroed::<u8>(if words { (odd + frame).next_multiple_of(2) } else { frame })?;
        let there = &all[begin..all.len().min(begin + own.len())];
        own[..there.len()].copy_from_slice(there);
        if words {
            own.as_chunks_mut::<2>().0.iter_mut().for_each(|b| b.reverse());
            own.drain(..odd);
        }
        (own, s.planar && samples == 3 && !half)
    } else {
        let file = fragments(data, syntax, pixels, asked, s.frames)?;
        // (RLE makes 64 bytes of one at the most, a JPEG no more than 256; in a JPEG-LS a row
        // takes a bit at least.)
        let least = match packed {
            Packed::Jpeg2000 => 0,
            Packed::JpegLs => h / 8,
            _ => frame / 512,
        };
        if least > file.len() {
            return Err(incomplete(NAME, file.len() as u64, least as u128));
        }
        let mut out = zeroed::<u8>(frame)?;
        match packed {
            Packed::Rle => warned = !rle(&file, samples * size, size, w * h, &mut out)?,
            Packed::Jpeg => jpeg(&file, s, &mut out, &mut warned)?,
            Packed::JpegLs => warned = !jls::samples(&file, (w, h), samples, &mut out).map_err(said)?,
            _ => {
                let raw = jp2::Raw { size, signed: s.signed, ycc: false };
                if jp2::size(&file) != Some((w as u32, h as u32)) {
                    return Err(said("the picture in it is of another size than it says"));
                }
                let done = jp2::samples(&file, &mut out, samples, raw, budget.ram as u128 / 2, &AtomicI32::new(0), budget.workers);
                warned = done.map_err(|e| if e.reason.is_empty() { said("a damaged JPEG 2000") } else { Refused::Error(e) })?.is_none();
            }
        }
        (out, false)
    };
    let number = |i: usize| if size == 1 { raw[i] as usize } else { u16::from_le_bytes([raw[2 * i], raw[2 * i + 1]]) as usize };

    // Colours: 8 bits each.
    let mut got = if samples == 3 {
        // (JPEG's and JPEG 2000's own readers have undone the differences they made.)
        let differences = matches!(s.colours, b"YBR_FULL" | b"YBR_FULL_422") && packed != Packed::Jpeg;
        if !(differences || packed != Packed::No && s.colours.starts_with(b"YBR") || s.colours == b"RGB") {
            return Err(said(format!("colours of the kind {}", String::from_utf8_lossy(s.colours))));
        }
        if size == 2 {
            if differences || high + 1 != s.stored {
                return Err(said("colour differences of 16 bits, or colours in the upper ones"));
            }
            let most = (1usize << s.stored) - 1;
            let mut px = zeroed::<u16>(w * h * 3)?;
            px.iter_mut().enumerate().for_each(|(i, v)| {
                let n = number(if planar { i % 3 * (w * h) + i / 3 } else { i });
                *v = (((n & most) * 65535 + most / 2) / most) as u16;
            });
            let mut got = Got::new(Array { width: w, height: h, channels: 3, values: Values::U16(px) });
            (got.bits, got.tone.rounded) = (Some(s.stored as u8), true);
            (got.pages, got.warning) = (s.frames as u32, warned.then(|| messages::DAMAGED_PART.to_string()));
            return Ok(got);
        }
        Page::new(w, h, 3, budget, NAME, 0, 0)?.rows(budget, &|y, out| {
            for (x, px) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let i = y * w + x;
                *px = match (half, planar) {
                    (true, _) => [raw[(i & !1) * 2 + (i & 1)], raw[(i & !1) * 2 + 2], raw[(i & !1) * 2 + 3]],
                    (_, true) => [raw[i], raw[w * h + i], raw[2 * w * h + i]],
                    _ => [raw[3 * i], raw[3 * i + 1], raw[3 * i + 2]],
                };
                if differences {
                    *px = from_differences(*px);
                }
            }
            true
        })?
    } else if s.colours == b"PALETTE COLOR" {
        let tables = [0, 1, 2].map(|c| table(&s.tables[c], syntax));
        let [Some(r), Some(g), Some(b)] = tables else { return Err(said("its table of colours is packed or missing")) };
        let least = s.tables[0].0[1];
        let mask = (1usize << s.stored) - 1;
        Page::new(w, h, 3, budget, NAME, 0, 0)?.rows(budget, &|y, out| {
            for (x, px) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let i = (number(y * w + x) >> (high + 1 - s.stored) & mask).saturating_sub(least);
                *px = [&r, &g, &b].map(|t| t[i.min(t.len() - 1)]);
            }
            true
        })?
    } else if matches!(s.colours, b"MONOCHROME1" | b"MONOCHROME2") {
        grey(s, high, &number, budget)?
    } else {
        return Err(said(format!("colours of the kind {}", String::from_utf8_lossy(s.colours))));
    };
    got.pages = s.frames as u32;
    got.warning = warned.then(|| messages::DAMAGED_PART.to_string());
    Ok(got)
}

/// A grey picture through its window, or what stands for it.
fn grey(s: &Said, high: usize, number: &(dyn Fn(usize) -> usize + Sync), budget: Budget) -> Result<Got, Refused> {
    let (w, h, bits) = (s.columns, s.rows, s.stored);
    let below = high + 1 - bits;
    let mask = (1usize << bits) - 1;
    let value = |n: usize| {
        let n = (n >> below & mask) as i64;
        let n = if s.signed && n >> (bits - 1) == 1 { n - (1 << bits) } else { n };
        n as f64 * s.slope.filter(|v| *v != 0.0).unwrap_or(1.0) + s.intercept.unwrap_or(0.0)
    };
    let window = s.centre.zip(s.width).filter(|w| w.1 > 0.0);
    let deep = window.is_some() || bits > 8;
    let (low, top) = match window {
        // C.11.2.1.2.1: the middle is half a step further on, and the width one step less.
        Some((c, w)) if s.function == b"LINEAR_EXACT" => (c - w / 2.0, c + w / 2.0),
        Some((c, w)) => (c - 0.5 - (w - 1.0) / 2.0, c - 0.5 + (w - 1.0) / 2.0),
        None if bits <= 8 && !s.signed => (value(0), value(mask)),
        None => {
            let all = (0..w * h).map(|i| value(number(i)));
            all.fold((f64::MAX, f64::MIN), |(a, b), v| (a.min(v), b.max(v)))
        }
    };
    let turned = s.colours == b"MONOCHROME1";
    let shown = |n: usize| {
        let v = value(n);
        let part = match window {
            Some((c, w)) if s.function == b"SIGMOID" => 1.0 / (1.0 + (-4.0 * (v - c) / w).exp()),
            // (One step wide, or a picture of one grey: black or white.)
            _ if top <= low => (v > low) as u8 as f64,
            _ => ((v - low) / (top - low)).clamp(0.0, 1.0),
        };
        if turned { 1.0 - part } else { part }
    };
    let steps = 1usize << s.allocated;
    let values = if deep {
        let table: Vec<u16> = room::collected(steps, (0..steps).map(|n| (shown(n) * 65535.0 + 0.5) as u16))?;
        let mut px = zeroed::<u16>(w * h)?;
        px.iter_mut().enumerate().for_each(|(i, v)| *v = table[number(i)]);
        Values::U16(px)
    } else {
        let table: Vec<u8> = (0..steps).map(|n| (shown(n) * 255.0 + 0.5) as u8).collect();
        let page = Page::new(w, h, 1, budget, NAME, 0, 0)?;
        return page.rows(budget, &|y, out| {
            out.iter_mut().enumerate().for_each(|(x, v)| *v = table[number(y * w + x)]);
            true
        });
    };
    let mut got = Got::new(Array { width: w, height: h, channels: 1, values });
    (got.bits, got.tone.rounded) = (Some(bits as u8), true);
    Ok(got)
}

/// The colours of a table, 8 bits each.
fn table((how, data): &([usize; 3], &[u8]), syntax: Syntax) -> Option<Vec<u8>> {
    let n = if how[0] == 0 { 65536 } else { how[0] };
    // (Of 8 bits, two to a word or one: by the length.)
    if how[2] == 8 && data.len() < 2 * n {
        return (0..n).map(|i| data.get(if syntax.big { i ^ 1 } else { i }).copied()).collect();
    }
    let down = how[2].saturating_sub(8);
    (0..n).map(|i| syntax.u16(data, 2 * i).map(|v| (v >> down) as u8)).collect()
}

/// The packed picture of a frame. It lies in parts; where they are more than the
/// frames, a list before them says which begin one.
fn fragments(data: &[u8], syntax: Syntax, pixels: &Element, frame: usize, frames: usize) -> Result<Vec<u8>, Refused> {
    let bad = || said("its packed pixels end too soon");
    if pixels.len != OPEN {
        return Err(said("its packed pixels aren't in parts"));
    }
    let (mut at, mut parts, mut list) = (pixels.at, Vec::new(), None);
    let begin = loop {
        let Some(e) = syntax.element(data, at) else { break at };
        if e.tag != ITEM {
            break at;
        }
        let part = data.get(e.at..data.len().min(e.at.saturating_add(e.len))).ok_or_else(bad)?;
        room::more(&mut parts, 1)?;
        match list {
            None => list = Some((part, e.at + part.len())),
            Some(_) => parts.push((at, part)),
        }
        at = e.at + part.len();
    };
    let (list, first) = list.ok_or_else(bad)?;
    let _ = begin;
    // The frame's own of them.
    if frames == 1 {
    } else if list.len() >= frames * 4 {
        let place = |i: usize| syntax.u32(list, 4 * i).map_or(usize::MAX, |v| first + v);
        let own = place(frame)..if frame + 1 < frames { place(frame + 1) } else { usize::MAX };
        parts.retain(|p| own.contains(&p.0));
    } else if parts.len() == frames {
        parts = vec![parts[frame]];
    } else {
        return Err(said("nothing says where its frames begin"));
    }
    if parts.is_empty() {
        return Err(bad());
    }
    let mut file = Vec::new();
    room::more(&mut file, parts.iter().map(|p| p.1.len()).sum())?;
    parts.iter().for_each(|p| file.extend_from_slice(p.1));
    Ok(file)
}

/// PS3.5 annex G: up to 15 streams, each of the first bytes of all samples, then
/// the second ones and so on, the highest first.
fn rle(file: &[u8], streams: usize, size: usize, n: usize, out: &mut [u8]) -> Result<bool, Refused> {
    let places: Vec<usize> = (0..streams + 1).filter_map(|i| le32(file, 4 * i)).collect();
    if places.len() <= streams || places[0] != streams {
        return Ok(false);
    }
    let mut plane = zeroed::<u8>(n)?;
    let mut whole = true;
    for (i, at) in places[1..].iter().enumerate() {
        whole &= ByteRun { data: file.get(*at..).unwrap_or(&[]), left: 0, value: None }.fill(&mut plane);
        // (Their order in a sample is the other way round here.)
        let to = i / size * size + size - 1 - i % size;
        out[to..].iter_mut().step_by(streams).zip(&plane).for_each(|(o, v)| *o = *v);
    }
    Ok(whole)
}

/// A JPEG of 8 to 16 bits.
fn jpeg(file: &[u8], s: &Said, out: &mut [u8], warned: &mut bool) -> Result<(), Refused> {
    let mut turbo = Turbo::new().map_err(said)?;
    // Whether three of them are differences, DICOM says; a JPEG says it in a mark
    // by Adobe that is mostly missing.
    let transformed = !s.colours.starts_with(b"RGB");
    let marked;
    let file = if s.samples == 3 && file.starts_with(&[0xFF, 0xD8]) && !file[..file.len().min(4096)].windows(5).any(|w| w == b"Adobe" || w == b"JFIF\0") {
        let mark = [&[0xFF, 0xD8, 0xFF, 0xEE, 0, 14], &b"Adobe\0\x64\0\0\0\0"[..], &[transformed as u8]];
        let mut all = Vec::new();
        room::more(&mut all, 32 + file.len())?;
        mark.into_iter().chain([&file[2..]]).for_each(|part| all.extend_from_slice(part));
        marked = all;
        &marked[..]
    } else {
        file
    };
    let facts = turbo.header(file).map_err(said)?;
    if (facts.width as usize, facts.height as usize) != (s.columns, s.rows) || (facts.precision > 8) != (s.allocated > 8) {
        return Err(said("the JPEG in it is of another size than it says"));
    }
    let layout = if s.samples == 3 { Layout::Rgb } else { Layout::Grey };
    let line = s.columns * s.samples;
    let done = match facts.precision {
        ..=8 => turbo.decode8(file, out, line, layout),
        9..=12 => {
            let mut px = zeroed::<i16>(line * s.rows)?;
            let done = turbo.decode12(file, &mut px, line, layout);
            out.as_chunks_mut::<2>().0.iter_mut().zip(px).for_each(|(o, v)| *o = v.to_le_bytes());
            done
        }
        _ => {
            let mut px = zeroed::<u16>(line * s.rows)?;
            let done = turbo.decode16(file, &mut px, line, layout);
            out.as_chunks_mut::<2>().0.iter_mut().zip(px).for_each(|(o, v)| *o = v.to_le_bytes());
            done
        }
    };
    *warned = done.map_err(said)?.is_some();
    Ok(())
}

/// C.7.6.3.1.2, as JPEG has it.
fn from_differences([y, b, r]: [u8; 3]) -> [u8; 3] {
    let (y, b, r) = (y as f32, b as f32 - 128.0, r as f32 - 128.0);
    [y + 1.402 * r, y - 0.344136 * b - 0.714136 * r, y + 1.772 * b].map(|v| (v + 0.5).clamp(0.0, 255.0) as u8)
}
