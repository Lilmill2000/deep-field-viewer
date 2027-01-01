//! Where each kind of file keeps its EXIF, XMP and IPTC blocks. Everything here
//! only looks: a block that lies in one piece is given as it lies in the file,
//! so nothing is read but the way to it. Of several the first counts.

use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::collections::HashSet;
use std::ffi::{c_int, c_void};

use super::exif::{of_cr3, of_tiff, tiff_in, value_of};
use super::{be16, be32, copy, put, xmp, Blocks, MAX_BLOCK};
use crate::isobmff::{Heif, Item};
use crate::sniff::Kind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum What {
    Exif,
    Xmp,
    Iptc,
}

use What::{Exif, Iptc, Xmp};

type Found<'a> = Option<Cow<'a, [u8]>>;

/// What an XMP segment of a JPEG begins with, and one of a packet too long for
/// one segment.
pub(super) const XMP_SEGMENT: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
pub(super) const XMP_EXTENSION: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
/// What a JPEG's APP13 with Photoshop's image resources begins with.
pub(super) const PHOTOSHOP: &[u8] = b"Photoshop 3.0\0";
/// The iTXt keyword of XMP in a PNG.
pub(super) const PNG_XMP: &[u8] = b"XML:com.adobe.xmp";

/// Photoshop's resources, and what they hold.
const IPTC_RESOURCE: usize = 1028;
const EXIF_RESOURCES: [usize; 2] = [1058, 1059];
const XMP_RESOURCE: usize = 1060;

/// The `uuid` boxes of XMP (JPEG 2000 and CR3), Canon's metadata (CR3), and
/// JPEG 2000's EXIF and IPTC: the one exiftool makes, then Photoshop's.
pub(super) const UUID_XMP: &[u8] = b"\xBE\x7A\xCF\xCB\x97\xA9\x42\xE8\x9C\x71\x99\x94\x91\xE3\xAF\xAC";
pub(crate) const UUID_CANON: &[u8] = b"\x85\xC0\xB6\x87\x82\x0F\x11\xE0\x81\x11\xF4\xCE\x46\x2B\x6A\x48";
pub(super) const UUID_EXIF: [&[u8]; 2] = [b"JpgTiffExif->JP2", b"\x05\x37\xCD\xAB\x9D\x0C\x44\x31\xA7\x2A\xFA\x56\x1F\x2A\x11\x3E"];
pub(super) const UUID_IPTC: [&[u8]; 2] = [
    b"\x33\xC7\xA4\xD2\xB8\x1D\x47\x23\xA0\xBA\xF1\xA3\xE0\x97\xAD\x38",
    b"\x09\xA1\x4E\x97\xC0\xB4\x42\xE0\xBE\xBF\x36\xDF\x6F\x0C\xE3\x6F",
];

/// A whole file of a kind that may hold blocks. What takes a walk through all of
/// the file (a PNG's chunks: 25,000 in one of 200 MB) is done once for the three.
pub(super) struct Source<'a> {
    kind: Kind,
    data: &'a [u8],
    /// Where the directory of a TIFF's page lies, but for the first.
    page: Option<u64>,
    chunks: OnceCell<Vec<Chunk<'a>>>,
    /// What a PNG's texts named "Raw profile type ..." hold, each with the rest of its name.
    profiles: OnceCell<Vec<(&'a [u8], Unpacked)>>,
    heif: OnceCell<Option<Heif<'a>>>,
    /// How many bytes may still be unpacked.
    left: Cell<usize>,
    /// (See `Meta::read_told`.)
    long: Cell<Blocks>,
}

/// What a packed piece holds, or why it isn't known.
type Unpacked = Result<Vec<u8>, Not>;

enum Not {
    /// It is damaged.
    Sound,
    /// It is longer than it may be, or than the memory there is.
    Short,
}

/// A PNG chunk's name and data.
type Chunk<'a> = (&'a [u8], &'a [u8]);

