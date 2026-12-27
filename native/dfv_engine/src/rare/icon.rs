//! ICO and CUR: `formats._read_icon` (formats.py:1068-1095) with its checks
//! (`_check_icon`, `_icon_pictures`, `_stream_size`), then Pillow's readers
//! as `_read_pillow` uses them, then, on Windows, its codec (`_read_wic`),
//! as `formats.decode` tries them. Pillow's `IcoFile` is ported here: its list
//! of pictures sorted as it sorts them, and `frame`: a PNG picture (decoded
//! by dfv_core, on the page as Python's RGBA is shown), or a bitmap
//! (`small::pil`'s BMP port) with its AND mask or, at 32 bits, its own
//! alpha.

use std::path::Path;
use std::sync::atomic::AtomicI32;

use super::{check_room, slurp_room, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::error::Error;
use crate::room;
use crate::small::{check_need, pil, said, Refused, Samples};
use crate::{BAND, PAGE};
use dfv_core::api::{self, PngDone};

/// `ICON_MAX_SIDE`: no real icon comes near it.
const ICON_MAX_SIDE: u64 = 4096;

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

fn le16(d: &[u8], at: usize) -> u64 {
    u16::from_le_bytes([d[at], d[at + 1]]) as u64
}

fn le32(d: &[u8], at: usize) -> u64 {
    u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as u64
}

/// `_stream_size`: the size a PNG, JPEG 2000 or bitmap picture inside an
/// icon says it is (`blob`: at most its first 4096 bytes).
fn stream_size(blob: &[u8]) -> Option<(u64, u64)> {
    let be = |at: usize| u32::from_be_bytes(blob[at..at + 4].try_into().unwrap()) as u64;
    if blob.starts_with(PNG_MAGIC) && blob.len() >= 24 {
        return Some((be(16), be(20)));
    }
    if blob.starts_with(b"\xff\x4f\xff\x51") && blob.len() >= 24 {
        let (w, h, left, top) = (be(8), be(12), be(16), be(20));
        return Some((w.saturating_sub(left), h.saturating_sub(top)));
    }
    if blob.get(4..8) == Some(b"jP  ") {
        let end = blob.len().min(4096);
        let at = blob[..end].windows(4).position(|w| w == b"ihdr")?;
        if blob.len() >= at + 12 {
            return Some((be(at + 8), be(at + 4)));
        }
        return None;
    }
    if blob.len() >= 12 {
        let header = le32(blob, 0);
        if header == 12 {
            return Some((le16(blob, 4), le16(blob, 6) / 2));
        }
        if (40..=124).contains(&header) {
            let w = i32::from_le_bytes(blob[4..8].try_into().unwrap()) as i64;
            let h = i32::from_le_bytes(blob[8..12].try_into().unwrap()) as i64;
            // abs(height) // 2: the height counts the mask below the colours
            return Some((w.unsigned_abs(), h.unsigned_abs() / 2));
        }
    }
    None
}

/// `_icon_pictures` for ICO and CUR: each picture's own size.
fn icon_pictures(data: &[u8]) -> Vec<(u64, u64)> {
    let mut sizes = Vec::new();
    if data.len() >= 6 {
        let count = le16(data, 4) as usize;
        for i in 0..count.min((data.len() - 6) / 16) {
            let at = le32(data, 6 + 16 * i + 12) as usize;
            if at < data.len() {
                if let Some(s) = stream_size(&data[at..data.len().min(at + 4096)]) {
                    sizes.push(s);
                }
            }
        }
    }
    sizes
}

/// `_check_icon`: Damaged when a picture is far bigger than an icon, TooBig
/// when the biggest needs more memory than there is.
fn check_icon(data: &[u8], kind: &str, budget: Budget) -> Result<(), Refused> {
    let sizes = icon_pictures(data);
    // max by area: the first of the largest
    let Some(&(w, h)) = sizes.iter().reduce(|a, b| if b.0 as u128 * b.1 as u128 > a.0 as u128 * a.1 as u128 { b } else { a }) else {
        return Ok(());
    };
    check_side(w, h, kind)?;
    check_room(w as usize, h as usize, 9, budget, kind)
}

/// Damaged for a picture far bigger than an icon.
pub(super) fn check_side(w: u64, h: u64, kind: &str) -> Result<(), Refused> {
    if w.max(h) <= ICON_MAX_SIDE {
        return Ok(());
    }
    let t = |n: u64| crate::text::thousands(n as i128);
    Err(Refused::Error(Error::damaged(format!(
        "This {kind} file is damaged: a picture inside it says it is {} x {} px, far bigger than any icon (the largest are {} px), so it isn't opened. Get a fresh copy of the file.",
        t(w), t(h), t(ICON_MAX_SIDE)
    ))))
}

/// One entry of `IcoFile`'s list.
#[derive(Clone, Debug)]
struct Entry {
    width: u64,
    height: u64,
    bpp: u64,
    size: u64,
    offset: u64,
    square: u64,
    color_depth: u64,
}

/// `IcoFile(buf)`: the entries, sorted as Pillow sorts them (by colour
/// depth, then by area, largest first; both sorts stable). Err: the words
/// of its IndexError or struct.error.
fn ico_file(data: &[u8]) -> Result<Vec<Entry>, String> {
    let count = le16(data, 4) as usize;
    let mut entries = Vec::with_capacity(count.min(4096));
    for i in 0..count {
        let start = (6 + 16 * i).min(data.len());
        let s = &data[start..data.len().min(start + 16)];
        if s.len() < 2 {
            return Err("index out of range".into());
        }
        if s.len() < 8 {
            return Err(if s.len() < 3 { "index out of range".into() } else { format!("unpack_from requires a buffer of at least 8 bytes for unpacking 2 bytes at offset 6 (actual buffer size is {})", s.len()) });
        }
        for (need, at) in [(12usize, 8usize), (16, 12)] {
            if s.len() < need {
                return Err(format!("unpack_from requires a buffer of at least {need} bytes for unpacking 4 bytes at offset {at} (actual buffer size is {})", s.len()));
            }
        }
        let (width, height) = (if s[0] == 0 { 256 } else { s[0] as u64 }, if s[1] == 0 { 256 } else { s[1] as u64 });
        let (nb_color, bpp) = (s[2] as u64, le16(s, 6));
        // bpp or (nb_color != 0 and ceil(log(nb_color, 2))) or 256
        let log = if nb_color != 0 { ((nb_color as f64).ln() / 2f64.ln()).ceil() as u64 } else { 0 };
        let color_depth = if bpp != 0 { bpp } else if log != 0 { log } else { 256 };
        entries.push(Entry { width, height, bpp, size: le32(s, 8), offset: le32(s, 12), square: width * height, color_depth });
    }
    entries.sort_by_key(|e| e.color_depth);
    entries.sort_by(|a, b| b.square.cmp(&a.square));
    Ok(entries)
}

/// A PNG picture inside an icon: dfv_core's decode, on the page (as
/// Python's RGBA is shown), and whether it is grey.
pub(super) fn png_frame(blob: &[u8]) -> Result<(usize, usize, Vec<u8>, bool), Refused> {
    let probe = api::png_probe(blob).map_err(|e| said(e.message))?;
    let (w, h) = (probe.width as usize, probe.height as usize);
    let mut out = super::zeroed::<u8>(w * h * 3)?;
    let cancel = AtomicI32::new(0);
    let done = api::png_decode(blob, &mut out, w * 3, probe.width, probe.height, PAGE, 1, BAND as i32, &cancel, &mut |_, _| false);
    match done {
        Ok(PngDone::Clean) => Ok((w, h, out, matches!(probe.color_type, 0 | 4))),
        Ok(PngDone::Warned(text)) => Err(said(crate::png::warned_said(&text).to_string())),
        Err((e, _)) => Err(said(e.message)),
    }
}

/// `IcoFile.frame(entry)`, then `convert("RGBA")`: the picture's pixels.
/// `bpp` is the entry's (as `_read_icon` set it, or as the file has it).
///
/// `pillow`: read for `_read_pillow`, through `Image.open`, which takes a
/// bitmap header Pillow cannot parse as "not an icon" (cannot identify).
fn frame(data: &[u8], e: &Entry, pillow: bool) -> Result<Array, Refused> {
    let at = e.offset as usize;
    if data.get(at..at.saturating_add(8)) == Some(PNG_MAGIC) {
        let (w, h, rgb, _) = png_frame(&data[at..])?;
        return Ok(Array { width: w, height: h, channels: 3, values: Values::U8(rgb) });
    }
    let (img, o) = pil::ico_dib(data, at).map_err(|(why, declined)| if pillow && declined { Refused::Unidentified } else { said(why) })?;
    let (w, h) = (img.width as usize, img.height as usize);
    let rest = |from: u64| data.get(from.min(data.len() as u64) as usize..).unwrap_or(&[]);
    let mask: Vec<u8> = if e.bpp == 32 {
        // the fourth byte of each pixel, rows bottom first ("L", 0, -1)
        let Some(bytes) = rest(o).get(..w * h * 4) else { return Err(said("buffer is not large enough")) };
        let rows = (0..h).rev().flat_map(|y| &bytes[y * w * 4..(y + 1) * w * 4]);
        room::collected(w * h, rows.skip(3).step_by(4).copied())?
    } else {
        // the AND mask: 1-bit rows padded to 32 bits, inverted, bottom first
        let padded = w.div_ceil(32) * 32;
        let total = padded * h / 8;
        let start = e.offset as i128 + e.size as i128 - total as i128;
        if start < 0 {
            return Err(said(format!("negative seek value {start}")));
        }
        let bits = &rest(start as u64)[..rest(start as u64).len().min(total)];
        let stride = padded / 8;
        if w > 0 && h > 0 && bits.len() < stride * (h - 1) + w.div_ceil(8) {
            return Err(said("not enough image data"));
        }
        let mut m = room::filled::<u8>(w * h)?;
        for y in 0..h {
            let row = &bits[(h - 1 - y) * stride..];
            for x in 0..w {
                m[y * w + x] = if row[x >> 3] & (0x80 >> (x & 7)) != 0 { 0 } else { 255 };
            }
        }
        m
    };
    let mut rgba = pil::load_rgba(data, &img).map_err(said)?;
    for (p, &a) in rgba.chunks_exact_mut(4).zip(&mask) {
        p[3] = a;
    }
    Ok(Array { width: w, height: h, channels: 4, values: Values::U8(rgba) })
}

/// `_read_icon`.
pub fn read(data: &[u8], budget: Budget) -> Read {
    slurp_room(data, budget, "icon")?;
    let cursor = data[2] == 2;
    let kind = if cursor { "CUR" } else { "ICO" };
    check_icon(data, kind, budget)?;
    // Each entry's planes and bits per pixel as its picture says (a cursor
    // keeps its hotspot there, many icons leave them zero).
    let mut fixed = room::copied(data)?;
    fixed[2] = 1;
    let count = le16(data, 4) as usize;
    for i in 0..count.min((data.len() - 6) / 16) {
        let at = 6 + 16 * i;
        let at_pic = le32(data, at + 12) as usize;
        let start = data.get(at_pic.min(data.len())..data.len().min(at_pic.saturating_add(16))).unwrap_or(&[]);
        let depth = if start.starts_with(PNG_MAGIC) { 32 } else if start.len() == 16 { le16(start, 14) } else { 0 };
        fixed[at + 4..at + 6].copy_from_slice(&1u16.to_le_bytes());
        fixed[at + 6..at + 8].copy_from_slice(&(depth as u16).to_le_bytes());
    }
    let entries = ico_file(&fixed).map_err(said)?;
    // max((square, bpp)): the first of the largest
    let best = entries.iter().reduce(|a, b| if (b.square, b.bpp) > (a.square, a.bpp) { b } else { a });
    let Some(best) = best else { return Err(said("max() iterable argument is empty")) };
    check_room(best.width as usize, best.height as usize, 9, budget, "icon")?;
    let mut got = Got::new(frame(&fixed, best, false)?);
    got.kind = Some(kind.into());
    Ok(got)
}

/// `_read_pillow`: Pillow's ICO reader (`IcoImageFile`: the first picture
/// of `IcoFile`'s list, the file's own bits per pixel) or its CUR reader
/// (the largest cursor's bitmap, no mask), then `_check_icon`.
pub fn read_pillow(file: &Path, data: &[u8], budget: Budget) -> Read {
    if data[2] == 2 {
        return match pil::open(data, &extension(file)) {
            pil::Opened::Image(img) => {
                check_icon(data, img.format, budget)?;
                let d = pil::read_image(data, &img, budget)?;
                let values = match d.samples {
                    Samples::U8(v) => Values::U8(v),
                    Samples::U16(v) => Values::U16(v),
                };
                let mut got = Got::new(Array { width: d.width, height: d.height, channels: d.channels, values });
                got.kind = Some(img.format.into());
                Ok(got)
            }
            pil::Opened::Raised(why) => Err(said(why)),
            pil::Opened::Declined => Err(Refused::Unidentified),
            pil::Opened::Other(what) => Err(said(format!("it begins like a {what} file"))),
        };
    }
    // IcoFile's IndexError and struct.error: Image.open tries the others
    let entries = ico_file(data).map_err(|_| Refused::Unidentified)?;
    let Some(first) = entries.first() else { return Err(Refused::Unidentified) };
    let at = first.offset as usize;
    let (array, grey) = if data.get(at..at.saturating_add(8)) == Some(PNG_MAGIC) {
        let (w, h, rgb, grey) = png_frame(&data[at..])?;
        (Array { width: w, height: h, channels: 3, values: Values::U8(rgb) }, grey)
    } else {
        (frame(data, first, true)?, false)
    };
    check_icon(data, "ICO", budget)?;
    check_need(array.width, array.height, if grey { 5 } else { 11 }, 16, budget, "ICO")?;
    let array = if grey {
        let Values::U8(rgb) = &array.values else { unreachable!() };
        Array { channels: 1, values: Values::U8(room::collected(rgb.len() / 3, rgb.iter().step_by(3).copied())?), ..array }
    } else {
        array
    };
    let mut got = Got::new(array);
    got.kind = Some("ICO".into());
    Ok(got)
}

/// `_read_wic`: Windows' ICO codec, the last road where there is one.
#[cfg(windows)]
pub fn read_wic(data: &[u8], budget: Budget) -> Read {
    let (d, label) = crate::small::wic::read_wic_words(data, ".ico", budget)?;
    let values = match d.samples {
        Samples::U8(v) => Values::U8(v),
        Samples::U16(v) => Values::U16(v),
    };
    let mut got = Got::new(Array { width: d.width, height: d.height, channels: d.channels, values });
    got.kind = Some(label);
    got.via = Some("Windows codecs");
    Ok(got)
}

/// Where the pointer of `width` x `height` pixels in the file points: the largest, which is
/// the one that is opened. (Kept from then on: at a save its file may be gone, P6-L10.)
pub fn spot(data: &[u8], width: u32, height: u32) -> Option<[u16; 2]> {
    let side = |v: u8| if v == 0 { 256 } else { v as u32 };
    let count = le16(data.get(..6)?, 4) as usize;
    let entry = data[6..].chunks_exact(16).take(count).find(|e| [side(e[0]), side(e[1])] == [width, height])?;
    Some([le16(entry, 4) as u16, le16(entry, 6) as u16])
}

/// The file's extension, lower case, without its dot.
fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_sizes() {
        let mut bmp = vec![0u8; 40];
        bmp[0] = 40;
        bmp[4] = 32;
        bmp[8] = 64;
        assert_eq!(stream_size(&bmp), Some((32, 32)));
        let mut png = PNG_MAGIC.to_vec();
        png.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 1, 0, 0, 0, 0, 48]);
        assert_eq!(stream_size(&png), Some((256, 48)));
    }
}
