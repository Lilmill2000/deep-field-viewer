//! Photoshop (PSD and PSB): `formats._read_psd` (formats.py:812-925), the
//! finished ("merged") picture read straight from the file; then Pillow's
//! reader (`read_pillow`), ported: the files `_read_psd` refuses that
//! Pillow reads (multichannel, 8-bit "bitmap" and Lab pictures, packed
//! rows that overrun their lines) read as Pillow reads them. Indexed and
//! 1-bit bitmap files, which only Pillow reads, are dropped (PHASE5_DESIGN
//! 4.10), and so is a ZIP-compressed merged picture (Pillow hands back no
//! pixels for it).

use std::path::Path;

use super::{check_room, dropped, incomplete, tone, Array, Got, Read, Values};
use crate::budget::Budget;
use crate::error::Error;
use crate::small::{said, Refused};
use crate::sniff::Kind;

/// `_PSD_MODES`: (what to call it, colour channels).
fn mode_of(mode: u16) -> Option<(&'static str, usize)> {
    Some(match mode {
        1 => ("grey", 1),
        8 => ("duotone", 1),
        3 => ("RGB", 3),
        4 => ("CMYK", 4),
        9 => ("Lab", 3),
        _ => return None,
    })
}

/// The file read as Python's `fh`: a position, reads that stop at the end.
struct Fh<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Fh<'a> {
    fn read(&mut self, n: usize) -> &'a [u8] {
        let end = self.pos.saturating_add(n).min(self.data.len());
        let s = &self.data[self.pos.min(end)..end];
        self.pos = end;
        s
    }

    fn size(&self) -> u64 {
        self.data.len() as u64
    }

    /// `length(count_bytes)`: a count of bytes that must lie within the file.
    fn length(&mut self, count_bytes: usize) -> Result<u64, Refused> {
        let raw = self.read(count_bytes);
        if raw.len() < count_bytes {
            return Err(incomplete("Photoshop", self.size(), self.pos as u128 + count_bytes as u128));
        }
        let number = raw.iter().fold(0u64, |v, &b| v << 8 | b as u64);
        if self.pos as u128 + number as u128 > self.size() as u128 {
            return Err(incomplete("Photoshop", self.size(), self.pos as u128 + number as u128));
        }
        Ok(number)
    }
}

/// `_psd_profile`: the colour profile among the image resources (number 1039).
fn profile(resources: &[u8]) -> Option<Vec<u8>> {
    let mut at = 0usize;
    while at + 12 <= resources.len() && &resources[at..at + 4] == b"8BIM" {
        let number = u16::from_be_bytes([resources[at + 4], resources[at + 5]]);
        at += 6 + (resources[at + 6] as usize + 2) / 2 * 2;
        if at + 4 > resources.len() {
            break;
        }
        let size = u32::from_be_bytes(resources[at..at + 4].try_into().unwrap()) as usize;
        at += 4;
        if number == 1039 {
            let p = &resources[at.min(resources.len())..at.saturating_add(size).min(resources.len())];
            return (!p.is_empty()).then(|| crate::room::profile(p));
        }
        at += size + (size & 1);
    }
    None
}

/// imagecodecs' `packbits_decode(blob, out=size)`: Err with its words.
fn packbits(blob: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    let (mut i, mut o) = (0, 0);
    while i < blob.len() {
        let n = blob[i] as usize;
        i += 1;
        if n < 128 {
            let k = n + 1;
            if i + k > blob.len() {
                if n == 0 && i == blob.len() {
                    break; // a 0 that ends the data is let pass (probed)
                }
                return Err("imcd_packbits_decode returned IMCD_INPUT_CORRUPT");
            }
            if o + k > out.len() {
                return Err("imcd_packbits_decode returned IMCD_OUTPUT_TOO_SMALL");
            }
            out[o..o + k].copy_from_slice(&blob[i..i + k]);
            i += k;
            o += k;
        } else if n > 128 {
            let k = 257 - n;
            let Some(&v) = blob.get(i) else { return Err("imcd_packbits_decode returned IMCD_INPUT_CORRUPT") };
            i += 1;
            if o + k > out.len() {
                return Err("imcd_packbits_decode returned IMCD_OUTPUT_TOO_SMALL");
            }
            out[o..o + k].fill(v);
            o += k;
        }
    }
    Ok(o)
}