impl<'a> Source<'a> {
    pub(super) fn new(kind: Kind, data: &'a [u8], page: Option<u64>) -> Source<'a> {
        Source {
            kind,
            data,
            page,
            chunks: OnceCell::new(),
            profiles: OnceCell::new(),
            heif: OnceCell::new(),
            left: Cell::new(MAX_BLOCK),
            long: Cell::default(),
        }
    }

    /// The block `what`, in memory of its own: EXIF from its TIFF header on, XMP
    /// and IPTC as they were found.
    pub(super) fn find(&self, what: What) -> Option<Vec<u8>> {
        let block = match find(self, what)? {
            Cow::Borrowed(b) => copy(b),
            Cow::Owned(v) => Some(v).filter(|v| v.len() <= MAX_BLOCK),
        };
        block.or_else(|| self.too_long(what))
    }

    /// The blocks of which some was found that is too long.
    pub(super) fn long(&self) -> Blocks {
        self.long.get()
    }

    /// None, and that some of the block `what` is there and too long to be had.
    pub(super) fn too_long<T>(&self, what: What) -> Option<T> {
        let this = Blocks { exif: what == Exif, xmp: what == Xmp, iptc: what == Iptc };
        self.long.set(self.long.get().with(this));
        None
    }

    fn unless_long<T>(&self, what: What, got: Result<T, Not>) -> Option<T> {
        match got {
            Ok(got) => Some(got),
            Err(Not::Sound) => None,
            Err(Not::Short) => self.too_long(what),
        }
    }

    /// `packed` as `how` unpacks it, which is told how many bytes that may be. 67
    /// bytes can become gigabytes, and a small file holds thousands of such pieces;
    /// so all that is unpacked of one file comes to MAX_BLOCK at most, a try that
    /// fails counts with what it was allowed, and none for less than `TRY`. One
    /// piece may become `SURE` and twenty times its size: text packs up to about
    /// ten to one, and what packs better is made of nothing.
    fn unpack(&self, packed: &[u8], how: impl FnOnce(&[u8], usize) -> Unpacked) -> Unpacked {
        const TRY: usize = 1 << 20;
        const SURE: usize = 1 << 18;
        let left = self.left.get();
        if left == 0 {
            return Err(Not::Short);
        }
        let most = packed.len().saturating_mul(20).saturating_add(SURE).min(left);
        let out = how(packed, most);
        self.left.set(left.saturating_sub(out.as_ref().map_or(most, Vec::len).max(TRY)));
        out
    }
}

fn find<'s>(source: &'s Source<'_>, what: What) -> Found<'s> {
    let data = source.data;
    match source.kind {
        Kind::Jpeg | Kind::JpegLs => jpeg(source, data, what),
        Kind::Png | Kind::Apng => png(source, what),
        Kind::Tiff | Kind::JpegXr => tiff(source, data, what),
        Kind::Raw | Kind::RawMaybe => raw(source, data, what),
        Kind::Webp => webp(data, what),
        Kind::Avif if what != Iptc => heif(source, source.heif.get_or_init(|| Heif::parse_avif(data).ok()).as_ref()?, what),
        Kind::Heif if what != Iptc => heif(source, source.heif.get_or_init(|| Heif::parse(data).ok()).as_ref()?, what),
        Kind::JpegXl => jpeg_xl(source, what),
        Kind::Psd => psd(data, what),
        Kind::Jpeg2k => jpeg_2000(data, what),
        Kind::Gif => gif(data, what),
        _ => None,
    }
}

fn exif_in(data: &[u8]) -> Found<'_> {
    tiff_in(data).map(Cow::Borrowed)
}

/// A JPEG's segments before its picture, each with its marker. A damaged one ends them.
fn segments(data: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut at = 2;
    std::iter::from_fn(move || loop {
        let &[0xFF, marker, ..] = data.get(at..)? else { return None };
        match marker {
            0xFF => at += 1,                       // (a fill byte)
            0x01 | 0xD0..=0xD8 => at += 2,         // (these stand alone)
            0xD9 | 0xDA => return None,
            _ => {
                let start = at + 2;
                let body = data.get(start + 2..start.checked_add(be16(data, start)?)?)?;
                at = start + 2 + body.len();
                return Some((marker, body));
            }
        }
    })
}

