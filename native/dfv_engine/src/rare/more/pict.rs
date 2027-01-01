//! PICT, the pictures of the Macintosh before OS X ("Inside Macintosh: Imaging
//! With QuickDraw", appendix A): a list of drawing commands. The pictures among
//! them are read, 1 to 32 bits a pixel, packed or not, or a JPEG by QuickTime,
//! and put together where they belong. A file whose lines, shapes or texts are
//! left out says so, and one that has nothing else is refused.

use super::super::legacy::rows::{be16, be32, room};
use super::super::{zeroed, Array, Got, Read, Values};
use super::iff::ByteRun;
use crate::budget::Budget;
use crate::jpeg::turbo::{Layout, Turbo};
use crate::messages;
use crate::room::{filled, more};
use crate::small::{said, Refused};

const NAME: &str = "PICT";

/// How far in the picture begins: behind 512 bytes that may hold anything, or at
/// once. The second version is known by itself, the first by the name too.
fn begins(head: &[u8], ext: &str) -> Option<usize> {
    let named = matches!(ext, ".pict" | ".pct");
    [512, 0].into_iter().find(|at| match head.get(at + 10..at + 16) {
        Some([0, 0x11, 2, 0xFF, 0x0C, 0]) => *at > 0 || named,
        Some([0x11, 1, ..]) => named,
        _ => false,
    })
}

pub fn is(head: &[u8], ext: &str) -> bool {
    begins(head, ext).is_some()
}

/// Top, left, bottom, right.
type Rect = [i32; 4];

fn rect(d: &[u8], at: usize) -> Option<Rect> {
    let d = d.get(at..at + 8)?;
    Some([0, 2, 4, 6].map(|i| i16::from_be_bytes([d[i], d[i + 1]]) as i32))
}

fn size(r: Rect) -> Option<(usize, usize)> {
    let (w, h) = (r[3] - r[1], r[2] - r[0]);
    (w > 0 && h > 0).then_some((w as usize, h as usize))
}

/// A picture among the commands.
struct Part<'a> {
    /// Which of its pixels are shown, and where.
    from: Rect,
    to: Rect,
    held: Held<'a>,
}

/// Where its pixels are.
enum Held<'a> {
    Map(Map),
    Jpeg(&'a [u8]),
}

/// What the commands draw.
struct Drawn<'a> {
    parts: Vec<Part<'a>>,
    /// The file has its end.
    whole: bool,
    /// Lines, shapes or texts are among it, which aren't drawn here.
    left_out: bool,
}

struct Map {
    bounds: Rect,
    line: usize,
    /// Bits a pixel, and samples a pixel of 32.
    depth: usize,
    samples: usize,
    packing: usize,
    colours: Vec<[u8; 3]>,
    at: usize,
}