/// What a Photoshop file says of its merged picture.
pub(crate) struct Head<'a> {
    label: &'static str,
    /// Colour channels, and those that are read: with the transparency.
    used: usize,
    pub keep: usize,
    pub transparent: bool,
    pub mode: u16,
    pub depth: u16,
    pub channels: usize,
    pub width: usize,
    pub height: usize,
    resources: &'a [u8],
    /// 1: PackBits.
    pub compression: u32,
    /// Bytes a count of bytes takes, in the list of a packed picture's rows.
    pub item: usize,
    /// Where what follows the compression starts.
    pub start: usize,
}

impl Head<'_> {
    pub fn icc(&self) -> Option<Vec<u8>> {
        if self.mode == 3 { profile(self.resources) } else { None }
    }

    /// The start of a file that holds `rows` rows of this picture, up to the
    /// compression, and only the channels that are read.
    pub fn text(&self, rows: usize) -> Vec<u8> {
        let mut out = b"8BPS\0".to_vec();
        let wide = self.item * 2;
        out.push(self.item as u8 / 2);
        out.extend([0; 6]);
        out.extend((self.keep as u16).to_be_bytes());
        out.extend((rows as u32).to_be_bytes());
        out.extend((self.width as u32).to_be_bytes());
        out.extend(self.depth.to_be_bytes());
        out.extend(self.mode.to_be_bytes());
        out.extend([0; 8]);
        let count = |n: usize| (n as u64).to_be_bytes()[8 - wide..].to_vec();
        if self.transparent {
            out.extend(count(wide + 2));
            out.extend(count(2));
            out.extend([0xFF; 2]);
        } else {
            out.extend(count(0));
        }
        out.extend((self.compression as u16).to_be_bytes());
        out
    }
}

pub(crate) fn head(data: &[u8]) -> Result<Head<'_>, Refused> {
    let mut fh = Fh { data, pos: 0 };
    let head = fh.read(26);
    if head.len() < 26 || &head[..4] != b"8BPS" {
        return Err(said("not a Photoshop file"));
    }
    let be16 = |at: usize| u16::from_be_bytes([head[at], head[at + 1]]);
    let be32 = |at: usize| u32::from_be_bytes(head[at..at + 4].try_into().unwrap());
    let (version, channels, height, width, depth, mode) = (be16(4), be16(12) as usize, be32(14) as usize, be32(18) as usize, be16(22), be16(24));
    let known = mode_of(mode);
    if !matches!(version, 1 | 2) || known.is_none() || !matches!(depth, 8 | 16 | 32) || (mode == 4 && depth == 32) {
        return Err(said(format!("version {version}, colour mode {mode} at {depth} bits is not read here")));
    }
    let (label, used) = known.unwrap();
    let wide = if version == 1 { 4 } else { 8 };
    let skip = fh.length(4)? as usize;
    fh.pos += skip; // colour mode data (a palette, duotone curves)
    let n = fh.length(4)? as usize;
    let resources = fh.read(n);
    let layers = fh.length(wide)? as usize;
    let after = fh.pos + layers;
    // A negative layer count: the first channel past the colours is the
    // merged picture's transparency.
    let mut transparent = false;
    if layers >= wide + 2 {
        fh.pos += wide;
        let b = fh.read(2);
        transparent = b.len() == 2 && i16::from_be_bytes([b[0], b[1]]) < 0;
    }
    fh.pos = after;
    let compression = fh.read(2).iter().fold(0u32, |v, &b| v << 8 | b as u32);
    if !matches!(compression, 0 | 1) || channels < used {
        return Err(said(format!("compression {compression} with {channels} channels is not read here")));
    }
    let keep = used + (transparent && matches!(mode, 1 | 3) && channels > used) as usize;
    Ok(Head { label, used, keep, transparent, mode, depth, channels, width, height, resources, compression, item: wide / 2, start: fh.pos })
}

