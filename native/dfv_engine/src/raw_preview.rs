//! The largest embedded JPEG of a camera RAW, for the viewer's "preview first"
//! (PHASE3_DESIGN §12b; SPEED_PLAN §8 decision 3, pending confirmation).
//!
//! Of a RAW that is a TIFF underneath (CR2, NEF, ARW, DNG, PEF, ...) the IFDs looked
//! at are IFD0, IFD0's SubIFDs (tag 0x14A), IFD1 and the next three, where Pentax and
//! Sony's newer cameras have the JPEG of full size (a CR2's IFD3 is the sensor data, a
//! lossless JPEG). In each IFD a JPEG is either
//! - `JPEGInterchangeFormat` / `JPEGInterchangeFormatLength` (0x201 / 0x202),
//!   whatever the compression tag says (NEF, ARW, the CR2's IFD1), or
//! - a single strip (0x111 / 0x117) of an IFD whose compression (0x103) is 6
//!   (old-style JPEG) or 7 (JPEG): the CR2's IFD0, DNG previews.
//!
//! Four makers keep theirs elsewhere (P6-F10b): Canon's CR3 in a track of its own and
//! in a `PRVW` box, Fujifilm's RAF where its header says, Panasonic's RW2 in two tags
//! of its first directory, Olympus' ORF where the maker's note says. Where that gives
//! none, or a thumbnail only, flashraw is asked, too ([`find`]).
//!
//! A candidate counts only when its bytes lie inside the file and its header,
//! walked by the JPEG planner's walker (`jpeg::segments::read_header`), is a
//! frame the engine's JPEG readers take: SOF0, SOF1 or SOF2, 8-bit samples,
//! one or three components, a width and a height. So a lossless sensor JPEG
//! (SOF3, 12 or 14 bits) is never taken for a preview. The largest in pixels
//! wins; on a tie, the longer; then the first found.
//!
//! Orientation is IFD0's tag 0x112 (values outside 1..8 count as 1). The
//! JPEG's own EXIF turn, if it names one, goes before it (`RawPreview::turn`,
//! `Store::open_preview`). So with its colours: a camera set to Adobe RGB makes
//! the preview in it, and says so in the RAW's EXIF (`colour::adobe_rgb`), or, Canon's
//! and Olympus', in the maker's note alone; a DNG's preview has a tag of its own for
//! that, and is in sRGB without it.

use std::path::Path;

use crate::colour::adobe_rgb;
use crate::error::Error;
use crate::jpeg::segments::read_header;
use crate::mapped::{Mapped, Reading};
use crate::meta::{boxes, UUID_CANON};
use crate::tiff::ifd::{first_ifd, layout, Ifd, Layout, Numbers, Source};

/// An embedded JPEG found in a camera RAW.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawPreview {
    /// Where the JPEG's bytes lie in the file.
    pub offset: u64,
    pub len: u64,
    /// Its frame's size, as stored.
    pub width: u32,
    pub height: u32,
    /// IFD0's Orientation (1..8).
    pub orientation: u8,
    /// Where it was found: k IFDk (to 4), 10 + k SubIFD k; 255 elsewhere.
    pub ifd: u8,
    /// Whether the RAW says that it is in Adobe RGB. None: it doesn't say.
    pub adobe_rgb: Option<bool>,
}

impl RawPreview {
    /// The turn that brings the preview upright. `own`: the orientation its
    /// own EXIF names; without one it lies as the sensor data does (Pixel 7
    /// Pro) and turns with it, unless a picture to be stood on end stands
    /// already.
    pub fn turn(&self, own: Option<u8>) -> u8 {
        match own {
            Some(t) => t,
            None if self.orientation >= 5 && self.height > self.width => 1,
            None => self.orientation,
        }
    }
}

/// At most this many SubIFDs are looked at.
const MAX_SUBIFDS: usize = 16;
/// The last of the IFDs in line that is looked at.
const LAST_IFD: u8 = 4;
/// DNG's PreviewColorSpace: 1 grey, 2 sRGB, 3 Adobe RGB, 4 ProPhoto RGB; 0 unknown.
/// None is as good as sRGB: a converter's preview beside the camera's EXIF.
const PREVIEW_COLOR_SPACE: u16 = 0xC71A;
const DNG_VERSION: u16 = 0xC612;

