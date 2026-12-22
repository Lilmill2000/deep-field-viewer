//! The blocks as each target of PHASE6_DESIGN 6.2 wants them. Every function
//! takes them as [`Meta::for_saving`](super::Meta::for_saving) gave them, the
//! EXIF one with the resolution put in ([`exif::for_writer`]), and a block that
//! doesn't fit the target, or finds no memory, is left out.
//!
//! IPTC has a place in JPEG, PNG (by a custom of ImageMagick's), TIFF and PSD;
//! WebP, AVIF, HEIC and JPEG XL have none for it. What it says is in XMP too
//! where a program wrote both.

use libz_rs_sys as z;

use super::exif::TiffTag;
use super::holders::{PHOTOSHOP, PNG_XMP, XMP_EXTENSION, XMP_SEGMENT};
use super::{copy, exif, iptc, put, xmp, Meta};

/// The most bytes a JPEG's segment holds after its length.
const SEGMENT: usize = 65_533;
/// How much of a long XMP packet's rest goes into each segment.
const PART: usize = 65_400;

/// A JPEG's segments, markers and lengths included, to stand behind SOI (and
/// JFIF's APP0, if there is one) and before the profile: APP1 with EXIF, made
/// to fit ([`exif::within`]); APP1 with XMP, and where it is longer than a
/// segment its rest in as many more as it takes; APP13 with IPTC as Photoshop's
/// image resource, in several where it is long.
pub fn jpeg(meta: &Meta) -> Vec<u8> {
    let mut out = Vec::new();
    let mut add = |parts: Option<Vec<u8>>| parts.and_then(|p| put(&mut out, &p)).unwrap_or(());
    add(meta.exif.as_deref().and_then(|b| segment(0xE1, &[b"Exif\0\0", &exif::within(b, SEGMENT - 6)?])));
    add(meta.xmp.as_deref().and_then(jpeg_xmp));
    add(meta.iptc.as_deref().and_then(|b| {
        let mut all = Vec::new();
        for part in iptc::resource(b)?.chunks(SEGMENT - PHOTOSHOP.len()) {
            put(&mut all, &segment(0xED, &[PHOTOSHOP, part])?)?;
        }
        Some(all)
    }));
    out
}

fn jpeg_xmp(packet: &[u8]) -> Option<Vec<u8>> {
    let (main, rest) = xmp::split(packet, SEGMENT - XMP_SEGMENT.len())?;
    let mut all = segment(0xE1, &[XMP_SEGMENT, &main])?;
    if let Some((id, rest)) = rest {
        let len = u32::try_from(rest.len()).ok()?.to_be_bytes();
        for (i, part) in rest.chunks(PART).enumerate() {
            let at = ((i * PART) as u32).to_be_bytes();
            put(&mut all, &segment(0xE1, &[XMP_EXTENSION, &id, &len, &at, part])?)?;
        }
    }
    Some(all)
}

fn segment(marker: u8, parts: &[&[u8]]) -> Option<Vec<u8>> {
    let len = 2 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = copy(&[0xFF, marker])?;
    put(&mut out, &u16::try_from(len).ok()?.to_be_bytes())?;
    parts.iter().try_for_each(|p| put(&mut out, p))?;
    Some(out)
}

/// A PNG's chunks, to stand behind IHDR (and the profile) and before IDAT:
/// eXIf; XMP as an uncompressed iTXt, as Adobe asks; IPTC as the text "Raw
/// profile type iptc", which ImageMagick made up and exiftool reads.
pub fn png(meta: &Meta) -> Vec<u8> {
    let mut out = Vec::new();
    let mut add = |chunk: Option<Vec<u8>>| chunk.and_then(|c| put(&mut out, &c)).unwrap_or(());
    add(meta.exif.as_deref().and_then(|b| chunk(b"eXIf", &[b])));
    add(meta.xmp.as_deref().and_then(|b| chunk(b"iTXt", &[PNG_XMP, b"\0\0\0\0\0", b])));
    add(meta.iptc.as_deref().and_then(|b| {
        let all = iptc::resource(b)?;
        let mut hex = Vec::new();
        for line in all.chunks(36) {
            let digits: [[u8; 2]; 36] = std::array::from_fn(|i| line.get(i).map_or([0; 2], |b| [b >> 4, b & 15].map(|d| b"0123456789abcdef"[d as usize])));
            put(&mut hex, &digits.as_flattened()[..2 * line.len()])?;
            put(&mut hex, b"\n")?;
        }
        chunk(b"tEXt", &[b"Raw profile type iptc\0", format!("\niptc\n{:8}\n", all.len()).as_bytes(), &hex])
    }));
    out
}

