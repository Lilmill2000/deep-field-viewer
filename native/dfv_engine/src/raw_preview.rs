//! The largest embedded JPEG of a camera RAW that is a TIFF underneath
//! (CR2, NEF, ARW, DNG, PEF, ...), for the viewer's "preview first"
//! (PHASE3_DESIGN §12b; SPEED_PLAN §8 decision 3, pending confirmation).
//!
//! The IFDs looked at are IFD0, IFD0's SubIFDs (tag 0x14A) and IFD1, as the
//! design says; the IFDs after IFD1 are not (a CR2's IFD3 is the sensor data,
//! a lossless JPEG). In each IFD a JPEG is either
//! - `JPEGInterchangeFormat` / `JPEGInterchangeFormatLength` (0x201 / 0x202),
//!   whatever the compression tag says (NEF, ARW, the CR2's IFD1), or
//! - a single strip (0x111 / 0x117) of an IFD whose compression (0x103) is 6
//!   (old-style JPEG) or 7 (JPEG): the CR2's IFD0, DNG previews.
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
//! the preview in it, and says so in the RAW's EXIF (`colour::adobe_rgb`); a
//! DNG's preview has a tag of its own for that, and is in sRGB without it.

use std::path::Path;

use crate::colour::adobe_rgb;
use crate::error::Error;
use crate::jpeg::segments::read_header;
use crate::mapped::Mapped;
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
    /// Where it was found: 0 IFD0, 1 IFD1, 10 + k SubIFD k.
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
/// DNG's PreviewColorSpace: 1 grey, 2 sRGB, 3 Adobe RGB, 4 ProPhoto RGB; 0 unknown.
/// None is as good as sRGB: a converter's preview beside the camera's EXIF.
const PREVIEW_COLOR_SPACE: u16 = 0xC71A;
const DNG_VERSION: u16 = 0xC612;

/// The largest embedded JPEG of `path`, or None when it is not a TIFF-based
/// RAW with one. Errors only when the file can't be opened or read.
pub fn find(path: &Path, ram: u64) -> Result<Option<RawPreview>, Error> {
    let data = Mapped::open(path, ram, "camera RAW")?;
    Ok(find_in(&data))
}

/// `find` on the file's bytes.
pub fn find_in(data: &[u8]) -> Option<RawPreview> {
    let src: &dyn Source = &data;
    let lay = layout(src).ok()?;
    let ifd0 = first_ifd(src, lay).ok()?;
    let orientation = match ifd0.numbers(src, 0x112) {
        Ok(Numbers::Whole(v)) => v.first().copied().filter(|o| (1..=8).contains(o)).unwrap_or(1) as u8,
        _ => 1,
    };
    let unsaid = ifd0.has(DNG_VERSION).then_some(false);
    let mut best: Option<RawPreview> = None;
    let mut consider = |ifd: &Ifd, at: u8| {
        for (offset, len) in candidates(src, ifd) {
            if let Some((width, height)) = jpeg_size(data, offset, len) {
                let adobe_rgb = first_number(src, ifd, PREVIEW_COLOR_SPACE).map_or(unsaid, |v| (v[0] != 0).then_some(v[0] == 3));
                let c = RawPreview { offset, len, width, height, orientation, ifd: at, adobe_rgb };
                let key = |p: &RawPreview| (p.width as u64 * p.height as u64, p.len);
                if best.as_ref().is_none_or(|b| key(&c) > key(b)) {
                    best = Some(c);
                }
            }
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
    if let Some(next) = ifd0.next.filter(|&n| n != 0 && n != ifd0.offset) {
        if let Some(ifd1) = ifd_at(src, lay, next) {
            consider(&ifd1, 1);
        }
    }
    best.map(|p| RawPreview { adobe_rgb: p.adobe_rgb.or_else(|| adobe_rgb::said_in(src, &ifd0)), ..p })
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