fn jpeg<'d>(source: &Source, data: &'d [u8], what: What) -> Found<'d> {
    if !data.starts_with(b"\xFF\xD8") {
        return None;
    }
    let all = |marker: u8, start: &'static [u8]| segments(data).filter(move |s| s.0 == marker).filter_map(move |s| s.1.strip_prefix(start));
    match what {
        Exif => {
            // One that doesn't begin a block goes on with the one before: so
            // exiftool writes more than 64 KB.
            let mut parts = all(0xE1, b"Exif\0").filter_map(|p| p.get(1..)).skip_while(|p| tiff_in(p).is_none());
            joined(source, what, parts.next()?, parts.take_while(|p| tiff_in(p).is_none()))
        }
        Xmp => {
            // (OpenCV puts it there bare.)
            let bare = || segments(data).find(|s| s.0 == 0xE1 && s.1.starts_with(b"<?xpacket")).map(|s| s.1);
            let main = all(0xE1, XMP_SEGMENT).next().or_else(bare)?;
            let whole = extension(source, main, || all(0xE1, XMP_EXTENSION)).and_then(|more| {
                let whole = xmp::joined(main, &more);
                whole.or_else(|| if main.len() + more.len() > MAX_BLOCK { source.too_long(what) } else { None })
            });
            Some(whole.map_or(Cow::Borrowed(main), Cow::Owned))
        }
        Iptc => {
            let mut parts = all(0xED, PHOTOSHOP);
            resource(joined(source, what, parts.next()?, parts)?, IPTC_RESOURCE)
        }
    }
}

/// The parts of the block `what`, or of what holds it, one after the other.
fn joined<'a>(source: &Source, what: What, first: &'a [u8], mut more: impl Iterator<Item = &'a [u8]>) -> Found<'a> {
    let all = more.try_fold(Cow::Borrowed(first), |all, part| {
        let mut all = match all {
            Cow::Borrowed(b) => copy(b)?,
            Cow::Owned(v) => v,
        };
        put(&mut all, part)?;
        Some(Cow::Owned(all))
    });
    all.or_else(|| source.too_long(what))
}

/// The rest of the packet `main`, put together: each part holds the 32 digits
/// `main` names it by, the length of the whole, and where in it the part goes.
fn extension<'a, I: Iterator<Item = &'a [u8]>>(source: &Source, main: &[u8], parts: impl Fn() -> I) -> Option<Vec<u8>> {
    const HEAD: usize = 32 + 4 + 4;
    const NAME: &[u8] = b"HasExtendedXMP";
    let name = &main[main.windows(NAME.len()).position(|w| w == NAME)?..];
    let name = &name[..name.len().min(NAME.len() + 48)];
    let named = |p: &&[u8]| p.len() > HEAD && name.windows(32).any(|w| *w == p[..32]);
    let first = parts().find(named)?;
    let ours = || parts().filter(|p| p.len() > HEAD && p[..36] == first[..36]);
    // (What it says of its length is believed when the parts are that long.)
    let len = be32(first, 32)?;
    if ours().map(|p| p.len() - HEAD).sum::<usize>() != len {
        return None;
    }
    let mut out = Vec::new();
    if len > MAX_BLOCK || out.try_reserve_exact(len).is_err() {
        return source.too_long(Xmp);
    }
    out.resize(len, 0);
    for p in ours() {
        let at = be32(p, 36)?;
        out.get_mut(at..at.checked_add(p.len() - HEAD)?)?.copy_from_slice(&p[HEAD..]);
    }
    Some(out)
}