fn chunk(name: &[u8; 4], parts: &[&[u8]]) -> Option<Vec<u8>> {
    let len = parts.iter().map(|p| p.len()).sum::<usize>();
    let mut out = Vec::new();
    out.try_reserve_exact(len + 12).ok()?;
    put(&mut out, &u32::try_from(len).ok()?.to_be_bytes())?;
    put(&mut out, name)?;
    parts.iter().try_for_each(|p| put(&mut out, p))?;
    // SAFETY: the pointer has the bytes behind it that the length says.
    // (zlib's answer is C's long: 8 bytes on Linux and macOS.)
    let sum = unsafe { z::crc32(0, out[4..].as_ptr(), u32::try_from(len + 4).ok()?) } as u32;
    put(&mut out, &sum.to_be_bytes())?;
    Some(out)
}

/// A WebP's chunks `EXIF` (the bare TIFF structure) and `XMP `, to stand last in
/// the file, and the bits to set in VP8X's first byte for them: a file with
/// either has a VP8X chunk.
pub fn webp(meta: &Meta) -> (u8, Vec<u8>) {
    let (mut flags, mut out) = (0, Vec::new());
    for (block, name, flag) in [(&meta.exif, b"EXIF", 8), (&meta.xmp, b"XMP ", 4)] {
        let chunk = block.as_deref().and_then(|b| {
            let mut chunk = copy(name)?;
            put(&mut chunk, &u32::try_from(b.len()).ok()?.to_le_bytes())?;
            put(&mut chunk, b)?;
            put(&mut chunk, &[0][..b.len() % 2])?;
            Some(chunk)
        });
        if chunk.and_then(|c| put(&mut out, &c)).is_some() {
            flags |= flag;
        }
    }
    (flags, out)
}

/// The data of an AVIF's or HEIC's item of type `Exif`: how far on the TIFF
/// structure is, then `Exif\0\0` and that, as Pillow and libvips write it too.
/// XMP is an item of type `mime` with the content type
/// `application/rdf+xml`, its data the packet as it is. Both are hidden from
/// nobody (`infe` flags 0) and refer to the picture by an `iref` of type `cdsc`.
pub fn heif_exif(block: &[u8]) -> Option<Vec<u8>> {
    let mut out = copy(b"\0\0\0\x06Exif\0\0")?;
    put(&mut out, block)?;
    Some(out)
}

/// The data of JPEG XL's `Exif` box: how far on the TIFF structure is, 0, then
/// that. XMP is the box `xml `, the packet as it is. The file must be made of
/// boxes for either.
pub fn jxl_exif(block: &[u8]) -> Option<Vec<u8>> {
    let mut out = copy(&[0; 4])?;
    put(&mut out, block)?;
    Some(out)
}

/// A TIFF's entries for the page's IFD, sorted by tag, and the bytes of the EXIF
/// and GPS directories they lead to, for byte `at` of the file ([`exif::for_tiff`]):
/// XMP is 700, as BYTE; IPTC 33723, as UNDEFINED.
pub fn tiff(meta: &Meta, at: u64, big: bool) -> (Vec<TiffTag>, Vec<u8>) {
    let (mut tags, data) = meta.exif.as_deref().and_then(|b| exif::for_tiff(b, at, big)).unwrap_or_default();
    for (block, tag, kind) in [(&meta.xmp, 0x02BC, 1), (&meta.iptc, 0x83BB, 7)] {
        let value = block.as_deref().and_then(copy).filter(|_| tags.try_reserve(1).is_ok());
        tags.extend(value.map(|value| TiffTag { tag, kind, count: value.len() as u64, value }));
    }
    tags.sort_by_key(|t| t.tag);
    (tags, data)
}