/// `_read_psd`.
pub fn read(data: &[u8], budget: Budget) -> Read {
    let head = head(data)?;
    let Head { label, used, keep, mode, depth, channels, width, height, compression, item, start, .. } = head;
    let mut fh = Fh { data, pos: start };
    let size = (depth / 8) as usize;
    check_room(width, height, keep * size, budget, "Photoshop")?;
    let plane = height * width * size;
    let n = width * height;
    // The planes, pixel by pixel (moveaxis), high byte first turned round:
    // each written into the one array as it comes (a stored plane straight
    // from the file, a packed one through one plane's room), not held
    // planes and array at once (P5-8 review: 210.6 MB peak for a 6000 x
    // 4000 RGB file before, against Python's 197.7).
    let mut values = match size {
        1 => Values::U8(super::zeroed(n * keep)?),
        2 => Values::U16(super::zeroed(n * keep)?),
        _ => Values::F32(super::zeroed(n * keep)?),
    };
    let put = |values: &mut Values, k: usize, p: &[u8]| match values {
        Values::U8(v) => v.iter_mut().skip(k).step_by(keep).zip(p).for_each(|(d, &s)| *d = s),
        Values::U16(v) => v.iter_mut().skip(k).step_by(keep).zip(p.chunks_exact(2)).for_each(|(d, s)| *d = u16::from_be_bytes([s[0], s[1]])),
        Values::F32(v) => {
            v.iter_mut().skip(k).step_by(keep).zip(p.chunks_exact(4)).for_each(|(d, s)| *d = f32::from_be_bytes([s[0], s[1], s[2], s[3]]))
        }
        _ => unreachable!("made above"),
    };
    if compression == 0 {
        let need = fh.pos as u128 + keep as u128 * plane as u128;
        if need > fh.size() as u128 {
            return Err(incomplete("Photoshop", fh.size(), need));
        }
        for k in 0..keep {
            put(&mut values, k, &data[fh.pos + k * plane..fh.pos + (k + 1) * plane]);
        }
    } else {
        // Each row PackBits-packed, and the file lists how long each came out.
        let want = channels * height * item;
        let raw = fh.read(want);
        if raw.len() % item != 0 {
            return Err(said("buffer size must be a multiple of element size"));
        }
        if raw.len() < want {
            return Err(incomplete("Photoshop", fh.size(), fh.pos as u128 + want as u128));
        }
        let count = |i: usize| raw[i * item..(i + 1) * item].iter().fold(0u64, |v, &b| v << 8 | b as u64);
        let packed: Vec<u64> = (0..keep).map(|c| (0..height).map(|y| count(c * height + y)).sum()).collect();
        let total: u128 = packed.iter().map(|&p| p as u128).sum();
        if fh.pos as u128 + total > fh.size() as u128 {
            return Err(incomplete("Photoshop", fh.size(), fh.pos as u128 + total));
        }
        let mut out = super::zeroed::<u8>(plane)?;
        for (k, &p) in packed.iter().enumerate() {
            let blob = fh.read(p as usize);
            let got = packbits(blob, &mut out).map_err(said)?;
            if got != plane {
                return Err(Refused::Error(Error::damaged(
                    "Part of this Photoshop file is damaged: its packed rows don't add up to the picture its header describes. Get a fresh copy of the file.",
                )));
            }
            put(&mut values, k, &out);
        }
    }
    let kind = if mode != 3 { format!("Photoshop ({label})") } else { "Photoshop".to_string() };
    if mode == 4 {
        // stored as paper showing, not ink laid down: 255 is no ink
        let rgb = tone::inks_to_rgb8(width, height, keep, &values, depth as u32, true)?;
        drop(values);
        let mut got = Got::new(Array { width, height, channels: 3, values: Values::U8(rgb) });
        got.kind = Some(kind);
        got.bits = Some(depth as u8);
        return Ok(got);
    }
    let mut channels = keep;
    if mode == 9 {
        channels = 1;
    }
    if keep > used && matches!(depth, 8 | 16) && crate::PAGE == [255, 255, 255] {
        // A transparent merged picture is stored laid on white already:
        // max(stored, white x (1 - alpha)) clears what lies under none of it.
        match &mut values {
            Values::U8(v) => v.chunks_exact_mut(keep).for_each(|px| {
                let a = px[keep - 1];
                px[..keep - 1].iter_mut().for_each(|c| *c = (*c).max(255 - a));
            }),
            Values::U16(v) => v.chunks_exact_mut(keep).for_each(|px| {
                let a = px[keep - 1];
                px[..keep - 1].iter_mut().for_each(|c| *c = (*c).max(65535 - a));
            }),
            _ => unreachable!("8 or 16 bits"),
        }
        channels = keep - 1;
    }
    if channels < keep {
        // the channels kept, closed up in place
        fn close_up<T: Copy>(v: &mut Vec<T>, from: usize, to: usize) {
            let n = v.len() / from;
            for i in 0..n {
                for k in 0..to {
                    v[i * to + k] = v[i * from + k];
                }
            }
            v.truncate(n * to);
            v.shrink_to_fit();
        }
        match &mut values {
            Values::U8(v) => close_up(v, keep, channels),
            Values::U16(v) => close_up(v, keep, channels),
            Values::F32(v) => close_up(v, keep, channels),
            _ => unreachable!("made above"),
        }
    }
    let mut got = Got::new(Array { width, height, channels, values });
    got.kind = Some(kind);
    got.icc = head.icc();
    Ok(got)
}