/// The resource `id` among Photoshop's: each has a signature, its number, a
/// name of its own length and its data, both filled up to an even length.
fn resource(all: Cow<'_, [u8]>, id: usize) -> Found<'_> {
    fn within(mut rest: &[u8], id: usize) -> Option<&[u8]> {
        loop {
            let signed = rest.get(..4)?.iter().all(|b| b.is_ascii_alphanumeric());
            let name = (*rest.get(6)? as usize + 2) & !1;
            let at = 6 + name + 4;
            let len = be32(rest, at - 4).filter(|_| signed)?;
            let body = rest.get(at..at.checked_add(len)?)?;
            if be16(rest, 4)? == id && len > 0 {
                return Some(body);
            }
            rest = rest.get(at + len.checked_next_multiple_of(2)?..)?;
        }
    }
    match all {
        Cow::Borrowed(all) => within(all, id).map(Cow::Borrowed),
        Cow::Owned(all) => within(&all, id).and_then(copy).map(Cow::Owned),
    }
}

/// A PNG's chunks that may hold a block, before and behind its picture; a
/// thousand at most.
fn chunks(data: &[u8]) -> Vec<Chunk<'_>> {
    let mut all = Vec::new();
    let mut at = 8;
    while let (Some(len), Some(name)) = (be32(data, at), data.get(at + 4..at + 8)) {
        if name == b"IEND" {
            break;
        }
        let start = at + 8;
        at = start + len + 4;
        if matches!(name, b"eXIf" | b"iTXt" | b"zTXt" | b"tEXt") {
            let Some(body) = data.get(start..start + len).filter(|_| all.len() < 1000 && all.try_reserve(1).is_ok()) else { break };
            all.push((name, body));
        }
    }
    all
}

/// eXIf; XMP's iTXt; and what programs that put any profile into a text chunk
/// (ImageMagick) name "Raw profile type ...", when the file has no better.
fn png<'s>(source: &'s Source<'_>, what: What) -> Found<'s> {
    let own = source.chunks.get_or_init(|| chunks(source.data)).iter().find_map(|&(name, body)| match name {
        b"eXIf" if what == Exif => exif_in(body),
        b"eXIf" => None,
        _ if what == Xmp => source.unless_long(what, text_of(source, name, keyword(body).filter(|t| t.0 == PNG_XMP)?.1)),
        _ => None,
    });
    own.or_else(|| {
        let all = source.profiles.get_or_init(|| profiles(source));
        let found = all.iter().find_map(|p| in_profile(p.1.as_ref().ok()?, what));
        let named = |name: &[u8]| match what {
            Exif => matches!(name, b"exif" | b"APP1"),
            Xmp => matches!(name, b"xmp" | b"APP1"),
            Iptc => matches!(name, b"iptc" | b"8bim"),
        };
        let long = || all.iter().any(|p| named(p.0) && matches!(p.1, Err(Not::Short)));
        found.or_else(|| if long() { source.too_long(what) } else { None })
    })
}

/// The first eight of the profiles in a PNG's texts, colour profiles aside.
fn profiles<'a>(source: &Source<'a>) -> Vec<(&'a [u8], Unpacked)> {
    let texts = source.chunks.get().into_iter().flatten().filter_map(|&(name, body)| {
        let (key, text) = keyword(body).filter(|_| name != b"eXIf")?;
        Some((key.strip_prefix(b"Raw profile type ").filter(|k| !k.starts_with(b"ic"))?, name, text))
    });
    texts.take(8).map(|(kind, name, text)| (kind, text_of(source, name, text).and_then(|t| source.unpack(&t, in_hex)))).collect()
}

/// A PNG text chunk's keyword, and what comes after it.
fn keyword(body: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = body.iter().take(80).position(|&b| b == 0)?;
    Some((&body[..end], &body[end + 1..]))
}