pub fn read(ext: &str, data: &[u8], budget: Budget) -> Read {
    let start = begins(data, ext).ok_or_else(|| said("its head isn't that of a PICT"))?;
    let frame = rect(data, start + 2).ok_or_else(cut)?;
    let Drawn { parts, whole, left_out } = commands(data, start + 10, *data.get(start + 10).ok_or_else(cut)? == 0)?;
    let Some(large) = parts.iter().max_by_key(|p| size(p.from).map_or(0, |(w, h)| w * h)) else {
        return Err(said("it is a drawing of lines, shapes or texts, not a picture"));
    };
    // A finer picture than the Mac's screen says so by a smaller place: all is
    // as fine as the largest one.
    let bad = || said("a picture in it has no place");
    let (Some((fw, fh)), Some((pw, ph)), Some((tw, th))) = (size(frame), size(large.from), size(large.to)) else { return Err(bad()) };
    let fine = |v: i64, p: usize, t: usize| (v * p as i64 + t as i64 / 2).div_euclid(t as i64);
    let (width, height) = (fine(fw as i64, pw, tw) as usize, fine(fh as i64, ph, th) as usize);
    room(width, height, 4, budget, NAME, data.len(), width as u128 * height as u128 / 1024)?;
    // Pictures may lie on each other, but not without end: a few bytes would ask
    // for hours of work.
    let shown: u128 = parts.iter().filter_map(|p| size(p.from)).map(|(w, h)| w as u128 * h as u128).sum();
    if shown > (4 * (width * height) as u128).max(8 * data.len() as u128).max(1 << 24) {
        return Err(said("the pictures in it cover each other too many times"));
    }
    let mut page = zeroed::<u8>(width * height * 4)?;
    page.fill(255);
    let mut all = whole;
    let (mut clear, mut solid, mut any) = (false, false, false);
    for part in &parts {
        let (Some((w, h)), Some(_)) = (size(part.from), size(part.to)) else { return Err(bad()) };
        let (x, y) = (fine((part.to[1] - frame[1]) as i64, pw, tw), fine((part.to[0] - frame[0]) as i64, ph, th));
        let (right, below) = (fine((part.to[3] - frame[1]) as i64, pw, tw), fine((part.to[2] - frame[0]) as i64, ph, th));
        if (right - x - w as i64).abs() > 1 || (below - y - h as i64).abs() > 1 {
            return Err(said("the pictures in it are of different resolutions"));
        }
        // Row `r` of the part, on the page where it lies on it.
        let mut put = |r: usize, row: &[[u8; 4]]| {
            any = true;
            let to = y + r as i64;
            if (0..height as i64).contains(&to) {
                let skip = (-x).max(0) as usize;
                let at = (to as usize * width + x.max(0) as usize) * 4;
                let room = width.saturating_sub(x.max(0) as usize);
                for (o, px) in page[at.min(width * height * 4)..].as_chunks_mut::<4>().0.iter_mut().take(room).zip(row.iter().skip(skip)) {
                    *o = *px;
                    clear |= px[3] < 255;
                    solid |= px[3] > 0;
                }
            }
        };
        all &= match &part.held {
            Held::Map(map) => map.rows(data, part.from, &mut put)?,
            Held::Jpeg(file) => jpeg(file, part.from, budget, &mut put)?,
        };
    }
    if !any {
        return Err(cut());
    }
    // An opacity of 0 everywhere is a byte that nobody set.
    let mut channels = 4;
    if !(clear && solid) {
        channels = 3;
        (1..width * height).for_each(|i| page.copy_within(4 * i..4 * i + 3, 3 * i));
        page.truncate(width * height * 3);
    }
    let mut got = Got::new(Array { width, height, channels, values: Values::U8(page) });
    got.warning = (!all).then(|| messages::DAMAGED_PART.to_string());
    if left_out {
        match &mut got.warning {
            Some(said) => *said = format!("{said} {}", messages::PICT_LEFT_OUT),
            None => got.note = Some(messages::PICT_LEFT_OUT.into()),
        }
    }
    Ok(got)
}

fn cut() -> Refused {
    said("it ends too soon")
}