/// The largest embedded JPEG of `path`, or None when it has none.
/// Errors only when the file can't be opened or read.
/// (One found in a file whose drive went away meanwhile may not be the largest: an
/// error too.)
pub fn find(path: &Path, ram: u64) -> Result<Option<RawPreview>, Error> {
    Reading::default().run(|| largest(path, ram))
}

fn largest(path: &Path, ram: u64) -> Result<Option<RawPreview>, Error> {
    let data = Mapped::open(path, ram, "camera RAW")?;
    let found = find_in(&data);
    if found.as_ref().is_some_and(crate::raw::worth_showing) {
        return Ok(found);
    }
    // (None, or a thumbnail: the large one may be where only flashraw looks.)
    let listed = crate::raw::preview_listed(&data)?.filter(|p| jpeg_size(&data, p.offset, p.len).is_some());
    // (Of two alike the last, which knows more of its colours.)
    Ok(listed.into_iter().chain(found).max_by_key(|p| p.width as u64 * p.height as u64))
}

/// `find` on the file's bytes, as far as this file knows where a JPEG may be.
pub fn find_in(data: &[u8]) -> Option<RawPreview> {
    match data.get(..4)? {
        b"FUJI" => fujifilm(data),
        b"IIU\0" => panasonic(data),
        b"IIRO" | b"IIRS" | b"MMOR" => olympus(data),
        _ if data.get(4..12) == Some(b"ftypcrx ") => canon_cr3(data),
        _ => in_tiff(data),
    }
}

/// The largest of the JPEGs seen.
#[derive(Default)]
struct Best(Option<RawPreview>);

impl Best {
    /// Whether there is a JPEG at `offset` is looked up here.
    fn see(&mut self, data: &[u8], (offset, len): (u64, u64), orientation: u8, ifd: u8, adobe_rgb: Option<bool>) {
        let Some((width, height)) = jpeg_size(data, offset, len) else { return };
        let c = RawPreview { offset, len, width, height, orientation, ifd, adobe_rgb };
        let key = |p: &RawPreview| (p.width as u64 * p.height as u64, p.len);
        if self.0.as_ref().is_none_or(|b| key(&c) > key(b)) {
            self.0 = Some(c);
        }
    }

    /// With what the RAW says of its colours, where nothing nearer said it.
    fn or_said(self, adobe_rgb: impl FnOnce() -> Option<bool>) -> Option<RawPreview> {
        self.0.map(|p| RawPreview { adobe_rgb: p.adobe_rgb.or_else(adobe_rgb), ..p })
    }
}

fn orientation(src: &dyn Source, ifd0: &Ifd) -> u8 {
    first_number(src, ifd0, 0x112).map(|v| v[0]).filter(|o| (1..=8).contains(o)).unwrap_or(1) as u8
}

fn in_tiff(data: &[u8]) -> Option<RawPreview> {
    let src: &dyn Source = &data;
    let lay = layout(src).ok()?;
    let ifd0 = first_ifd(src, lay).ok()?;
    let orientation = orientation(src, &ifd0);
    let unsaid = ifd0.has(DNG_VERSION).then_some(false);
    let mut best = Best::default();
    let mut consider = |ifd: &Ifd, at: u8| {
        for place in candidates(src, ifd) {
            let adobe_rgb = first_number(src, ifd, PREVIEW_COLOR_SPACE).map_or(unsaid, |v| (v[0] != 0).then_some(v[0] == 3));
            best.see(data, place, orientation, at, adobe_rgb);
        }
    };
    consider(&ifd0, 0);
    if let Ok(Numbers::Whole(subs)) = ifd0.numbers(src, 0x14A) {
        for (k, &off) in subs.iter().take(MAX_SUBIFDS).enumerate() {
            if let Some(sub) = ifd_at(src, lay, off) {
                consider(&sub, 10 + k as u8);
            }
        }
    }
    let mut seen = vec![ifd0.offset];
    let mut next = ifd0.next;
    for k in 1..=LAST_IFD {
        let Some(ifd) = next.filter(|n| *n != 0 && !seen.contains(n)).and_then(|at| ifd_at(src, lay, at)) else { break };
        consider(&ifd, k);
        seen.push(ifd.offset);
        next = ifd.next;
    }
    best.or_said(|| adobe_rgb::said_in(src, &ifd0))
}