/// A PNG text chunk's text, after its keyword.
fn text_of<'a>(source: &Source, chunk: &[u8], rest: &'a [u8]) -> Result<Cow<'a, [u8]>, Not> {
    let inflate = |z: &[u8], most| {
        dfv_core::api::inflate_zlib(z, most - 1).map_err(|e| if matches!(e.code, dfv_core::NO_ROOM | dfv_core::ERR_MEMORY) { Not::Short } else { Not::Sound })
    };
    let inflated = |z| source.unpack(z, inflate).map(Cow::Owned);
    match (chunk, rest) {
        (b"tEXt", _) => Ok(Cow::Borrowed(rest)),
        (b"zTXt", [0, z @ ..]) => inflated(z),
        // iTXt: compressed or not, how, the language, the keyword in it.
        (b"iTXt", [packed, _, more @ ..]) => {
            let text = more.splitn(3, |&b| b == 0).nth(2).ok_or(Not::Sound)?;
            if *packed == 0 { Ok(Cow::Borrowed(text)) } else { inflated(text) }
        }
        _ => Err(Not::Sound),
    }
}

/// ImageMagick's way to put bytes into text: a line with the profile's name, one
/// with its length, then two digits a byte; `most` bytes at most.
fn in_hex(text: &[u8], most: usize) -> Unpacked {
    let head = |text: &[u8]| -> Option<(usize, usize)> {
        let start = text.len() - text.trim_ascii_start().len();
        let line = start + text[start..].iter().position(|&b| b == b'\n')?;
        let at = text.len() - text[line..].trim_ascii_start().len();
        let digits = text[at..].iter().take_while(|b| b.is_ascii_digit()).count();
        Some((at + digits, std::str::from_utf8(&text[at..at + digits]).ok()?.parse().ok()?))
    };
    let (at, len) = head(text).filter(|&(at, len)| len <= (text.len() - at) / 2).ok_or(Not::Sound)?;
    let mut out = Vec::new();
    if len > most || out.try_reserve_exact(len).is_err() {
        return Err(Not::Short);
    }
    let mut hex = text[at..].iter().filter(|b| !b.is_ascii_whitespace()).map(|&b| (b as char).to_digit(16));
    for _ in 0..len {
        let (Some(Some(high)), Some(Some(low))) = (hex.next(), hex.next()) else { return Err(Not::Sound) };
        out.push((high << 4 | low) as u8);
    }
    Ok(out)
}

/// The block `what` when that is what the profile holds: its name is no guide
/// ("APP1" was EXIF or XMP, "iptc" holds Photoshop's resources).
fn in_profile(profile: &[u8], what: What) -> Found<'_> {
    match what {
        Exif => exif_in(profile),
        Xmp if profile.starts_with(b"<") => Some(Cow::Borrowed(profile)),
        Xmp => profile.strip_prefix(XMP_SEGMENT).map(Cow::Borrowed),
        Iptc if profile.first() == Some(&0x1C) => Some(Cow::Borrowed(profile)),
        Iptc => resource(Cow::Borrowed(profile.strip_prefix(PHOTOSHOP).unwrap_or(profile)), IPTC_RESOURCE),
    }
}

fn tiff<'d>(source: &Source, data: &'d [u8], what: What) -> Found<'d> {
    let value_of = |tag| value_of(data, source.page, tag);
    let photoshop = |id| resource(Cow::Borrowed(value_of(0x8649)?.1), id);
    match what {
        Exif => made(source, of_tiff(data, source.page, || EXIF_RESOURCES.into_iter().find_map(|id| tiff_in(lent(photoshop(id)?)?)))),
        Xmp => value_of(0x02BC).map(|v| Cow::Borrowed(v.1)).or_else(|| photoshop(XMP_RESOURCE)),
        Iptc => match value_of(0x83BB) {
            Some((_, v)) if v.first() == Some(&0x1C) => Some(Cow::Borrowed(v)),
            // As 32-bit numbers, turned round by a program that took them for numbers.
            Some((4, v)) if v.get(3) == Some(&0x1C) => {
                let mut v = copy(v).or_else(|| source.too_long(what))?;
                v.chunks_exact_mut(4).for_each(|n| n.reverse());
                Some(Cow::Owned(v))
            }
            // (libvips puts all of a JPEG's APP13 there.)
            Some((_, v)) => resource(Cow::Borrowed(v.strip_prefix(PHOTOSHOP).unwrap_or(v)), IPTC_RESOURCE).or_else(|| photoshop(IPTC_RESOURCE)),
            None => photoshop(IPTC_RESOURCE),
        },
    }
}