/// The pictures among the commands from `at` on.
/// `long`: a command's number has two bytes, and begins at an even place.
fn commands(data: &[u8], mut at: usize, long: bool) -> Result<Drawn<'_>, Refused> {
    let (mut parts, mut left_out, first) = (Vec::new(), false, at);
    let short = |at: usize| be16(data, at).ok_or_else(cut);
    // (Each takes a byte at least: this ends.)
    loop {
        at += if long { (at - first) % 2 } else { 0 };
        let code = if long { be16(data, at) } else { data.get(at).map(|b| *b as usize) };
        more(&mut parts, 1)?;
        // One that was cut shows what it has.
        let Some(code) = code else { return if parts.is_empty() { Err(cut()) } else { Ok(Drawn { parts, whole: false, left_out }) } };
        at += 1 + long as usize;
        let len = match code {
            0xFF => return Ok(Drawn { parts, whole: true, left_out }),
            0x90 | 0x91 | 0x98..=0x9B => {
                let (part, end) = map(data, at, code)?;
                parts.push(part);
                end - at
            }
            0x8200 => {
                let len = 4 + be32(data, at).ok_or_else(cut)?;
                parts.push(quicktime(data, at + 4)?);
                len
            }
            0 | 0x17..=0x19 | 0x1C | 0x1E | 0x38..=0x3F | 0x48..=0x4F | 0x58..=0x5F | 0x68..=0x6F | 0x78..=0x7F | 0x88..=0x8F | 0xB0..=0xCF | 0x8000..=0x80FF => 0,
            0x04 | 0x11 => 1,
            0x03 | 0x05 | 0x08 | 0x0D | 0x15 | 0x16 | 0x23 | 0xA0 => 2,
            0x06 | 0x07 | 0x0B | 0x0C | 0x0E | 0x0F | 0x21 => 4,
            0x1A | 0x1B | 0x1D | 0x1F | 0x22 => 6,
            0x02 | 0x09 | 0x0A | 0x10 | 0x20 | 0x30..=0x37 | 0x40..=0x47 | 0x50..=0x57 => 8,
            0x60..=0x67 => 12,
            0x01 | 0x70..=0x77 | 0x80..=0x87 => short(at)?.max(2),
            0x24..=0x27 | 0x2C..=0x2F | 0x92..=0x97 | 0x9C..=0x9F | 0xA2..=0xAF => 2 + short(at)?,
            0x28 => 5 + *data.get(at + 4).ok_or_else(cut)? as usize,
            0x29 | 0x2A => 2 + *data.get(at + 1).ok_or_else(cut)? as usize,
            0x2B => 3 + *data.get(at + 2).ok_or_else(cut)? as usize,
            0xA1 => 4 + short(at + 2)?,
            0xD0..=0xFE | 0x8100..=0xFFFF => 4 + be32(data, at).ok_or_else(cut)?,
            0x100..=0x7FFF => code >> 8 << 1,
            // (Patterns of many colours: they are for shapes.)
            _ => return if parts.is_empty() { Err(said("it is a drawing with patterns, not a picture")) } else { Ok(Drawn { parts, whole: true, left_out: true }) },
        };
        // Lines, texts, rectangles, ovals, polygons, regions.
        left_out |= matches!(code, 0x20..=0x23 | 0x28..=0x2B | 0x30..=0x8F);
        at += len;
    }
}

/// One of the commands that draw pixels, and where it ends.
fn map(data: &[u8], mut at: usize, code: usize) -> Result<(Part<'static>, usize), Refused> {
    let direct = code >= 0x9A;
    at += if direct { 4 } else { 0 };
    let line = be16(data, at).ok_or_else(cut)?;
    let bounds = rect(data, at + 2).ok_or_else(cut)?;
    let field = |at: usize| be16(data, at).ok_or_else(cut);
    let (mut depth, mut samples, mut packing) = (1, 1, 0);
    let mut colours = vec![[255; 3], [0; 3]];
    if line & 0x8000 != 0 || direct {
        (packing, depth, samples) = (field(at + 12)?, field(at + 28)?, field(at + 30)?);
        at += 46;
        if !direct {
            let (flags, n) = (field(at + 4)?, field(at + 6)? + 1);
            let table = data.get(at + 8..at + 8 + 8 * n).ok_or_else(cut)?;
            colours = vec![[0; 3]; 256];
            for (i, c) in table.as_chunks::<8>().0.iter().enumerate() {
                // A device's table is in its order, any other says each colour's number.
                let i = if flags & 0x8000 != 0 { i } else { (c[0] as usize) << 8 | c[1] as usize };
                if let Some(to) = colours.get_mut(i) {
                    *to = [c[2], c[4], c[6]];
                }
            }
            at += 8 + 8 * n;
        }
    } else {
        at += 10;
    }
    let line = line & 0x3FFF;
    let (from, to) = (rect(data, at).ok_or_else(cut)?, rect(data, at + 8).ok_or_else(cut)?);
    let mode = field(at + 16)?;
    at += 18;
    if code % 2 == 1 {
        at += field(at)?.max(2);
    }
    let Some((w, h)) = size(bounds) else { return Err(said("a picture in it has no pixels")) };
    if !(matches!((direct, depth), (false, 1 | 2 | 4 | 8) | (true, 16)) || direct && depth == 32 && matches!(samples, 3 | 4)) || line * 8 < w * depth {
        return Err(said(format!("a picture of {depth} bits a pixel in rows of {line} bytes")));
    }
    // Copied, or black put on white, which comes to the same; or scattered for a screen of few colours.
    if !matches!(mode, 0 | 1 | 36 | 64) {
        return Err(said(format!("a picture is laid on the others in a mode that isn't read ({mode})")));
    }
    let packing = match (line, packing) {
        (..8, _) => 1,
        (_, 0) => if depth == 32 { 4 } else if depth == 16 { 3 } else { 0 },
        (_, packing) => packing,
    };
    if !direct && code < 0x98 || packing == 1 || packing == 2 {
        let line = if packing == 2 && depth == 32 { line / 4 * 3 } else { line };
        let packing = if packing == 2 && depth == 32 { 2 } else { 1 };
        return Ok((Part { from, to, held: Held::Map(Map { bounds, line, depth, samples, packing, colours, at }) }, at + line * h));
    }
    // Each row says how long it is.
    let start = at;
    for _ in 0..h {
        // (As far as the file goes: `h` may be any number.)
        let Some((len, head)) = packed_row(data, at, line) else { break };
        at += head + len;
    }
    Ok((Part { from, to, held: Held::Map(Map { bounds, line, depth, samples, packing, colours, at: start }) }, at))
}