/// The file as Pillow's `fp`: reads stop at the end, a seek may go past it
/// (and every read from there is empty).
struct Pfh<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Pfh<'a> {
    fn read(&mut self, n: usize) -> &'a [u8] {
        if self.pos >= self.data.len() {
            return &[];
        }
        let end = self.pos + n.min(self.data.len() - self.pos);
        let s = &self.data[self.pos..end];
        self.pos = end;
        s
    }

    /// `i16(read(2))` and `i32(read(4))`: struct.error (None) when short.
    fn be(&mut self, n: usize) -> Option<u64> {
        let b = self.read(n);
        (b.len() == n).then(|| b.iter().fold(0u64, |v, &x| v << 8 | x as u64))
    }
}

/// A Pillow mode the PSD reader opens a picture in.
#[derive(Clone, Copy, PartialEq)]
enum PilMode {
    One,
    L,
    P,
    Rgb,
    Rgba,
    Cmyk,
    Lab,
}

/// How a tile's bytes come: Pillow's raw or packbits decoder.
#[derive(Clone, Copy, PartialEq)]
enum Coding {
    Raw,
    PackBits,
}

/// What Pillow's decoder made of a tile's stream: done, or the stream ran
/// dry with this many bytes it could not use yet.
enum Fed {
    Done,
    Short(usize),
}

/// Pillow's RawDecode for an 8-bit band: whole rows of `row` bytes.
fn raw_rows(stream: &[u8], row: usize, rows: usize, mut put: impl FnMut(usize, &[u8])) -> Fed {
    for y in 0..rows {
        let Some(line) = stream.get(y * row..(y + 1) * row) else {
            return Fed::Short(stream.len() - y * row);
        };
        put(y, line);
    }
    Fed::Done
}

/// Pillow's PackBitsDecode: one stream for the whole band, a run or a
/// literal that would cross the end of a row cut there (the rest of it
/// dropped), a token not yet whole waiting for more.
fn packbits_rows(stream: &[u8], row: usize, rows: usize, line: &mut [u8], mut put: impl FnMut(usize, &[u8])) -> Fed {
    let (mut i, mut x, mut y) = (0usize, 0usize, 0usize);
    loop {
        let Some(&code) = stream.get(i) else { return Fed::Short(0) };
        if code & 0x80 != 0 {
            if code == 0x80 {
                i += 1;
                continue;
            }
            let Some(&v) = stream.get(i + 1) else { return Fed::Short(stream.len() - i) };
            let n = (257 - code as usize).min(row - x);
            line[x..x + n].fill(v);
            x += n;
            i += 2;
        } else {
            let n = code as usize + 1;
            if stream.len() - i < n + 1 {
                return Fed::Short(stream.len() - i);
            }
            let k = n.min(row - x);
            line[x..x + k].copy_from_slice(&stream[i + 1..i + 1 + k]);
            x += k;
            i += n + 1;
        }
        if x >= row {
            put(y, line);
            x = 0;
            y += 1;
            if y >= rows {
                return Fed::Done;
            }
        }
    }
}