/// EXIF as it was put together, and whether all is in it.
fn made<'d>(source: &Source, (block, all): (Option<Vec<u8>>, bool)) -> Found<'d> {
    if !all {
        source.too_long::<()>(Exif);
    }
    block.map(Cow::Owned)
}

/// The bytes as they lie in the file, if they do.
fn lent(found: Cow<'_, [u8]>) -> Option<&[u8]> {
    match found {
        Cow::Borrowed(b) => Some(b),
        Cow::Owned(_) => None,
    }
}

/// Camera RAW: most are TIFFs underneath. Fujifilm's, and Panasonic's, hold the
/// camera's JPEG, with all that the camera says; Minolta's a TIFF without a
/// picture; Canon's CR3 is made of boxes.
fn raw<'d>(source: &Source, data: &'d [u8], what: What) -> Found<'d> {
    let part = |at: usize, len: usize| data.get(at..at.checked_add(len)?);
    match data.get(..4)? {
        b"FUJI" => jpeg(source, part(be32(data, 84)?, be32(data, 88)?)?, what),
        b"IIU\0" => {
            let inside = value_of(data, None, 0x2E).and_then(|v| jpeg(source, v.1, what));
            // (XMP may have been added to the file itself.)
            if what == Exif { inside.or_else(|| tiff(source, data, what)) } else { tiff(source, data, what).or(inside) }
        }
        b"\0MRM" => {
            let mut at = 8;
            while data.get(at..at + 4)? != b"\0TTW" {
                at = at.checked_add(8)?.checked_add(be32(data, at + 4)?)?;
            }
            tiff(source, part(at + 8, be32(data, at + 4)?)?, what)
        }
        [b'I', b'I', ..] | [b'M', b'M', ..] => tiff(source, data, what),
        _ if data.get(4..8)? == b"ftyp" => cr3(source, data, what),
        _ => None,
    }
}

fn cr3<'d>(source: &Source, data: &'d [u8], what: What) -> Found<'d> {
    let uuid = |(kind, body): ([u8; 4], &'_ [u8]), id: &[u8]| -> bool { kind == *b"uuid" && body.starts_with(id) };
    match what {
        Exif => {
            let moov = boxes(data).find(|b| b.0 == *b"moov")?.1;
            let canon = boxes(moov).find(|b| uuid(*b, UUID_CANON))?.1;
            let part = |name: &[u8; 4]| boxes(&canon[16..]).find(|b| b.0 == *name).map(|b| b.1);
            made(source, of_cr3([part(b"CMT1"), part(b"CMT2"), part(b"CMT3"), part(b"CMT4")]))
        }
        Xmp => boxes(data).find(|b| uuid(*b, UUID_XMP)).map(|b| Cow::Borrowed(&b.1[16..])),
        Iptc => None,
    }
}

/// The boxes of `data`, each with its type; the last may run to the end. One
/// that says more than there is ends them.
pub(crate) fn boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let rest = data.get(at..).filter(|r| r.len() >= 8)?;
        let kind = rest[4..8].try_into().ok()?;
        let (head, size) = match be32(rest, 0)? {
            0 => (8, rest.len()),
            1 => (16, usize::try_from(u64::from_be_bytes(rest.get(8..16)?.try_into().ok()?)).ok()?),
            n => (8, n),
        };
        let body = rest.get(head..size)?;
        at += size;
        Some((kind, body))
    })
}

fn jpeg_2000(data: &[u8], what: What) -> Found<'_> {
    let ids: &[&[u8]] = match what {
        Exif => &UUID_EXIF,
        Xmp => &[UUID_XMP],
        Iptc => &UUID_IPTC,
    };
    let body = boxes(data).filter(|b| b.0 == *b"uuid").find_map(|b| ids.iter().find_map(|id| b.1.strip_prefix(*id)))?;
    if what == Exif { exif_in(body) } else { Some(Cow::Borrowed(body)) }
}