/// How long the packed row at `at` is, one of `line` bytes, and the number that says so.
fn packed_row(data: &[u8], at: usize, line: usize) -> Option<(usize, usize)> {
    Some(if line > 250 { (be16(data, at)?, 2) } else { (*data.get(at)? as usize, 1) })
}

impl Map {
    /// The rows that are shown, one after the other; false when some are missing.
    /// (What a head asks for costs nothing here: the work ends with the file, a row
    /// too short to be one is left out, and only what is shown is made pixels.)
    fn rows(&self, data: &[u8], from: Rect, put: &mut dyn FnMut(usize, &[[u8; 4]])) -> Result<bool, Refused> {
        let (w, h) = size(self.bounds).unwrap_or((0, 0));
        let (left, top) = (from[1] - self.bounds[1], from[0] - self.bounds[0]);
        let (Some((fw, fh)), true) = (size(from), left >= 0 && top >= 0) else { return Err(said("a picture in it has no place")) };
        let (left, top) = (left as usize, top as usize);
        if left + fw > w || top + fh > h {
            return Err(said("a picture in it is smaller than what is shown of it"));
        }
        let mut at = self.at;
        let (mut row, mut px, mut whole) = (vec![0; self.line], filled::<[u8; 4]>(fw)?, true);
        for y in 0..top + fh {
            let packed = if matches!(self.packing, 1 | 2) { Some((self.line, 0)) } else { packed_row(data, at, self.line) };
            let from = packed.and_then(|(len, head)| data.get(at + head..at + head + len));
            let (Some((len, head)), Some(from)) = (packed, from) else { return Ok(false) };
            at += head + len;
            if y < top {
                continue;
            }
            // (Two bytes make 128 at the most, or three 256.)
            if len < self.line / 128 {
                whole = false;
                continue;
            }
            if matches!(self.packing, 1 | 2) {
                row.copy_from_slice(from);
            } else {
                whole &= if self.depth == 16 { by_twos(from, &mut row) } else { unpack(from, &mut row, self.line / 4 * self.samples, self.depth) };
            }
            self.pixels(&row, left, &mut px);
            put(y - top, &px);
        }
        Ok(whole)
    }

    /// The pixels of a row from the one numbered `left` on.
    fn pixels(&self, row: &[u8], left: usize, px: &mut [[u8; 4]]) {
        match (self.depth, self.packing) {
            (16, _) => px.iter_mut().zip(&row.as_chunks::<2>().0[left..]).for_each(|(px, b)| {
                let v = u16::from_be_bytes(*b);
                let five = |v: u16| ((v & 31) << 3 | (v & 31) >> 2) as u8;
                *px = [five(v >> 10), five(v >> 5), five(v), 255];
            }),
            (32, 1) => px.iter_mut().zip(&row.as_chunks::<4>().0[left..]).for_each(|(px, &[a, r, g, b])| *px = [r, g, b, if self.samples == 4 { a } else { 255 }]),
            (32, 2) => px.iter_mut().zip(&row.as_chunks::<3>().0[left..]).for_each(|(px, &[r, g, b])| *px = [r, g, b, 255]),
            // The planes of a row, one behind the other.
            (32, _) => {
                let (n, first) = (self.line / 4, self.samples - 3);
                for (x, px) in (left..).zip(px) {
                    let [r, g, b] = [0, 1, 2].map(|c| row[(first + c) * n + x]);
                    *px = [r, g, b, if first == 1 { row[x] } else { 255 }];
                }
            }
            _ => {
                let per = 8 / self.depth;
                for (x, px) in (left..).zip(px) {
                    let i = row[x / per] >> (8 - self.depth * (x % per + 1)) & (0xFFu16 >> (8 - self.depth)) as u8;
                    let [r, g, b] = self.colours.get(i as usize).copied().unwrap_or([0; 3]);
                    *px = [r, g, b, 255];
                }
            }
        }
    }
}

