//! Which of Python's readers reads an `.apng` (P5-8 review), in imaging.py's
//! order: `formats.READERS["apng"]` is ("codec", "pillow"), imagecodecs'
//! `apng_decode(data, index=0)` and then Pillow; when both refuse,
//! imaging.py's later planners run, and of those libvips reads it as a PNG.
//! dfv_core decodes the picture for all three: what differs is which of
//! them takes the file, what each makes of its damage, and the facts each
//! gives (`png::plan_any_png`).
//!
//! The rules were found against the .venv's imagecodecs 2026.11.11 (libpng
//! with the APNG patch), Pillow 13.0.0 and libvips 8.18 on 2026-12-21, with
//! one fault at a time put into the APNG fixtures (every chunk's checksum,
//! cuts at a dozen places, the acTL, fcTL and fdAT fields, chunk names,
//! unknown chunks, the zlib stream's end and checksum); the cases are the
//! tests of `tests/rare.rs` and the fixtures `apng_*` of make.py.

use std::ops::Range;

use libz_rs_sys as z;

use crate::error::Error;
use crate::room;
use crate::tiff::strips::Inflater;

/// What Python makes of the file.
pub(crate) enum Reader {
    /// imagecodecs reads it. `drop`: the tRNS chunk libpng drops because its
    /// checksum does not match (the other chunks it drops do not change
    /// the pixels).
    Imagecodecs { drop: Option<Range<usize>> },
    /// imagecodecs refuses it and Pillow reads it. `drop`: a tRNS Pillow
    /// does not apply (any but a palette's or a 1-bit grey's); `icc`:
    /// Pillow's `icc_profile`; `turn`: its EXIF orientation.
    Pillow { drop: Option<Range<usize>>, icc: Option<Vec<u8>>, grey16: bool },
    /// Both refuse: libvips reads it. `cut`: the file ends inside the
    /// picture data, which libvips refuses when it reads the pixels
    /// ("vipspng: libpng read error").
    Libvips { cut: bool },
}

/// Whether a PNG, whatever it is called, holds more pictures than the one that
/// is read: `acTL` tells the frames, and that one is the first of them only
/// where an `fcTL` comes before it.
pub(crate) fn several(data: &[u8]) -> bool {
    let (frames, first) = told(data);
    frames > u32::from(first)
}

/// Whether the picture that is read is no part of the film that comes behind it.
pub(crate) fn still_apart(data: &[u8]) -> bool {
    let mut chunks = tags(data);
    // (`acTL` alone makes no film: some file has it and no frame.)
    let film = chunks.by_ref().take_while(|(tag, _)| tag != b"IDAT").any(|(tag, _)| tag == *b"fcTL");
    !film && chunks.any(|(tag, _)| tag == *b"fcTL")
}

/// How many frames `acTL` tells, and whether the picture that is read is the first.
fn told(data: &[u8]) -> (u32, bool) {
    let mut frames = 0;
    for (tag, at) in tags(data) {
        match &tag {
            b"acTL" => frames = be32(&data[at + 8..]),
            b"fcTL" => return (frames, true),
            b"IDAT" => break,
            _ => {}
        }
    }
    (frames, false)
}

/// What the chunks are called, and where each begins.
fn tags(data: &[u8]) -> impl Iterator<Item = ([u8; 4], usize)> + '_ {
    let mut next = 8usize;
    std::iter::from_fn(move || {
        let at = next;
        let head = data.get(at..).filter(|rest| rest.len() >= 12)?;
        next = at + 12 + be32(head) as usize;
        Some((head[4..8].try_into().unwrap(), at))
    })
}

struct Chunk {
    tag: [u8; 4],
    size: u64,
    /// The body as far as the file holds it.
    body: Range<usize>,
    /// Whether the checksum matches; None: the file ends inside the chunk.
    crc: Option<bool>,
}