/// The boxes `Exif` and `xml `, or either packed in a `brob`. The first decides,
/// even when it can't be unpacked: brotli fills its window of up to 16 MB before
/// it gives a byte, so that a try takes some ms whatever it may give.
fn jpeg_xl<'s>(source: &'s Source<'_>, what: What) -> Found<'s> {
    let name = match what {
        Exif => b"Exif",
        Xmp => b"xml ",
        Iptc => return None,
    };
    let (packed, body) = boxes(source.data).find_map(|(kind, body)| match &kind {
        k if k == name => Some((false, body)),
        b"brob" => Some((true, body.strip_prefix(name)?)),
        _ => None,
    })?;
    let found = if packed { Cow::Owned(source.unless_long(what, source.unpack(body, unpacked))?) } else { Cow::Borrowed(body) };
    if what == Exif { behind_offset(found) } else { Some(found) }
}

/// EXIF as HEIF and JPEG XL have it: 4 bytes say how far on its TIFF header is.
fn behind_offset(data: Cow<'_, [u8]>) -> Found<'_> {
    fn inside(data: &[u8]) -> Option<&[u8]> {
        let rest = data.get(4..)?;
        rest.get(be32(data, 0)?..).and_then(tiff_in).or_else(|| tiff_in(rest))
    }
    match data {
        Cow::Borrowed(data) => inside(data).map(Cow::Borrowed),
        Cow::Owned(data) => inside(&data).and_then(copy).map(Cow::Owned),
    }
}

/// The item of type `Exif`, and that of type `mime` that holds XMP; the one that
/// describes the picture shown, if there are more.
fn heif<'a>(source: &Source, file: &Heif<'a>, what: What) -> Found<'a> {
    let ours = |item: &&Item| match what {
        Exif => item.kind == *b"Exif",
        _ => item.kind == *b"mime" && {
            let head = file.item_data_head(item.id, 1024).unwrap_or_default();
            [&b"<x:xmpmeta"[..], b"<?xpacket", b"rdf-syntax"].iter().any(|m| head.windows(m.len()).any(|w| w == *m))
        },
    };
    let all: Vec<u32> = file.items.iter().filter(ours).map(|i| i.id).collect();
    let id = match all[..] {
        [] => return None,
        [one] => one,
        // (The references are gone through once: 10 MB of file may hold 700,000.)
        [first, ..] => {
            let to_the_shown = file.references.iter().filter(|r| r.kind == *b"cdsc" && r.to.iter().any(|&to| Some(to) == file.primary));
            let shown: HashSet<u32> = to_the_shown.map(|r| r.from).filter(|&id| file.item(id).is_some()).collect();
            all.into_iter().find(|id| shown.contains(id)).unwrap_or(first)
        }
    };
    let mut parts = file.item_ranges(id).ok()?.into_iter().map(|(from, to)| &file.data()[from..to]);
    let all = joined(source, what, parts.next()?, parts)?;
    if what == Exif { behind_offset(all) } else { Some(all) }
}

fn webp(data: &[u8], what: What) -> Found<'_> {
    let name = match what {
        Exif => b"EXIF",
        Xmp => b"XMP ",
        Iptc => return None,
    };
    let mut at = 12;
    loop {
        let len = u32::from_le_bytes(data.get(at + 4..at + 8)?.try_into().ok()?) as usize;
        let body = data.get(at + 8..(at + 8).checked_add(len)?)?;
        if data[at..at + 4] == *name {
            return if what == Exif { exif_in(body) } else { Some(Cow::Borrowed(body)) };
        }
        at += 8 + len.checked_next_multiple_of(2)?;
    }
}