/// `RawPreview::ifd` of a JPEG that no TIFF's directory names.
const ELSEWHERE: u8 = u8::MAX;

fn be32(data: &[u8], at: usize) -> Option<u64> {
    Some(u32::from_be_bytes(data.get(at..at.checked_add(4)?)?.try_into().ok()?).into())
}

/// The first directory of a file built like a TIFF but for its magic number, or of
/// a block of EXIF.
fn directory(data: &[u8]) -> Option<Ifd> {
    let little = data.starts_with(b"II");
    let at: [u8; 4] = data.get(4..8)?.try_into().ok()?;
    let first = if little { u32::from_le_bytes(at) } else { u32::from_be_bytes(at) };
    first_ifd(&data, Layout { little, big: false, first: first.into() }).ok()
}

/// Fujifilm: the header says where the camera's JPEG is, which has all of its EXIF.
fn fujifilm(data: &[u8]) -> Option<RawPreview> {
    let mut best = Best::default();
    best.see(data, (be32(data, 84)?, be32(data, 88)?), 1, ELSEWHERE, None);
    best.0
}

/// Panasonic: a small JPEG with the camera's EXIF, and since about 2020 one of the
/// full size without it.
fn panasonic(data: &[u8]) -> Option<RawPreview> {
    const JPG_FROM_RAW: [u16; 2] = [0x2E, 0x127];
    let ifd0 = directory(data)?;
    let orientation = orientation(&data, &ifd0);
    let mut best = Best::default();
    for place in JPG_FROM_RAW.iter().filter_map(|&tag| ifd0.place(tag)) {
        best.see(data, place, orientation, ELSEWHERE, None);
    }
    best.or_said(|| {
        adobe_rgb::said_in(&data, &ifd0).or_else(|| {
            let (at, len) = ifd0.place(JPG_FROM_RAW[0])?;
            let facts = read_header(data.get(at as usize..at.checked_add(len)? as usize)?).ok()?.facts;
            facts.colours_given.then(|| facts.icc.is_some_and(|p| p == adobe_rgb::PROFILE))
        })
    })
}

/// Olympus and OM System: the camera's settings in the maker's note, whose offsets
/// count from the note's start. (Older notes have other forms: flashraw knows them.)
fn olympus(data: &[u8]) -> Option<RawPreview> {
    const EXIF: u16 = 0x8769;
    const MAKER_NOTE: u16 = 0x927C;
    const SETTINGS: u16 = 0x2020;
    const COLOR_SPACE: u16 = 0x507; // 0 sRGB, 1 Adobe RGB, 2 ProPhoto RGB
    let ifd0 = directory(data)?;
    let exif = ifd_at(&data, ifd0.layout, first_number(&data, &ifd0, EXIF)?[0])?;
    let (at, _) = exif.place(MAKER_NOTE)?;
    let note = data.get(at as usize..)?;
    let head = [&b"OLYMPUS\0"[..], b"OM SYSTEM\0\0\0"].into_iter().find(|h| note.starts_with(h))?.len();
    let little = note.get(head..head + 2)? == b"II";
    let main = ifd_at(&note, Layout { little, big: false, first: 0 }, head as u64 + 4)?;
    let settings = ifd_at(&note, main.layout, first_number(&note, &main, SETTINGS)?[0])?;
    let of = |tag| Some(first_number(&note, &settings, tag)?[0]);
    let mut best = Best::default();
    best.see(data, (at + of(0x101)?, of(0x102)?), orientation(&data, &ifd0), ELSEWHERE, None);
    best.or_said(|| of(COLOR_SPACE).map(|v| v == 1).or_else(|| adobe_rgb::said_in(&data, &ifd0)))
}