impl Chunk {
    fn whole(&self) -> bool {
        self.crc.is_some()
    }
    fn critical(&self) -> bool {
        self.tag[0] & 0x20 == 0
    }
    fn range(&self) -> Range<usize> {
        self.body.start - 8..self.body.end + 4
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// A chunk's checksum.
pub fn crc32(tag: &[u8], body: &[u8]) -> u32 {
    let mut c: std::ffi::c_ulong = 0;
    for p in [tag, body] {
        for part in p.chunks(1 << 30) {
            // SAFETY: a live slice and its length (under 4 GB by `chunks`).
            c = unsafe { z::crc32(c, part.as_ptr(), part.len() as u32) };
        }
    }
    c as u32
}

/// The chunks up to IEND; `true` with them when the file ends inside a
/// chunk or its 8-byte head.
fn walk(data: &[u8]) -> (Vec<Chunk>, bool) {
    let mut out = Vec::new();
    let mut at = 8usize;
    loop {
        if at == data.len() {
            return (out, false);
        }
        let Some(head) = data.get(at..at + 8) else { return (out, true) };
        let size = be32(head) as u64;
        let tag = [head[4], head[5], head[6], head[7]];
        let start = at + 8;
        let end = start as u64 + size;
        if end + 4 > data.len() as u64 {
            out.push(Chunk { tag, size, body: start..(end.min(data.len() as u64) as usize), crc: None });
            return (out, true);
        }
        let end = end as usize;
        let ok = crc32(&tag, &data[start..end]) == be32(&data[end..end + 4]);
        out.push(Chunk { tag, size, body: start..end, crc: Some(ok) });
        if &tag == b"IEND" {
            return (out, false);
        }
        at = end + 4;
    }
}

/// The header facts both readers need.
struct Ihdr {
    width: u32,
    height: u32,
    depth: u8,
    colour: u8,
    interlace: u8,
}

impl Ihdr {
    /// The bytes of filtered rows the picture data must inflate to, and
    /// where each row (of each pass) begins.
    fn rows(&self) -> Vec<(u64, u64)> {
        let channels: u64 = match self.colour {
            0 | 3 => 1,
            2 => 3,
            4 => 2,
            _ => 4,
        };
        let bpp = channels * self.depth as u64;
        let (w, h) = (self.width as u64, self.height as u64);
        if self.interlace == 1 {
            [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]
                .iter()
                .map(|&(x0, y0, dx, dy)| {
                    let cols = (w + dx - 1 - x0) / dx;
                    let rows = (h + dy - 1 - y0) / dy;
                    if cols == 0 {
                        (0, 0)
                    } else {
                        (rows, (cols * bpp).div_ceil(8))
                    }
                })
                .collect()
        } else {
            vec![(h, (w * bpp).div_ceil(8))]
        }
    }
}

/// libpng's checks of IHDR (`png_check_IHDR`).
fn ihdr(data: &[u8], c: &Chunk) -> Option<Ihdr> {
    if &c.tag != b"IHDR" || c.size != 13 || !c.whole() {
        return None;
    }
    let b = &data[c.body.clone()];
    let h = Ihdr { width: be32(&b[0..4]), height: be32(&b[4..8]), depth: b[8], colour: b[9], interlace: b[12] };
    let depth_ok = match h.colour {
        0 => matches!(h.depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(h.depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(h.depth, 8 | 16),
        _ => false,
    };
    let size_ok = (1..=0x7fff_ffff).contains(&h.width) && (1..=0x7fff_ffff).contains(&h.height);
    (depth_ok && size_ok && b[10] == 0 && b[11] == 0 && h.interlace <= 1).then_some(h)
}

/// How the zlib stream of the picture data ends, read into the rows.
#[derive(PartialEq)]
enum Stream {
    /// Damaged, a filter over 4, or too short for the rows.
    Bad,
    /// Every row, and the stream ends (its Adler-32 right) after them.
    Ended,
    /// Every row, but the stream does not end where libpng looks for it.
    Rows,
}

/// Inflates `idat` (the picture data's pieces, in order) in 64 KiB steps,
/// checking the filter byte of every row. `exact`: stop when the rows are
/// whole (Pillow's decoder; zlib still checks the Adler-32 if it follows
/// at once), else read on to the stream's end (libpng's
/// `png_read_finish_IDAT`: more data than the rows is allowed).
fn stream(idat: &[&[u8]], h: &Ihdr, exact: bool) -> Stream {
    let rows = h.rows();
    let need: u128 = rows.iter().map(|&(r, b)| r as u128 * (1 + b as u128)).sum();
    let Ok(mut inf) = Inflater::with_bits(15) else { return Stream::Bad };
    let mut buf = vec![0u8; 64 << 10];
    let (mut piece, mut used) = (0usize, 0usize);
    let mut made: u128 = 0;
    // the next row start to check, as (pass, row in pass, offset)
    let (mut pass, mut row, mut next) = (0usize, 0u64, 0u64);
    let skip = |pass: &mut usize, row: &mut u64| {
        while *pass < rows.len() && *row >= rows[*pass].0 {
            *pass += 1;
            *row = 0;
        }
    };
    skip(&mut pass, &mut row);
    loop {
        let room = if exact { ((need - made) as usize).min(buf.len()) } else { buf.len() };
        if room == 0 && exact {
            // whole: zlib has checked the Adler-32 if the trailer came at once
            return Stream::Rows;
        }
        let Some(input) = idat.get(piece) else {
            return if made >= need { Stream::Rows } else { Stream::Bad };
        };
        let mut got = 0usize;
        let before = used;
        let r = inf.step(input, &mut used, &mut buf[..room], &mut got);
        // the filter bytes in what came out
        let (from, to) = (made, made + got as u128);
        while pass < rows.len() && (next as u128) < to {
            if next as u128 >= from && buf[(next as u128 - from) as usize] > 4 {
                return Stream::Bad;
            }
            next += 1 + rows[pass].1;
            row += 1;
            skip(&mut pass, &mut row);
        }
        made = to;
        match r {
            z::Z_STREAM_END => return if made >= need { Stream::Ended } else { Stream::Bad },
            z::Z_OK | z::Z_BUF_ERROR => {}
            _ => return Stream::Bad, // damaged, or an Adler-32 that does not match
        }
        if used == input.len() {
            piece += 1;
            used = 0;
        } else if used == before && got == 0 {
            return if made >= need { Stream::Rows } else { Stream::Bad };
        }
    }
}

fn libpng_name(t: &[u8; 4]) -> bool {
    t.iter().all(|c| c.is_ascii_alphabetic())
}

fn pillow_name(t: &[u8; 4]) -> bool {
    t.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}

/// imagecodecs' `apng_decode(index=0)`: libpng with the APNG patch. Some:
/// it reads the file (with the tRNS it drops); None: it refuses.
fn libpng(data: &[u8], chunks: &[Chunk], h: &Ihdr) -> Option<Option<Range<usize>>> {
    if chunks[0].crc != Some(true) {
        return None; // "IHDR: CRC error"
    }
    let (mut frames, mut actl, mut seq, mut fctl, mut plte) = (1u32, false, 0u32, false, false);
    let mut drop = None;
    let mut i = 1;
    while i < chunks.len() && &chunks[i].tag != b"IDAT" {
        let c = &chunks[i];
        let b = &data[c.body.clone()];
        if !libpng_name(&c.tag) || c.size > 0x7fff_ffff || !c.whole() {
            return None;
        }
        let crc = c.crc == Some(true);
        match &c.tag {
            b"IHDR" | b"IEND" => return None,
            b"PLTE" => {
                if !crc || (h.colour == 3 && (c.size > 768 || c.size % 3 != 0)) {
                    return None;
                }
                plte = true;
            }
            // acTL, fcTL and fdAT: their checksums are not looked at
            b"acTL" => {
                if !actl && c.size == 8 {
                    let (n, plays) = (be32(&b[0..4]), be32(&b[4..8]));
                    if n > 0x7fff_ffff || plays > 0x7fff_ffff {
                        return None;
                    }
                    if n > 0 {
                        (frames, actl) = (n, true);
                    }
                }
            }
            b"fcTL" | b"fdAT" => {
                if c.size < 4 || be32(b) != seq {
                    return None; // "Out-of-order sequence number in fcTL or fdAT"
                }
                seq += 1;
                if &c.tag == b"fcTL" && !fctl && c.size == 26 {
                    let v: Vec<u32> = (0..4).map(|k| be32(&b[4 + 4 * k..])).collect();
                    if v.iter().any(|&x| x > 0x7fff_ffff) {
                        return None;
                    }
                    if v[2] == 0 && v[3] == 0 && v[0] == h.width && v[1] == h.height {
                        if b[24] > 2 || b[25] > 1 {
                            return None; // "Invalid dispose_op / blend_op in fcTL"
                        }
                        fctl = true;
                    }
                }
            }
            _ if c.critical() => return None, // a CRC error, or "unhandled critical chunk"
            b"tRNS" if !crc => drop = Some(c.range()),
            _ => {}
        }
        i += 1;
    }
    if i == chunks.len() || (h.colour == 3 && !plte) {
        return None;
    }
    let mut idat = Vec::new();
    while i < chunks.len() && &chunks[i].tag == b"IDAT" {
        if chunks[i].crc != Some(true) {
            return None;
        }
        idat.push(&data[chunks[i].body.clone()]);
        i += 1;
    }
    if stream(&idat, h, false) != Stream::Ended {
        return None; // damaged, "Not enough image data", or no stream end
    }
    if frames == 1 {
        // The default picture is the last frame: imagecodecs reads on to IEND.
        for c in &chunks[i..] {
            if !libpng_name(&c.tag) || c.size > 0x7fff_ffff || !c.whole() {
                return None;
            }
            if &c.tag == b"IEND" {
                return Some(drop);
            }
            if c.critical() && c.crc != Some(true) {
                return None;
            }
        }
        return None; // no IEND: "input stream too small"
    }
    Some(drop)
}

/// Pillow 13's PNG reader (`PngImagePlugin`). Some: it reads the file.
fn pillow(data: &[u8], chunks: &[Chunk], h: &Ihdr) -> Option<Reader> {
    if chunks[0].crc != Some(true) {
        return None;
    }
    let mut drop = None;
    let mut icc = None;
    let (mut seq, mut frames, mut bbox) = (None::<u32>, None::<u32>, None::<[u32; 4]>);
    let mut i = 1;
    while i < chunks.len() && &chunks[i].tag != b"IDAT" {
        let c = &chunks[i];
        let b = &data[c.body.clone()];
        if !pillow_name(&c.tag) || c.crc != Some(true) {
            return None; // "broken PNG file", a checksum, or "Truncated File Read"
        }
        match &c.tag {
            b"tRNS" => match h.colour {
                3 => {}
                0 | 2 => {
                    if b.len() < if h.colour == 0 { 2 } else { 6 } {
                        return None;
                    }
                    if !(h.colour == 0 && h.depth == 1) {
                        drop = Some(c.range());
                    }
                }
                _ => {}
            },
            b"iCCP" => {
                let nul = b.iter().position(|&v| v == 0).map_or(-1, |p| p as isize);
                let method = *b.get((nul + 1) as usize)?;
                if method != 0 {
                    return None; // "Unknown compression method in iCCP chunk"
                }
                icc = match inflate_capped(&b[(nul + 2) as usize..], 1 << 20) {
                    Inflated::Whole(p) => Some(p),
                    Inflated::Broken => None,
                    Inflated::TooLarge => return None,
                };
            }
            b"acTL" => {
                if c.size < 8 {
                    return None; // "APNG contains truncated acTL chunk"
                }
                let n = be32(b);
                frames = if frames.is_some() || n == 0 || n > 0x8000_0000 { None } else { Some(n) };
            }
            b"fcTL" => {
                if c.size < 26 {
                    return None; // "APNG contains truncated fcTL chunk"
                }
                let s = be32(b);
                if seq.map_or(s != 0, |p| p.wrapping_add(1) != s) {
                    return None; // "APNG contains frame sequence errors"
                }
                seq = Some(s);
                let v: Vec<u64> = (0..4).map(|k| be32(&b[4 + 4 * k..]) as u64).collect();
                if v[2] + v[0] > h.width as u64 || v[3] + v[1] > h.height as u64 {
                    return None; // "APNG contains invalid frames"
                }
                bbox = Some([v[2] as u32, v[3] as u32, v[0] as u32, v[1] as u32]);
            }
            // Pillow would begin the picture at an fdAT: not looked into.
            b"fdAT" => return None,
            _ => {}
        }
        i += 1;
    }
    if i == chunks.len() {
        return None;
    }
    if let Some([x, y, w, hh]) = bbox {
        // The picture is read into the frame's box: only the whole one is looked into.
        if (x, y, w, hh) != (0, 0, h.width, h.height) {
            return None;
        }
    }
    let mut idat = Vec::new();
    while i < chunks.len() && &chunks[i].tag == b"IDAT" {
        idat.push(&data[chunks[i].body.clone()]);
        i += 1;
    }
    if stream(&idat, h, true) == Stream::Bad {
        return None; // "broken data stream", "image file is truncated"
    }
    // After the picture (`load_end`): to IEND, or the next frame's fcTL; a
    // chunk cut inside its body is "Truncated File Read".
    let animated = frames.is_some_and(|n| n > 1);
    for c in &chunks[i..] {
        if &c.tag == b"IEND" || (&c.tag == b"fcTL" && animated) || !pillow_name(&c.tag) {
            break;
        }
        if ((c.body.end - c.body.start) as u64) < c.size {
            return None;
        }
    }
    Some(Reader::Pillow { drop, icc, grey16: h.colour == 0 && h.depth == 16 })
}

enum Inflated {
    Whole(Vec<u8>),
    Broken,
    TooLarge,
}

/// Pillow's `_safe_zlib_decompress`: a zlib stream, at most `cap` bytes
/// out (more is a ValueError); a damaged one is `zlib.error` (no profile).
fn inflate_capped(data: &[u8], cap: usize) -> Inflated {
    let Ok(mut inf) = Inflater::with_bits(15) else { return Inflated::Broken };
    let Some(mut out) = room::or_left_out(room::filled::<u8>(cap + 1)) else { return Inflated::Broken };
    let (mut used, mut made) = (0usize, 0usize);
    loop {
        let before = (used, made);
        let r = inf.step(data, &mut used, &mut out, &mut made);
        if made > cap {
            return Inflated::TooLarge;
        }
        match r {
            z::Z_STREAM_END => break,
            z::Z_OK | z::Z_BUF_ERROR if (used, made) != before => {}
            z::Z_OK | z::Z_BUF_ERROR => break, // the stream stops short: what came out
            _ => return Inflated::Broken,
        }
    }
    out.truncate(made);
    Inflated::Whole(out)
}

/// Which reader reads `data` (an `.apng`'s bytes).
pub(crate) fn reader(data: &[u8]) -> Reader {
    let (chunks, _) = walk(data);
    let Some(h) = chunks.first().and_then(|c| ihdr(data, c)) else {
        return Reader::Libvips { cut: false };
    };
    if let Some(drop) = libpng(data, &chunks, &h) {
        return Reader::Imagecodecs { drop };
    }
    if let Some(r) = pillow(data, &chunks, &h) {
        return r;
    }
    // The file ends inside the picture data: no other chunk after the
    // first IDAT, and the last IDAT cut, or the data short of the rows.
    let cut = match chunks.iter().position(|c| &c.tag == b"IDAT") {
        Some(first) if chunks[first..].iter().all(|c| &c.tag == b"IDAT") => {
            let idat: Vec<&[u8]> = chunks[first..].iter().map(|c| &data[c.body.clone()]).collect();
            chunks.last().is_some_and(|c| !c.whole()) || stream(&idat, &h, true) == Stream::Bad
        }
        _ => false,
    };
    Reader::Libvips { cut }
}

/// `data` without `drop`.
pub(crate) fn without(data: &[u8], drop: &Range<usize>) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    room::more(&mut out, data.len() - drop.len())?;
    out.extend_from_slice(&data[..drop.start]);
    out.extend_from_slice(&data[drop.end..]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(tag: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = (body.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(tag);
        v.extend_from_slice(body);
        v.extend_from_slice(&crc32(tag, body).to_be_bytes());
        v
    }

    fn zlib(raw: &[u8]) -> Vec<u8> {
        // a stored (uncompressed) zlib stream
        let mut v = vec![0x78, 0x01];
        let n = raw.len() as u16;
        v.push(1);
        v.extend_from_slice(&n.to_le_bytes());
        v.extend_from_slice(&(!n).to_le_bytes());
        v.extend_from_slice(raw);
        let (mut a, mut b) = (1u32, 0u32);
        for &x in raw {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        v.extend_from_slice(&((b << 16) | a).to_be_bytes());
        v
    }

    /// A 2x2 8-bit grey APNG of `frames` frames (only the default picture
    /// held), with `extra` chunks before the IDAT.
    fn apng(frames: u32, extra: &[Vec<u8>], idat: &[u8]) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend(chunk(b"IHDR", &[0, 0, 0, 2, 0, 0, 0, 2, 8, 0, 0, 0, 0]));
        v.extend(chunk(b"acTL", &[0, 0, 0, frames as u8, 0, 0, 0, 0]));
        for e in extra {
            v.extend_from_slice(e);
        }
        v.extend(chunk(b"IDAT", idat));
        v.extend(chunk(b"IEND", b""));
        v
    }

    const ROWS: [u8; 6] = [0, 10, 20, 0, 30, 40];

    #[test]
    fn one_picture_or_several() {
        let first = chunk(b"fcTL", &[0; 26]);
        for (frames, extra, more) in [(0, vec![], false), (1, vec![first.clone()], false), (2, vec![first], true), (1, vec![], true)] {
            let file = apng(frames, &extra, &zlib(&ROWS));
            assert_eq!(several(&file), more, "{frames}");
            // (Cut short, or with a length that leads far out of it.)
            (0..file.len()).for_each(|n| _ = several(&file[..n]));
            assert!(!several(&[&file[..8], &[0xFF; 20]].concat()));
        }
    }

    #[test]
    fn a_sound_apng_is_imagecodecs() {
        assert!(matches!(reader(&apng(2, &[], &zlib(&ROWS))), Reader::Imagecodecs { drop: None }));
    }

    #[test]
    fn a_bad_idat_checksum_is_pillows() {
        let mut f = apng(2, &[], &zlib(&ROWS));
        let at = f.len() - 12 - 1;
        f[at] ^= 1;
        assert!(matches!(reader(&f), Reader::Pillow { drop: None, .. }));
    }

    #[test]
    fn a_grey_trns_with_a_bad_checksum_is_dropped() {
        let mut t = chunk(b"tRNS", &[0, 10]);
        let n = t.len();
        t[n - 1] ^= 1;
        let f = apng(2, &[t], &zlib(&ROWS));
        let Reader::Imagecodecs { drop: Some(r) } = reader(&f) else { panic!("not imagecodecs with a drop") };
        assert_eq!(&f[r.start + 4..r.start + 8], b"tRNS");
    }

    #[test]
    fn a_bad_filter_or_a_short_stream_is_nobodys() {
        assert!(matches!(reader(&apng(2, &[], &zlib(&[0, 1, 2, 7, 3, 4]))), Reader::Libvips { cut: false }));
        assert!(matches!(reader(&apng(2, &[], &zlib(&ROWS[..4]))), Reader::Libvips { cut: false }));
    }

    #[test]
    fn a_cut_in_the_picture_data_is_libvips_cut() {
        let f = apng(2, &[], &zlib(&ROWS));
        let idat_end = f.len() - 12 - 4;
        assert!(matches!(reader(&f[..idat_end - 6]), Reader::Libvips { cut: true }));
        // The checksum alone missing: Pillow has the rows.
        assert!(matches!(reader(&f[..idat_end + 2]), Reader::Pillow { .. }));
        // After the IDAT: imagecodecs stops at frame 0 of two, but reads on for one.
        assert!(matches!(reader(&f[..idat_end + 4]), Reader::Imagecodecs { .. }));
        let one = apng(1, &[], &zlib(&ROWS));
        assert!(matches!(reader(&one[..idat_end + 4]), Reader::Pillow { .. }));
    }

    #[test]
    fn frame_control_faults() {
        let fctl = |seq: u32, w: u32, dispose: u8| {
            let mut b = seq.to_be_bytes().to_vec();
            for v in [w, 2, 0, 0] {
                b.extend_from_slice(&v.to_be_bytes());
            }
            b.extend_from_slice(&[0, 1, 0, 10, dispose, 0]);
            chunk(b"fcTL", &b)
        };
        assert!(matches!(reader(&apng(2, &[fctl(0, 2, 0)], &zlib(&ROWS))), Reader::Imagecodecs { .. }));
        // A wrong sequence number: both refuse.
        assert!(matches!(reader(&apng(2, &[fctl(3, 2, 0)], &zlib(&ROWS))), Reader::Libvips { .. }));
        // A bad dispose_op: libpng refuses, Pillow does not look.
        assert!(matches!(reader(&apng(2, &[fctl(0, 2, 7)], &zlib(&ROWS))), Reader::Pillow { .. }));
        // A frame size other than the picture's: libpng ignores the fcTL.
        assert!(matches!(reader(&apng(2, &[fctl(0, 1, 7)], &zlib(&ROWS))), Reader::Imagecodecs { .. }));
    }

    #[test]
    fn chunk_names() {
        let odd = chunk(b"t1Xt", b"ab");
        assert!(matches!(reader(&apng(2, &[odd], &zlib(&ROWS))), Reader::Pillow { .. }));
        let crit = chunk(b"XYZw", b"ab");
        assert!(matches!(reader(&apng(2, &[crit], &zlib(&ROWS))), Reader::Pillow { .. }));
        let anc = chunk(b"xYZw", b"ab");
        assert!(matches!(reader(&apng(2, &[anc], &zlib(&ROWS))), Reader::Imagecodecs { drop: None }));
    }
}