fn psd(data: &[u8], what: What) -> Found<'_> {
    // The header, the colour table, then the resources.
    let at = 30usize.checked_add(be32(data, 26)?)?;
    let all = data.get(at.checked_add(4)?..at.checked_add(4)?.checked_add(be32(data, at)?)?)?;
    let one = |id| resource(Cow::Borrowed(all), id);
    match what {
        Exif => EXIF_RESOURCES.into_iter().find_map(|id| exif_in(lent(one(id)?)?)),
        Xmp => one(XMP_RESOURCE),
        Iptc => one(IPTC_RESOURCE),
    }
}

/// The application block "XMP DataXMP". The packet lies there in one piece, not
/// in the format's own small ones; 258 bytes after it, the first of them 1,
/// bring readers that don't know this to its end.
fn gif(data: &[u8], what: What) -> Found<'_> {
    if what != Xmp {
        return None;
    }
    let table = |flags: u8| if flags & 0x80 != 0 { 6usize << (flags & 7) } else { 0 };
    let mut at = 13 + table(*data.get(10)?);
    loop {
        match data.get(at)? {
            0x21 => {
                let block = data.get(at + 2..)?;
                if data[at + 1] == 0xFF && block.starts_with(b"\x0BXMP DataXMP") {
                    let packet = &block[12..];
                    return Some(Cow::Borrowed(&packet[..packet.iter().position(|&b| b == 1)?]));
                }
                at += 2;
            }
            0x2C => at += 11 + table(*data.get(at + 9)?),
            _ => return None,
        }
        // The pieces: each with its length, 0 at the end.
        while let n @ 1.. = *data.get(at)? {
            at += 1 + n as usize;
        }
        at += 1;
    }
}

/// `packed` as brotli (RFC 7932) unpacks it, up to `most` bytes. The decoder is the
/// one libjxl brings; beside the answer it takes its window, 16 MB at most.
fn unpacked(packed: &[u8], most: usize) -> Unpacked {
    // (c/include/brotli/decode.h of the version in third_party/sources.toml.)
    extern "C" {
        fn BrotliDecoderCreateInstance(alloc: *const c_void, free: *const c_void, user: *mut c_void) -> *mut c_void;
        fn BrotliDecoderDestroyInstance(state: *mut c_void);
        fn BrotliDecoderDecompressStream(
            state: *mut c_void,
            left_in: *mut usize,
            next_in: *mut *const u8,
            left_out: *mut usize,
            next_out: *mut *mut u8,
            total: *mut usize,
        ) -> c_int;
    }
    const SUCCESS: c_int = 1;
    const NEEDS_MORE_OUTPUT: c_int = 3;
    struct Decoder(*mut c_void);
    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: made below, and given back once.
            unsafe { BrotliDecoderDestroyInstance(self.0) };
        }
    }
    // SAFETY: nulls ask for the library's own malloc and free.
    let decoder = Decoder(unsafe { BrotliDecoderCreateInstance(std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) });
    if decoder.0.is_null() {
        return Err(Not::Short);
    }
    let (mut left_in, mut next_in) = (packed.len(), packed.as_ptr());
    let mut out: Vec<u8> = Vec::new();
    loop {
        let done = out.len();
        let more = done.max(1 << 16).min(most - done);
        out.try_reserve_exact(more).map_err(|_| Not::Short)?;
        out.resize(done + more, 0);
        let (mut left_out, mut next_out) = (more, out[done..].as_mut_ptr());
        // SAFETY: both pointers have as many bytes behind them as is said, and
        // the decoder moves each no further than that.
        let answer = unsafe { BrotliDecoderDecompressStream(decoder.0, &mut left_in, &mut next_in, &mut left_out, &mut next_out, std::ptr::null_mut()) };
        out.truncate(done + more - left_out);
        match answer {
            SUCCESS => return Ok(out),
            NEEDS_MORE_OUTPUT if out.len() < most => {}
            NEEDS_MORE_OUTPUT => return Err(Not::Short),
            _ => return Err(Not::Sound), // (or cut short)
        }
    }
}