/// A packed row: of 32 bits `n` bytes are in it, else as many as the row has.
fn unpack(from: &[u8], row: &mut [u8], n: usize, depth: usize) -> bool {
    let n = if depth == 32 { n } else { row.len() };
    row[n..].fill(0);
    ByteRun { data: from, left: 0, value: None }.fill(&mut row[..n])
}

/// The same with two bytes in the place of each.
fn by_twos(mut from: &[u8], row: &mut [u8]) -> bool {
    let mut out = row.as_chunks_mut::<2>().0.iter_mut();
    loop {
        from = match *from {
            [128, ref rest @ ..] => rest,
            [n, a, b, ref rest @ ..] if n > 128 => {
                out.by_ref().take(257 - n as usize).for_each(|o| *o = [a, b]);
                rest
            }
            [n, ref rest @ ..] if n < 128 && rest.len() > n as usize * 2 + 1 => {
                let (run, rest) = rest.split_at((n as usize + 1) * 2);
                out.by_ref().zip(run.as_chunks::<2>().0).for_each(|(o, v)| *o = *v);
                rest
            }
            _ => break,
        };
    }
    let missing = out.len();
    out.for_each(|o| *o = [0; 2]);
    missing == 0
}

/// A picture that QuickTime packed, if it is a JPEG.
fn quicktime(data: &[u8], at: usize) -> Result<Part<'_>, Refused> {
    let long = |at: usize| be32(data, at).ok_or_else(cut);
    // (Version, where it goes, a mask and its place, the mode, the part shown, how good, a region.)
    let (across, down) = (long(at + 2 + 24)? as u32 as i32 >> 16, long(at + 2 + 28)? as u32 as i32 >> 16);
    let (matte, region) = (long(at + 38)?, long(at + 64)?);
    let from = rect(data, at + 52).ok_or_else(cut)?;
    let matte = if matte > 0 { matte + long(at + 68)? } else { 0 };
    let at = at + 68 + matte + region;
    let (len, kind) = (long(at)?, data.get(at + 4..at + 8));
    if kind != Some(b"jpeg") {
        return Err(said("a picture by QuickTime that is no JPEG"));
    }
    let file = data.get(at + len..).filter(|f| !f.is_empty()).ok_or_else(cut)?;
    let file = &file[..file.len().min(long(at + 44)?)];
    let (w, h) = size(from).ok_or_else(|| said("a picture in it has no pixels"))?;
    let to = [down, across, down + h as i32, across + w as i32];
    Ok(Part { from, to, held: Held::Jpeg(file) })
}

fn jpeg(file: &[u8], from: Rect, budget: Budget, put: &mut dyn FnMut(usize, &[[u8; 4]])) -> Result<bool, Refused> {
    let mut turbo = Turbo::new().map_err(said)?;
    let facts = turbo.header(file).map_err(said)?;
    let (w, h) = (facts.width as usize, facts.height as usize);
    if facts.precision != 8 || size(from) != Some((w, h)) {
        return Err(said("the JPEG in it is of another size than it says"));
    }
    // (A byte of it makes 512 pixels at the most, and that of one shade.)
    room(w, h, 7, budget, NAME, file.len(), w as u128 * h as u128 / 1024)?;
    let mut px = zeroed::<u8>(w * h * 3)?;
    let warned = turbo.decode8(file, &mut px, w * 3, Layout::Rgb).map_err(said)?;
    let mut row = filled::<[u8; 4]>(w)?;
    for (y, from) in px.chunks_exact(w * 3).enumerate() {
        row.iter_mut().zip(from.as_chunks::<3>().0).for_each(|(o, &[r, g, b])| *o = [r, g, b, 255]);
        put(y, &row);
    }
    Ok(warned.is_none())
}
