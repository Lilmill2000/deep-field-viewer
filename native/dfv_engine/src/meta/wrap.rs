//! The blocks as each target of PHASE6_DESIGN 6.2 wants them. Every function
//! takes them as [`Meta::for_saving`](super::Meta::for_saving) gave them, the
//! EXIF one with the resolution put in ([`exif::for_writer`]), and a block that
//! doesn't fit the target, or finds no memory, is left out.
//!
//! IPTC has a place in JPEG, PNG (by a custom of ImageMagick's), TIFF, JPEG 2000
//! and PSD; WebP, AVIF, HEIC and JPEG XL have none for it, and GIF one for XMP alone. What it says is in XMP too
//! where a program wrote both.

use libz_rs_sys as z;

use super::exif::TiffTag;
use super::holders::{PHOTOSHOP, PNG_XMP, UUID_EXIF, UUID_IPTC, UUID_XMP, XMP_EXTENSION, XMP_SEGMENT};
use super::{copy, exif, iptc, put, xmp, Meta};

/// The most bytes a JPEG's segment holds after its length.
const SEGMENT: usize = 65_533;
/// The longest EXIF block that goes into a JPEG.
pub const JPEG_EXIF: usize = SEGMENT - 6;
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
    add(meta.exif.as_deref().and_then(|b| segment(0xE1, &[b"Exif\0\0", &exif::within(b, JPEG_EXIF)?])));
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

/// A chunk of a PNG. None: there is no memory for it.
pub(crate) fn chunk(name: &[u8; 4], parts: &[&[u8]]) -> Option<Vec<u8>> {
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
/// the file: what begins each, its block, and what makes its length even. A file
/// with either has a VP8X chunk, in whose first byte 8 stands for the one and 4
/// for the other.
pub fn webp<'a>(exif: &'a [u8], xmp: Option<&'a [u8]>) -> impl Iterator<Item = ([u8; 8], &'a [u8], &'a [u8])> {
    [(*b"EXIF", Some(exif)), (*b"XMP ", xmp)].into_iter().filter_map(|(name, block)| {
        let block = block?;
        let mut head = [0; 8];
        head[..4].copy_from_slice(&name);
        head[4..].copy_from_slice(&(block.len() as u32).to_le_bytes());
        Some((head, block, &[0][..block.len() % 2]))
    })
}

/// What stands before the block in an AVIF's or HEIC's item of type `Exif`: how
/// far on it is, and `Exif\0\0`, as Pillow and libvips write it too. XMP is an
/// item of type `mime` with the content type `application/rdf+xml`, its data the
/// packet as it is. Both refer to the picture by an `iref` of type `cdsc`, and are
/// hidden (`infe` flags 1), as libheif makes them.
pub const HEIF_EXIF: &[u8] = b"\0\0\0\x06Exif\0\0";

/// A JPEG XL's boxes, to stand before the one with the codestream or behind it (the
/// file must be made of boxes for either): `Exif`, which begins with how far on the TIFF
/// structure is, 0; and `xml `, the packet as it is.
pub fn jxl(meta: &Meta) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, start, block) in [(b"Exif", &[0; 4][..], &meta.exif), (b"xml ", &[], &meta.xmp)] {
        let boxed = block.as_deref().and_then(|b| {
            let mut boxed = copy(&u32::try_from(8 + start.len() + b.len()).ok()?.to_be_bytes())?;
            [name, start, b].iter().try_for_each(|part| put(&mut boxed, part))?;
            Some(boxed)
        });
        boxed.and_then(|b| put(&mut out, &b)).unwrap_or(());
    }
    out
}

/// A JPEG 2000's boxes `uuid`, to stand between `jp2h` and the codestream: what
/// begins each, and its block. EXIF as exiftool writes it (libvips and OpenJPEG
/// write none), XMP by Adobe's specification, IPTC's records as they are.
pub fn jp2(meta: &Meta) -> impl Iterator<Item = (Vec<u8>, &[u8])> {
    [(&meta.exif, UUID_EXIF[0]), (&meta.xmp, UUID_XMP), (&meta.iptc, UUID_IPTC[0])].into_iter().filter_map(|(block, id)| {
        let block = block.as_deref()?;
        let len = u32::try_from(8 + id.len() + block.len()).ok()?;
        Some(([&len.to_be_bytes()[..], b"uuid", id].concat(), block))
    })
}

/// What stands before and behind the XMP packet of a GIF: with it an application
/// extension, to stand before the first picture. The packet isn't cut into pieces
/// of 255 bytes as others are: what is behind it leads a reader that takes it for
/// pieces to its end (XMP specification, part 3).
pub const GIF_XMP: (&[u8; 14], [u8; 258]) = (b"\x21\xFF\x0BXMP DataXMP", {
    let (mut end, mut i) = ([0; 258], 1);
    end[0] = 1;
    while i < 256 {
        end[i] = (256 - i) as u8;
        i += 1;
    }
    end
});

/// A TIFF's entries for the page's IFD, sorted by tag, and the bytes of the EXIF
/// and GPS directories they lead to, for byte `at` of the file ([`exif::for_tiff`]):
/// XMP is 700, as BYTE; IPTC 33723, as UNDEFINED.
pub fn tiff(meta: &Meta, at: u64, big: bool) -> (Vec<TiffTag>, Vec<u8>) {
    let (mut tags, data) = meta.exif.as_deref().and_then(|b| exif::for_tiff(b, at, big)).unwrap_or_default();
    for (block, tag, kind) in [(&meta.xmp, 0x02BC, 1), (&meta.iptc, 0x83BB, 7)] {
        if let Some(value) = block.as_deref().and_then(copy).filter(|_| tags.try_reserve(1).is_ok()) {
            let at = tags.partition_point(|t| t.tag < tag);
            tags.insert(at, TiffTag { tag, kind, count: value.len() as u64, value });
        }
    }
    (tags, data)
}