/// Canon's CR3: a track of its own with the JPEG of full size, and a smaller one in a
/// box. (A camera set to HDR has HEVC in both places: no preview for this program.)
fn canon_cr3(data: &[u8]) -> Option<RawPreview> {
    const UUID_PREVIEW: &[u8] = b"\xEA\xF4\x2B\x5E\x1C\x98\x4B\x88\xB9\xFB\xB7\xDC\x40\x6E\x4D\x16";
    const COLOR_SPACE: u16 = 0xB4; // 1 sRGB, 2 Adobe RGB
    fn inside<'d>(data: &'d [u8], kind: &[u8; 4]) -> Option<&'d [u8]> {
        boxes(data).find(|b| b.0 == *kind).map(|b| b.1)
    }
    let uuid = |data, id: &[u8]| boxes(data).find_map(|(kind, body)| (kind == *b"uuid").then_some(body)?.strip_prefix(id));
    let moov = inside(data, b"moov")?;
    let part = |name| inside(uuid(moov, UUID_CANON)?, name);
    let main = part(b"CMT1").and_then(|block| Some(orientation(&block, &directory(block)?))).unwrap_or(1);
    let mut best = Best::default();
    for (_, track) in boxes(moov).filter(|b| b.0 == *b"trak") {
        let place = || {
            let table = [b"mdia", b"minf", b"stbl"].into_iter().try_fold(track, inside)?;
            // (The entry's own fields come before the box that says what it is.)
            inside(inside(inside(table, b"stsd")?.get(8..)?, b"CRAW")?.get(82..)?, b"JPEG")?;
            let sizes = inside(table, b"stsz")?;
            let len = be32(sizes, 4).filter(|&n| n > 0).or_else(|| be32(sizes, 12))?;
            let at = match inside(table, b"co64") {
                Some(at) => be32(at, 8)? << 32 | be32(at, 12)?,
                None => be32(inside(table, b"stco")?, 8)?,
            };
            Some((at, len))
        };
        if let Some(place) = place() {
            best.see(data, place, main, ELSEWHERE, None);
        }
    }
    if let Some(jpeg) = uuid(data, UUID_PREVIEW).and_then(|body| inside(body.get(8..)?, b"PRVW")?.get(16..)) {
        let at = jpeg.as_ptr() as usize - data.as_ptr() as usize;
        best.see(data, (at as u64, jpeg.len() as u64), main, ELSEWHERE, None);
    }
    best.or_said(|| {
        let note = part(b"CMT3").and_then(|block| Some(first_number(&block, &directory(block)?, COLOR_SPACE)?[0]));
        match note {
            Some(2) => Some(true),
            _ => part(b"CMT2").and_then(|block| adobe_rgb::said(block, directory(block)?.offset as u32)),
        }
    })
}

fn ifd_at(src: &dyn Source, lay: Layout, offset: u64) -> Option<Ifd> {
    if offset < 8 || offset >= src.size() {
        return None;
    }
    first_ifd(src, Layout { first: offset, ..lay }).ok()
}

fn first_number(src: &dyn Source, ifd: &Ifd, tag: u16) -> Option<Vec<u64>> {
    match ifd.numbers(src, tag) {
        Ok(Numbers::Whole(v)) if !v.is_empty() => Some(v),
        _ => None,
    }
}

/// The (offset, length) pairs of the JPEGs an IFD may hold.
fn candidates(src: &dyn Source, ifd: &Ifd) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    if let (Some(o), Some(l)) = (first_number(src, ifd, 0x201), first_number(src, ifd, 0x202)) {
        out.push((o[0], l[0]));
    }
    let compression = first_number(src, ifd, 0x103).map(|v| v[0]);
    if matches!(compression, Some(6 | 7)) {
        if let (Some(o), Some(l)) = (first_number(src, ifd, 0x111), first_number(src, ifd, 0x117)) {
            if o.len() == 1 && l.len() == 1 {
                out.push((o[0], l[0]));
            }
        }
    }
    out
}

/// The stored size of the JPEG at `offset..offset + len` when the engine's
/// JPEG readers take its frame, else None.
fn jpeg_size(data: &[u8], offset: u64, len: u64) -> Option<(u32, u32)> {
    let end = offset.checked_add(len)?;
    if len < 4 || end > data.len() as u64 {
        return None;
    }
    let bytes = &data[offset as usize..end as usize];
    let head = read_header(bytes).ok()?;
    let f = head.frame.as_ref()?;
    let ok = matches!(f.sof, 0xC0..=0xC2) && f.precision == 8 && matches!(f.bands, 1 | 3) && f.width > 0 && f.height > 0;
    ok.then_some((f.width, f.height))
}