/// Pillow's `PsdImageFile._open` and `ImageFile.load` (Pillow 13.0.0), with
/// `_read_pillow`'s memory check between and its handling of the modes:
/// grey, RGB and RGBA as they are, CMYK brought to RGB by Pillow's
/// `cmyk2rgb`, Lab shown as its lightness; the colour profile kept for
/// grey and RGB only. After `_read_psd` gave up: a PSB, a mode and depth
/// Pillow does not know, or a header cut short are "cannot identify"; too
/// few channels, counts cut short and pixel data that ends early are
/// Pillow's OSError words; rows whose packed data overruns them are read
/// on as Pillow reads them. Bitmap and indexed pictures, and ZIP-compressed
/// ones (Pillow hands back no pixels for them), are dropped (4.10).
pub fn read_pillow(_file: &Path, data: &[u8], budget: Budget) -> Read {
    let unid = || Refused::Unidentified;
    let mut f = Pfh { data, pos: 0 };
    let s = f.read(26);
    if s.len() < 26 || &s[..4] != b"8BPS" || s[4..6] != [0, 1] {
        return Err(unid()); // "not a PSD file", or struct.error: SyntaxError
    }
    let be16 = |at: usize| u16::from_be_bytes([s[at], s[at + 1]]);
    let be32 = |at: usize| u32::from_be_bytes(s[at..at + 4].try_into().unwrap()) as usize;
    let (bits, psd_channels, psd_mode) = (be16(22), be16(12) as usize, be16(24));
    let (mut mode, mut channels) = match (psd_mode, bits) {
        (0, 1) => (PilMode::One, 1),
        (0, 8) | (1, 8) | (7, 8) | (8, 8) => (PilMode::L, 1),
        (2, 8) => (PilMode::P, 1),
        (3, 8) => (PilMode::Rgb, 3),
        (4, 8) => (PilMode::Cmyk, 4),
        (9, 8) => (PilMode::Lab, 3),
        _ => return Err(unid()), // MODES' KeyError
    };
    if channels > psd_channels {
        return Err(said("not enough channels"));
    }
    if mode == PilMode::Rgb && psd_channels == 4 {
        (mode, channels) = (PilMode::Rgba, 4);
    }
    let (width, height) = (be32(18), be32(14));
    // colour mode data
    let size = f.be(4).ok_or_else(unid)? as usize;
    if size > 0 {
        f.read(size);
    }
    // image resources: the last colour profile (1039) is kept
    let mut icc: Option<Vec<u8>> = None;
    let size = f.be(4).ok_or_else(unid)? as usize;
    if size > 0 {
        let end = f.pos + size;
        while f.pos < end {
            f.read(4);
            let id = f.be(2).ok_or_else(unid)?;
            let n = *f.read(1).first().ok_or_else(unid)? as usize;
            let name = f.read(n);
            if name.len() & 1 == 0 {
                f.read(1);
            }
            let n = f.be(4).ok_or_else(unid)? as usize;
            let d = f.read(n);
            if d.len() & 1 == 1 {
                f.read(1);
            }
            if id == 1039 {
                icc = Some(crate::room::profile(d));
            }
        }
    }
    // layer and mask information
    let size = f.be(4).ok_or_else(unid)? as usize;
    if size > 0 {
        let end = f.pos + size;
        f.be(4).ok_or_else(unid)?;
        f.pos = end;
    }
    // _maketile
    let compression = f.be(2).ok_or_else(unid)?;
    let mut offset = f.pos;
    let mut tiles: Vec<(Coding, usize)> = Vec::new();
    if compression == 0 {
        for _ in 0..channels {
            tiles.push((Coding::Raw, offset));
            offset += width * height;
        }
    } else if compression == 1 {
        let want = channels * height * 2;
        let counts = f.read(want);
        if counts.len() < want {
            return Err(said("Truncated File Read"));
        }
        offset = f.pos;
        let mut i = 0;
        for _ in 0..channels {
            tiles.push((Coding::PackBits, offset));
            for _ in 0..height {
                offset += u16::from_be_bytes([counts[i], counts[i + 1]]) as usize;
                i += 2;
            }
        }
    }
    // _read_pillow: what it holds at once, Pillow's picture among it
    let per_pixel = match mode {
        PilMode::One | PilMode::P => 1 + 3,
        PilMode::L => 1 + 1 + 3,
        PilMode::Rgb => 4 + 4,
        PilMode::Rgba => 4 + 4 + 3,
        PilMode::Cmyk => 4 + 3,
        PilMode::Lab => 4 + 1 + 3,
    };
    crate::small::check_need(width, height, per_pixel, 16, budget, "PSD")?;
    match mode {
        PilMode::One => return Err(dropped(Kind::Psd, "bitmap (1-bit) Photoshop")),
        PilMode::P => return Err(dropped(Kind::Psd, "indexed-colour Photoshop")),
        _ => {}
    }
    if tiles.is_empty() {
        return Err(if matches!(compression, 2 | 3) {
            dropped(Kind::Psd, "ZIP-compressed Photoshop")
        } else {
            said("cannot load this image")
        });
    }
    if width == 0 || height == 0 {
        return Err(said("tile cannot extend outside image"));
    }
    // ImageFile.load: each band from its offset on, its decoder fed the
    // file from there until it has every row.
    let n = width * height;
    let mut bands: Vec<Vec<u8>> = Vec::with_capacity(channels);
    let mut line = super::zeroed::<u8>(width)?;
    for &(coding, at) in &tiles {
        let mut band = super::zeroed::<u8>(n)?;
        let stream = &data[at.min(data.len())..];
        let put = |y: usize, row: &[u8]| band[y * width..(y + 1) * width].copy_from_slice(row);
        let fed = match coding {
            Coding::Raw => raw_rows(stream, width, height, put),
            Coding::PackBits => packbits_rows(stream, width, height, &mut line, put),
        };
        if let Fed::Short(left) = fed {
            return Err(said(format!("image file is truncated ({left} bytes not processed)")));
        }
        bands.push(band);
    }
    let mut got = match mode {
        PilMode::Cmyk => {
            // the ";I" unpackers turn the stored paper back into ink; then cmyk2rgb
            let mut rgb = super::zeroed::<u8>(n * 3)?;
            for (i, px) in rgb.chunks_exact_mut(3).enumerate() {
                px.copy_from_slice(&crate::colour::cmyk::pillow([0, 1, 2, 3].map(|k| 255 - bands[k][i])));
            }
            drop(bands);
            Got::new(Array { width, height, channels: 3, values: Values::U8(rgb) })
        }
        PilMode::L | PilMode::Lab => {
            let grey = bands.swap_remove(0);
            Got::new(Array { width, height, channels: 1, values: Values::U8(grey) })
        }
        _ => {
            let c = bands.len();
            let mut v = super::zeroed::<u8>(n * c)?;
            for (k, band) in bands.iter().enumerate() {
                for i in 0..n {
                    v[i * c + k] = band[i];
                }
            }
            drop(bands);
            Got::new(Array { width, height, channels: c, values: Values::U8(v) })
        }
    };
    got.kind = Some("PSD".to_string());
    got.icc = if matches!(mode, PilMode::L | PilMode::Rgb | PilMode::Rgba) { icc } else { None };
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packbits_as_imagecodecs() {
        let mut out = [0u8; 6];
        assert_eq!(packbits(b"\x02abc\x02def", &mut out), Ok(6));
        assert_eq!(&out, b"abcdef");
        assert!(packbits(b"\x02abc\x02def", &mut [0u8; 4]).is_err());
        assert_eq!(packbits(b"\xfeX", &mut [0u8; 5]), Ok(3));
        assert_eq!(packbits(b"\x80\x00a", &mut [0u8; 1]), Ok(1));
        assert!(packbits(b"\x05ab", &mut [0u8; 6]).is_err());
        // as imagecodecs 2026.11.11: a last byte 0 is let pass, any other short count is not
        assert_eq!(packbits(b"\x00a\x00", &mut [0u8; 1]), Ok(1));
        assert_eq!(packbits(b"\x00", &mut [0u8; 4]), Ok(0));
        assert!(packbits(b"\x00a\x01", &mut [0u8; 8]).is_err());
        assert!(packbits(b"\x01a", &mut [0u8; 8]).is_err());
        assert!(packbits(b"\x00a\xff", &mut [0u8; 8]).is_err());
    }
}
