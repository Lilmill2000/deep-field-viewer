//! The EXIF block: a TIFF structure of up to four directories, IFD0 and the
//! EXIF, GPS and interoperability ones it leads to.
//!
//! A block is taken apart and laid out anew ([`Tree`]), never patched: so
//! nothing that is dropped leaves its bytes behind, a camera RAW's directories
//! become a block of their own by the same way, and one that is damaged loses
//! what can't be read and no more. Both byte orders stay as they are. Every
//! value keeps its bytes.
//!
//! **The maker's note** is copied whole, to the very offset it had. Many makers
//! count the offsets inside it from the start of the block (Canon, Sony,
//! Panasonic, Casio), or for a RAW from the start of the file, so anywhere else
//! they point at the wrong bytes. It is moved when it lay past [`NOTE_FAR`], when
//! that would leave over [`GAP`] bytes empty before a note that counts from its
//! own start, and by [`within`], when nothing else makes the block fit a JPEG.
//! Microsoft's tag OffsetSchema then says by how much it moved. A reader like
//! exiftool sees such a note's own numbers right and the values it points to
//! wrong, or mends them by a guess of its own ("possibly incorrect maker notes
//! offsets"); everything outside the note reads as before.
//!
//! **The resolution** is the writer's, and so is the colour space: this module
//! leaves both as they were until the writer says them ([`for_writer`]).

use std::ops::Range;

use super::holders::{Source, What};
use super::{copy, MAX_BLOCK};
use crate::sane_ppi;
use crate::sniff::Kind;
use crate::text::round4;

/// The most entries a directory is believed to have; one that says more is
/// left out. (Cameras write up to about 60.)
const MAX_TAGS: usize = 1024;
/// A maker's note larger than this holds the camera's preview (1.8 MB in an
/// OM-1's RAW) and is left out.
pub const MAX_NOTE: usize = 1 << 20;
/// A note this far into a file isn't kept at its offset.
const NOTE_FAR: usize = 1 << 16;
/// The most empty bytes left before a note that would be as good elsewhere.
const GAP: usize = 4096;

const MAIN: usize = 0;
const EXIF: usize = 1;
const GPS: usize = 2;
const INTEROP: usize = 3;

const DESCRIPTION: u16 = 0x010E;
const ORIENTATION: u16 = 0x0112;
const X_RESOLUTION: u16 = 0x011A;
const RESOLUTION_UNIT: u16 = 0x0128;
const SUB_IFD: [u16; 4] = [0, 0x8769, 0x8825, 0xA005];
const NOTE: u16 = 0x927C;
const OFFSET_SCHEMA: u16 = 0xEA1D;
/// DeviceSettingDescription and PrintIM: bytes in a maker's own way, which may say anything.
const OPAQUE: [u16; 2] = [0xA40B, 0xC4A5];

const ASCII: u16 = 2;
const SHORT: u16 = 3;
const LONG: u16 = 4;
const RATIONAL: u16 = 5;
const UNDEFINED: u16 = 7;
const SLONG: u16 = 9;

/// The block in `data`, a whole file of `kind`; None when it has none, or
/// none that can be read. A TIFF's, and that of a camera RAW built like one,
/// is put together from its directories: of IFD0 what describes the picture
/// ([`known`]) and the ground it shows, not what describes the file.
pub fn find(kind: Kind, data: &[u8]) -> Option<Vec<u8>> {
    Source::new(kind, data, None).find(What::Exif)
}

/// The block for a saved picture: Orientation 1, the sizes corrected, the
/// small picture inside dropped, and so what says how the source stored its
/// samples; with `no_location` the GPS part too, the maker's note, and every
/// tag that isn't known to say something else. (Free text stays, UserComment's
/// too.) Everything else as it was. None when it can't be read, or nothing is left.
///
/// The note goes with the location because makers keep places in it, in ways
/// they don't publish: Panasonic the country, state, city and landmark, Nikon
/// the country and the place's name, Samsung the place's name; Google's is
/// encrypted. (From the published lists of tags, as remembered on 2026-12-22.)
pub fn for_saving(block: &[u8], width: u32, height: u32, no_location: bool) -> Option<Vec<u8>> {
    let mut tree = Tree::of(tiff_in(block)?, |t| !of_the_file(t))?;
    let is = |tag, want| tree.dirs[MAIN].iter().find(|t| t.tag == tag).map(|t| tree.number(t)) == Some(Some(want));
    let turned = tree.dirs[MAIN].iter().any(|t| t.tag == ORIENTATION && tree.number(t) != Some(1));
    // What ties pixels to the ground holds only for the picture as it was.
    let same = is(0x0100, width) && is(0x0101, height) && !turned;
    tree.dirs[MAIN].retain(|t| !on_the_ground(t.tag) || (same && !no_location));
    if no_location {
        tree.leave_the_place();
    }
    let size = |v: u32| if v <= 0xFFFF { (SHORT, v) } else { (LONG, v) };
    for dir in [MAIN, EXIF, INTEROP] {
        for i in 0..tree.dirs[dir].len() {
            let (typ, value) = match (dir, tree.dirs[dir][i].tag) {
                (INTEROP, 0x1001) => size(width),
                (INTEROP, 0x1002) => size(height),
                (INTEROP, _) => continue,
                // YCbCrPositioning: 1, centred, is how JPEGs are written here.
                (_, ORIENTATION | 0x0213) => (SHORT, 1),
                (_, 0x0100 | 0xA002) => size(width),
                (_, 0x0101 | 0xA003) => size(height),
                _ => continue,
            };
            // (A size that was a LONG stays one.)
            let typ = if tree.dirs[dir][i].typ == LONG { LONG } else { typ };
            tree.dirs[dir][i] = Tag { nth: tree.dirs[dir][i].nth, ..tree.own(tree.dirs[dir][i].tag, typ, 1, &[value]) };
        }
    }
    tree.block(Form::block(tree.little))
}

/// Whether the block can be read.
pub fn is_sound(block: &[u8]) -> bool {
    tiff_in(block).and_then(|b| Tree::of(b, |_| false)).is_some()
}

/// Whether it says no more than any program writes for any picture: size,
/// resolution, turn, the versions of the standards, and that the samples are
/// sRGB. (One that can't be read says nothing.) The pixels say all that.
pub fn is_plain(block: &[u8]) -> bool {
    tiff_in(block).and_then(|b| Tree::of(b, |t| !of_the_file(t))).is_none_or(|tree| tree.is_plain())
}

/// The resolution it says, in pixels an inch, if it is one that can be.
pub fn resolution(block: &[u8]) -> Option<f64> {
    let tree = Tree::of(tiff_in(block)?, |t| matches!(t, X_RESOLUTION | RESOLUTION_UNIT))?;
    let of = |tag| tree.dirs[MAIN].iter().find(|t| t.tag == tag);
    let across = of(X_RESOLUTION).filter(|t| t.typ == RATIONAL && t.count == 1)?.value.bytes();
    let [a, b] = [0..4, 4..8].map(|r| number(&across[r], tree.little).unwrap_or(0) as f64);
    // (Inches where it isn't said; 1 is no unit at all, only a shape.)
    let inch = match of(RESOLUTION_UNIT).map_or(Some(2), |t| tree.number(t))? {
        2 => 1.0,
        3 => 2.54,
        _ => return None,
    };
    sane_ppi(round4(a / b * inch))
}

/// How many values it holds.
pub fn values(block: &[u8]) -> usize {
    let tree = tiff_in(block).and_then(|b| Tree::of(b, |_| true));
    tree.map_or(0, |tree| tree.dirs.iter().flatten().filter(|t| t.tag != OFFSET_SCHEMA).count())
}

/// The block without what ties the pixels to the ground: for a saved picture
/// that isn't the whole one, or lies otherwise, whatever its size.
pub fn off_the_ground(block: Vec<u8>) -> Option<Vec<u8>> {
    let mut tree = Tree::of(tiff_in(&block)?, |t| !of_the_file(t))?;
    let all = tree.dirs[MAIN].len();
    tree.dirs[MAIN].retain(|t| !on_the_ground(t.tag));
    if tree.dirs[MAIN].len() < all {
        return tree.block(Form::block(tree.little));
    }
    Some(block)
}

/// The block with what only the writer knows: the resolution (`ppi`, 0 for
/// none), and with `srgb` that the saved samples are sRGB, which ColorSpace and
/// the interoperability index say where they are there. (Without it they stay:
/// the file has the profile that they speak of.) `block` as
/// [`for_saving`] gave it; None makes a new one that holds the resolution alone,
/// as `export::jpeg` writes. None when there is nothing to say.
pub fn for_writer(block: Option<&[u8]>, ppi: f64, srgb: bool) -> Option<Vec<u8>> {
    let old = block.and_then(tiff_in).and_then(|b| Tree::of(b, |t| !of_the_file(t)));
    if old.is_none() && ppi <= 0.0 {
        return None;
    }
    let mut tree = old.unwrap_or_else(|| {
        let mut new = Tree::new(true);
        new.dirs[MAIN].push(new.own(ORIENTATION, SHORT, 1, &[1]));
        new
    });
    tree.dirs[MAIN].retain(|t| !matches!(t.tag, 0x011A | 0x011B | 0x0128));
    if ppi > 0.0 {
        // In thousandths as far as 32 bits go (export::jpeg::exif_resolution).
        let scale: u32 = if ppi * 1000.0 < 4294967296.0 { 1000 } else { 1 };
        let value = (ppi * scale as f64).round_ties_even().clamp(1.0, 4294967295.0) as u32;
        let new = [
            tree.own(0x011A, RATIONAL, 1, &[value, scale]),
            tree.own(0x011B, RATIONAL, 1, &[value, scale]),
            tree.own(0x0128, SHORT, 1, &[2]),
        ];
        tree.dirs[MAIN].try_reserve(new.len()).ok()?;
        tree.dirs[MAIN].extend(new);
    }
    if srgb {
        if let Some(i) = tree.dirs[EXIF].iter().position(|t| t.tag == 0xA001) {
            tree.dirs[EXIF][i] = tree.own(0xA001, SHORT, 1, &[1]);
        }
        for t in tree.dirs[INTEROP].iter_mut().filter(|t| t.tag == 1 && t.value.bytes().starts_with(b"R03")) {
            *t = Tag { typ: ASCII, count: 4, value: Value::Own(*b"R98\0\0\0\0\0", 4), ..*t };
        }
    }
    tree.block(Form::block(tree.little))
}

/// The block in at most `most` bytes, for a JPEG (65,527). Where it is larger
/// the maker's note is moved up, then left out, then the largest values one
/// after the other. (Of 23 cameras' RAW files 8 have a note too large for a
/// JPEG: the cameras' own JPEGs hold a shorter one.)
pub fn within(block: &[u8], most: usize) -> Option<Vec<u8>> {
    let block = tiff_in(block)?;
    if block.len() <= most {
        return copy(block);
    }
    let mut tree = Tree::of(block, |t| !of_the_file(t))?;
    let form = Form { still: false, ..Form::block(tree.little) };
    let mut len = tree.lay_out(form)?.1.len();
    if len > most {
        tree.leave_the_note();
        len = tree.lay_out(form)?.1.len();
    }
    if len > most {
        let mut sizes = Vec::new();
        sizes.try_reserve_exact(tree.dirs.iter().map(Vec::len).sum()).ok()?;
        sizes.extend(tree.dirs.iter().enumerate().flat_map(|(d, tags)| tags.iter().enumerate().map(move |(i, t)| (t.value.bytes().len(), d, i))));
        sizes.sort_unstable();
        while len > most {
            let (size, dir, i) = sizes.pop().filter(|l| l.0 > 4)?;
            tree.dirs[dir][i].typ = 0; // (no value has this one: it goes below)
            len = len.checked_sub(size)?;
        }
        tree.dirs.iter_mut().for_each(|tags| tags.retain(|t| t.typ != 0));
    }
    tree.block(form).filter(|b| b.len() <= most)
}

/// One entry of a TIFF's IFD, its value in the file's byte order (II).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TiffTag {
    pub tag: u16,
    pub kind: u16,
    pub count: u64,
    pub value: Vec<u8>,
}

/// The block as a TIFF file has it, in the file's own directories: the entries
/// for the page's IFD, and the bytes of the others, to stand at byte `at` of the
/// file (an even one). In the order II, `big` as BigTIFF has them. What the
/// writer says itself is left out: sizes, resolution, how the samples are
/// stored. With `at` right behind the header (8, or 16) a maker's note comes to
/// the offset it had.
pub fn for_tiff(block: &[u8], at: u64, big: bool) -> Option<(Vec<TiffTag>, Vec<u8>)> {
    let mut tree = Tree::of(tiff_in(block)?, |t| {
        !of_the_file(t) && !matches!(t, 0x0100 | 0x0101 | 0x011A | 0x011B | 0x0128 | 0x0213)
    })?;
    let form = Form { little: true, big, origin: usize::try_from(at).ok()?, main: false, still: true };
    let (_, data) = tree.lay_out(form)?;
    let mut tags = Vec::new();
    tags.try_reserve_exact(tree.dirs[MAIN].len()).ok()?;
    for t in &tree.dirs[MAIN] {
        let mut value = copy(t.value.bytes())?;
        if !tree.little {
            turn_round(&mut value, t.tag, t.typ);
        }
        tags.push(TiffTag { tag: t.tag, kind: t.typ, count: t.count as u64, value });
    }
    Some((tags, data))
}

/// What says how the source stored its samples, or where in the file: wrong of
/// any other file. With it goes what the other blocks and the profile say.
fn of_the_file(tag: u16) -> bool {
    matches!(tag,
        0..=0x00FF // (TIFF's own begin at FE; below are GPS's numbers, and Panasonic's of a RAW)
        | 0x0102..=0x010A // bits, compression, colour model, thresholds, fill order
        | 0x0111 | 0x0115..=0x0119 | 0x011C // strips, samples a pixel, least and greatest, planes
        | 0x0120..=0x0127 | 0x0129 // free bytes, grey response, fax; the page's number
        | 0x012D | 0x013D..=0x013F // transfer function, predictor, white point, primaries
        | 0x0140..=0x0150 | 0x0152..=0x0212 | 0x0214 // colour map, tiles, SubIFDs, inks; JPEG; YCbCr
        | 0x022F | 0x02BC | 0x83BB | 0x8649 | 0x8773 | 0x935C // XMP, IPTC, Photoshop's, the profile
        | 0x828D | 0x828E | 0x9216 | 0xA302 // colour filters, TIFF/EP's version
        | 0x8290 | 0x888A | 0xFE00 // pointers to makers' directories
        | 0xBC01..=0xBCFF // JPEG XR
    ) || of_a_dng(tag)
}

/// DNG's tags of the raw data: calibration, previews, what develops it, and
/// that this is a DNG. Not those that name the camera, lens and film reel.
fn of_a_dng(tag: u16) -> bool {
    matches!(tag, 0xC612..=0xC635 | 0xC65A..=0xC65D | 0xC68B..=0xC692 | 0xC6BF | 0xC6C5 | 0xC6F3..=0xC7FF | 0xCD00..=0xCDFF)
        && !matches!(tag, 0xC614 | 0xC615 | 0xC62F | 0xC630 | 0xC68B | 0xC763 | 0xC764 | 0xC772 | 0xC789 | 0xC7A1)
}

/// GeoTIFF's tags, and GDAL's beside them.
fn on_the_ground(tag: u16) -> bool {
    matches!(tag, 0x830E | 0x8480 | 0x8482 | 0x85D8 | 0x87AF..=0x87B1 | 0xA480 | 0xA481)
}

/// The tags of TIFF 6, EXIF 3.0, TIFF/EP and Windows that describe the picture
/// or how it was taken. Of a file's IFD0 only these are taken along: the private
/// ones belong to the file (a microscope's say where its planes are, and a
/// reader would look for them), and may say anything.
fn known(tag: u16) -> bool {
    matches!(tag,
        0x0100 | 0x0101 | 0x010D..=0x0110 | 0x0112 | 0x011A | 0x011B | 0x011D..=0x011F | 0x0128 | 0x0131 | 0x0132
        | 0x013B | 0x013C | 0x0151 | 0x4746 | 0x4749 | 0x8298 | 0x829A..=0x829D | 0x8822..=0x8835 | 0x9000..=0x9404
        | 0x9C9B..=0x9C9F | 0xA000..=0xA43F | 0xA460..=0xA462 | 0xA500 | 0xC4A5 | 0xC6D2 | 0xC6D3
        | 0xC614 | 0xC615 | 0xC62F | 0xC630 | 0xC68B | 0xC763 | 0xC764 | 0xC772 | 0xC789 | 0xC7A1)
}

/// What is a TIFF structure in `data`, after the `Exif\0\0` that some formats
/// put first.
pub(super) fn tiff_in(data: &[u8]) -> Option<&[u8]> {
    let tiff = match data.strip_prefix(b"Exif\0") {
        Some(rest) => rest.get(1..)?,
        None => data,
    };
    (tiff.starts_with(b"II*\0") || tiff.starts_with(b"MM\0*")).then_some(tiff)
}

/// The block made of a TIFF's, or a TIFF-shaped camera RAW's, directories, and
/// whether all is in it that there is to be taken along. None when they only say
/// what every TIFF says: size, resolution, turn.
///
/// `page`: where the directory of the picture lies, if it isn't IFD0.
/// `photoshops`: the TIFF structure that Photoshop's resources hold. Where the file has no
/// directory of its own for EXIF or GPS, that is it, with what the file's IFD0
/// says besides: of a tag that both have the file's own counts.
pub(super) fn of_tiff<'a>(data: &'a [u8], page: Option<u64>, photoshops: impl FnOnce() -> Option<&'a [u8]>) -> (Option<Vec<u8>>, bool) {
    let Some(mut tree) = Tree::of_page(data, page, |t| (known(t) || on_the_ground(t)) && !of_the_file(t)) else { return (None, true) };
    tree.dirs[MAIN].retain(|t| t.tag != DESCRIPTION || !is_an_arrays(t.value.bytes()));
    if tree.dirs[EXIF].is_empty() && tree.dirs[GPS].is_empty() {
        if let Some(mut whole) = photoshops().and_then(|b| Tree::of(b, |t| !of_the_file(t))) {
            let mut own = std::mem::take(&mut tree.dirs[MAIN]);
            if whole.little != tree.little {
                own.retain_mut(|t| t.turn().is_some());
            }
            whole.over |= tree.over;
            whole.dirs[MAIN].retain(|t| own.iter().all(|o| o.tag != t.tag));
            match whole.dirs[MAIN].try_reserve(own.len()) {
                Ok(()) => whole.dirs[MAIN].extend(own),
                Err(_) => whole.over = true,
            }
            tree = whole;
        }
    }
    tree.of_a_file()
}

/// Whether ImageDescription says how the file's pages make up an array, as some
/// programs have it there: that is of the file.
fn is_an_arrays(text: &[u8]) -> bool {
    text.starts_with(b"{\"shape\"") || text.starts_with(b"ImageJ=") || text[..text.len().min(512)].windows(5).any(|w| w == b"<OME ")
}

/// The block made of the four a Canon CR3 has: IFD0, the EXIF directory, the
/// maker's note and the GPS one, each a TIFF structure by itself. The note's
/// offsets count from its own structure's start, so it comes to where it lay in
/// that, before everything else. With it, whether all is in it, as `of_tiff` says it.
pub(super) fn of_cr3(parts: [Option<&[u8]>; 4]) -> (Option<Vec<u8>>, bool) {
    of_parts(parts).map_or((None, true), Tree::of_a_file)
}

fn of_parts(parts: [Option<&[u8]>; 4]) -> Option<Tree<'_>> {
    let [main, exif, note, gps] = parts.map(|p| File::open(p?));
    let main = main?;
    let mut tree = Tree::new(main.little);
    let mut room = Allowed { left: MAX_BLOCK, over: false };
    tree.dirs[MAIN] = main.dir(main.first, &mut room, &|t| known(t) && !of_the_file(t))?;
    let same = |f: &File| f.little == main.little;
    if let Some(f) = exif.filter(same) {
        tree.dirs[EXIF] = f.dir(f.first, &mut room, &|t| !of_the_file(t) && !SUB_IFD.contains(&t) && t != NOTE).unwrap_or_default();
    }
    if let Some(f) = gps.filter(same) {
        tree.dirs[GPS] = f.dir(f.first, &mut room, &|t| t < 0x1000).unwrap_or_default();
    }
    if let Some(f) = note.filter(same) {
        let at = usize::try_from(f.first).ok()?;
        if let Some(bytes) = f.data.get(at..).filter(|b| at >= 8 && b.len() > 4) {
            tree.dirs[EXIF].try_reserve(1).ok()?;
            tree.dirs[EXIF].push(Tag { tag: NOTE, typ: UNDEFINED, count: u32::try_from(bytes.len()).ok()?, nth: 0, value: Value::At(bytes) });
            tree.note = Some(at);
        }
    }
    tree.over = room.over;
    Some(tree)
}

/// The value of `tag` in IFD0 of a TIFF, or in the directory at `page`, and its type.
pub(super) fn value_of(data: &[u8], page: Option<u64>, tag: u16) -> Option<(u16, &[u8])> {
    let file = File::open(data)?;
    let entry = file.entries(page.unwrap_or(file.first))?.find(|e| e.tag == tag)?;
    Some((entry.typ, file.value(&entry)?))
}

/// A value: bytes of the source, or up to 8 of its own.
#[derive(Clone, Copy)]
enum Value<'a> {
    At(&'a [u8]),
    Own([u8; 8], u8),
}

impl Value<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Value::At(b) => b,
            Value::Own(b, n) => &b[..*n as usize],
        }
    }
}

/// One entry of a directory. `nth`: where it stood, so that of two with one
/// number the first stays the first.
#[derive(Clone, Copy)]
struct Tag<'a> {
    tag: u16,
    typ: u16,
    count: u32,
    nth: u16,
    value: Value<'a>,
}

impl Tag<'_> {
    /// Its value turned into the other byte order. None for numbers of more than 8 bytes
    /// in all: IFD0 has some of a map's ground alone.
    fn turn(&mut self) -> Option<()> {
        if width(self.typ)? > 1 {
            let (mut own, n) = ([0; 8], self.value.bytes().len());
            own.get_mut(..n)?.copy_from_slice(self.value.bytes());
            turn_round(&mut own[..n], self.tag, self.typ);
            self.value = Value::Own(own, n as u8);
        }
        Some(())
    }
}

/// How many bytes the values may still take, so that a thousand entries can't
/// each name the same megabytes, and whether one was longer than that.
struct Allowed {
    left: usize,
    over: bool,
}

/// An entry as it stands in a file: its value, or where that is, in `field`.
struct Entry<'a> {
    tag: u16,
    typ: u16,
    count: u64,
    field: &'a [u8],
}

/// Bytes of one value of `typ`; None for a type no reader of EXIF knows. (129
/// is EXIF 3.0's UTF-8; 13, a directory's offset, is followed or worthless.)
fn width(typ: u16) -> Option<u64> {
    Some(match typ {
        1 | 2 | 6 | 7 | 129 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 => 8,
        _ => return None,
    })
}

/// Turn `value`, `tag`'s and of type `typ`, into the other byte order. (UserComment,
/// GPSProcessingMethod and GPSAreaInformation name the letters they are written in; those
/// of two bytes are taken to stand in the block's order.)
fn turn_round(value: &mut [u8], tag: u16, typ: u16) {
    let (from, unit) = match (typ, tag) {
        (3 | 8, _) => (0, 2),
        (4 | 5 | 9 | 10 | 11, _) => (0, 4),
        (12, _) => (0, 8),
        (UNDEFINED, 0x9286 | 0x001B | 0x001C) if value.starts_with(b"UNICODE\0") => (8, 2),
        _ => return,
    };
    value[from..].chunks_exact_mut(unit).for_each(|v| v.reverse());
}

/// The number that `bytes`, up to 8 of them, are.
fn number(bytes: &[u8], little: bool) -> Option<u64> {
    let mut b = [0; 8];
    if little {
        b.get_mut(..bytes.len())?.copy_from_slice(bytes);
        Some(u64::from_le_bytes(b))
    } else {
        b.get_mut(8usize.checked_sub(bytes.len())?..)?.copy_from_slice(bytes);
        Some(u64::from_be_bytes(b))
    }
}

/// `v` as `n` bytes (2, 4 or 8), the first ones of the answer.
fn bytes_of(v: u64, n: usize, little: bool) -> [u8; 8] {
    if little {
        v.to_le_bytes()
    } else {
        (v << (64 - 8 * n)).to_be_bytes()
    }
}

/// A TIFF structure: classic, BigTIFF, a camera's or JPEG XR's.
#[derive(Clone, Copy)]
struct File<'a> {
    data: &'a [u8],
    little: bool,
    big: bool,
    /// Where IFD0 is.
    first: u64,
}

impl<'a> File<'a> {
    fn open(data: &'a [u8]) -> Option<File<'a>> {
        let little = match data.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let mut file = File { data, little, big: false, first: 0 };
        match file.number(data.get(2..4)?)? {
            // (Olympus' two, Panasonic's and JPEG XR's.)
            42 | 0x4F52 | 0x5352 | 0x55 | 0x1BC => file.first = file.number(data.get(4..8)?)?,
            43 => {
                file.big = true;
                file.first = file.number(data.get(8..16)?)?;
            }
            _ => return None,
        }
        Some(file)
    }

    fn number(&self, bytes: &[u8]) -> Option<u64> {
        number(bytes, self.little)
    }

    /// The directory at `at` as it stands in the file.
    fn table(&self, at: u64) -> Option<&'a [u8]> {
        let (head, entry) = if self.big { (8, 20) } else { (2, 12) };
        let at = usize::try_from(at).ok().filter(|&a| a >= 8)?;
        let start = at.checked_add(head)?;
        let count = self.number(self.data.get(at..start)?)?;
        if count > MAX_TAGS as u64 {
            return None;
        }
        // (Cut off by the end of the file: what is there.)
        let end = start.checked_add(count as usize * entry)?.min(self.data.len());
        self.data.get(start..end)
    }

    fn entries(&self, at: u64) -> Option<impl Iterator<Item = Entry<'a>> + use<'a>> {
        let file = *self;
        let (entry, inline) = if self.big { (20, 8) } else { (12, 4) };
        Some(self.table(at)?.chunks_exact(entry).filter_map(move |e| {
            let (head, field) = e.split_at(entry - inline);
            let number = |r: Range<usize>| file.number(&head[r]);
            Some(Entry { tag: number(0..2)? as u16, typ: number(2..4)? as u16, count: number(4..head.len())?, field })
        }))
    }

    /// An entry's value; None when it lies outside the file, or its type isn't known.
    fn value(&self, e: &Entry<'a>) -> Option<&'a [u8]> {
        let size = usize::try_from(e.count.checked_mul(width(e.typ)?)?).ok()?;
        if size <= e.field.len() {
            return e.field.get(..size);
        }
        let at = usize::try_from(self.number(e.field)?).ok()?;
        self.data.get(at..at.checked_add(size)?)
    }

    /// Where the entry `tag` of the directory at `at` leads.
    fn leads(&self, at: u64, tag: u16) -> Option<u64> {
        let e = self.entries(at)?.find(|e| e.tag == tag && e.count == 1 && matches!(e.typ, 4 | 13 | 16 | 18))?;
        self.number(if e.typ < 16 { e.field.get(..4)? } else { e.field })
    }

    /// The tags at `at` that `keep` names, but for one that is too large for `room`.
    fn dir(&self, at: u64, room: &mut Allowed, keep: &dyn Fn(u16) -> bool) -> Option<Vec<Tag<'a>>> {
        let mut tags = Vec::new();
        tags.try_reserve_exact(self.entries(at)?.count()).ok()?;
        for (nth, e) in self.entries(at)?.enumerate().filter(|(_, e)| keep(e.tag)) {
            let (Some(value), Ok(count)) = (self.value(&e), u32::try_from(e.count)) else { continue };
            if value.len() > room.left {
                room.over |= e.tag != DESCRIPTION || !is_an_arrays(value);
                continue;
            }
            room.left -= value.len();
            tags.push(Tag { tag: e.tag, typ: e.typ, count, nth: nth as u16, value: Value::At(value) });
        }
        Some(tags)
    }
}

/// How directories are laid out.
#[derive(Clone, Copy)]
struct Form {
    little: bool,
    /// As BigTIFF has them.
    big: bool,
    /// Where in the file the first byte will stand.
    origin: usize,
    /// IFD0 is among them, and 8 bytes for the header before it.
    main: bool,
    /// The maker's note stays where it was, if it can.
    still: bool,
}

impl Form {
    fn block(little: bool) -> Form {
        Form { little, big: false, origin: 0, main: true, still: true }
    }

    /// The first byte that is free.
    fn start(&self) -> usize {
        self.origin + if self.main { 8 } else { 0 }
    }
}

/// The places still free: before the note, and behind it (or the only one).
struct Room {
    before: Range<usize>,
    behind: usize,
}

impl Room {
    /// `n` bytes from an even place.
    fn take(&mut self, n: usize) -> Option<usize> {
        let at = self.before.start.next_multiple_of(2);
        if at.checked_add(n)? <= self.before.end {
            self.before.start = at + n;
            return Some(at);
        }
        let at = self.behind.checked_next_multiple_of(2)?;
        self.behind = at.checked_add(n)?;
        Some(at)
    }
}

/// A block's directories.
struct Tree<'a> {
    little: bool,
    dirs: [Vec<Tag<'a>>; 4],
    /// Where the maker's note was, when there is one.
    note: Option<usize>,
    /// How far it had been moved before that (OffsetSchema).
    moved: u32,
    /// The GPS directory's own bytes in the source.
    gps: &'a [u8],
    /// A value isn't among them because it was too long.
    over: bool,
}

impl<'a> Tree<'a> {
    fn new(little: bool) -> Tree<'a> {
        Tree { little, dirs: Default::default(), note: None, moved: 0, gps: &[], over: false }
    }

    /// The directories of a TIFF structure, of IFD0 the tags `keep` names. IFD0
    /// must be readable. No directory leads back to one read before, so no
    /// chain of them has an end to look for.
    fn of(data: &'a [u8], keep: fn(u16) -> bool) -> Option<Tree<'a>> {
        Tree::of_page(data, None, keep)
    }

    /// `of`, with the directory at `page` in place of IFD0.
    fn of_page(data: &'a [u8], page: Option<u64>, keep: fn(u16) -> bool) -> Option<Tree<'a>> {
        let file = File::open(data)?;
        let mut tree = Tree::new(file.little);
        let mut room = Allowed { left: data.len().min(MAX_BLOCK), over: false };
        let main = page.unwrap_or(file.first);
        tree.dirs[MAIN] = file.dir(main, &mut room, &|t| keep(t) && !SUB_IFD.contains(&t) && t != NOTE)?;
        let exif = file.leads(main, SUB_IFD[EXIF]).filter(|&at| at != main);
        // (Some programs put the GPS directory's pointer in the EXIF one.)
        let gps = file.leads(main, SUB_IFD[GPS]).or_else(|| file.leads(exif?, SUB_IFD[GPS]));
        let gps = gps.filter(|&at| at != main && Some(at) != exif);
        let interop = exif.and_then(|at| file.leads(at, SUB_IFD[INTEROP]));
        let interop = interop.filter(|&at| at != main && Some(at) != exif && Some(at) != gps);
        if let Some(at) = exif {
            tree.dirs[EXIF] = file.dir(at, &mut room, &|t| !of_the_file(t) && !SUB_IFD.contains(&t)).unwrap_or_default();
            tree.note = tree.the_note().map(|b| b.as_ptr() as usize - data.as_ptr() as usize);
            tree.moved = tree.dirs[EXIF].iter().find(|t| t.tag == OFFSET_SCHEMA).and_then(|t| tree.number(t)).unwrap_or(0);
        }
        if let Some(at) = gps {
            tree.dirs[GPS] = file.dir(at, &mut room, &|t| t < 0x1000).unwrap_or_default();
            tree.gps = file.table(at).unwrap_or_default();
        }
        if let Some(at) = interop {
            // (Others are no tags of it, but of the GPS directory, or lead somewhere.)
            tree.dirs[INTEROP] = file.dir(at, &mut room, &|t| matches!(t, 1 | 2 | 0x1000..=0x1FFF)).unwrap_or_default();
            tree.dirs[INTEROP].retain(|t| t.tag > 2 || t.value.bytes().len() <= 4);
        }
        tree.over = room.over;
        Some(tree)
    }

    /// Without the GPS directory, the maker's note, and whatever isn't known to say
    /// something else than the place. In a damaged block a value may reach over
    /// the coordinates: it goes too.
    fn leave_the_place(&mut self) {
        let span = |b: &[u8]| {
            let at = b.as_ptr() as usize;
            at..at + b.len()
        };
        let table = span(self.gps);
        let [main, exif, gps, interop] = &mut self.dirs;
        for tags in [main, exif, interop] {
            tags.retain(|t| {
                let Value::At(value) = t.value else { return true };
                let value = span(value);
                let over = |r: &Range<usize>| value.start < r.end && r.start < value.end;
                (known(t.tag) || t.tag == 0x0213 || t.tag < 3 || (0x1000..0x1003).contains(&t.tag))
                    && t.tag != NOTE
                    && !OPAQUE.contains(&t.tag)
                    && !over(&table)
                    && !gps.iter().any(|g| over(&span(g.value.bytes())))
            });
        }
        gps.clear();
        self.note = None;
    }

    fn leave_the_note(&mut self) {
        self.dirs[EXIF].retain(|t| t.tag != NOTE && t.tag != OFFSET_SCHEMA);
        self.note = None;
    }

    /// The maker's note, when it doesn't fit its entry.
    fn the_note(&self) -> Option<&[u8]> {
        self.dirs[EXIF].iter().find(|t| t.tag == NOTE).map(|t| t.value.bytes()).filter(|b| b.len() > 4)
    }

    /// A tag of its own, of SHORTs or 32-bit numbers.
    fn own(&self, tag: u16, typ: u16, count: u32, values: &[u32]) -> Tag<'a> {
        let n = if typ == SHORT { 2 } else { 4 };
        let mut own = [0; 8];
        for (to, &v) in own.chunks_exact_mut(n).zip(values) {
            to.copy_from_slice(&bytes_of(v as u64, n, self.little)[..n]);
        }
        Tag { tag, typ, count, nth: 0, value: Value::Own(own, (n * values.len()) as u8) }
    }

    /// The one whole number a tag holds.
    fn number(&self, t: &Tag) -> Option<u32> {
        let v = number(t.value.bytes(), self.little).filter(|_| t.count == 1 && matches!(t.typ, SHORT | LONG | SLONG))?;
        Some(v as u32)
    }

    /// The block of a whole file's directories, and whether all of them is in it. (A note
    /// that holds a preview isn't missed.)
    fn of_a_file(mut self) -> (Option<Vec<u8>>, bool) {
        if self.the_note().is_some_and(|b| b.len() > MAX_NOTE) {
            self.leave_the_note();
        }
        if self.is_plain() {
            return (None, !self.over);
        }
        let block = self.block(Form::block(self.little));
        let all = !self.over && block.is_some();
        (block, all)
    }

    /// (See the function of this name.)
    fn is_plain(&self) -> bool {
        self.dirs.iter().enumerate().flat_map(|(dir, tags)| tags.iter().map(move |t| (dir, t))).all(|(dir, t)| match (dir, t.tag) {
            (MAIN, 0x0100 | 0x0101 | ORIENTATION | 0x011A | 0x011B | 0x0128 | 0x0213) => true,
            (MAIN | EXIF, tag) if SUB_IFD.contains(&tag) => true,
            // (Of ColorSpace the profile, or its absence, says more: `for_writer`.)
            (EXIF, 0x9000 | 0x9101 | 0xA000..=0xA003) | (GPS, 0) | (INTEROP, 2..) => true,
            (INTEROP, 1) => t.value.bytes().starts_with(b"R98"),
            _ => false,
        })
    }

    /// The block's bytes; None when nothing is left.
    fn block(&mut self, form: Form) -> Option<Vec<u8>> {
        if self.dirs.iter().all(|d| d.is_empty()) {
            return None;
        }
        let (dirs, mut out) = self.lay_out(form)?;
        out.get_mut(..4)?.copy_from_slice(if form.little { b"II*\0" } else { b"MM\0*" });
        out.get_mut(4..8)?.copy_from_slice(&bytes_of(dirs[MAIN] as u64, 4, form.little)[..4]);
        Some(out)
    }

    /// The directories' bytes, and where in the file each one stands.
    fn lay_out(&mut self, form: Form) -> Option<([usize; 4], Vec<u8>)> {
        // (The first two of these lead from IFD0, which may be written by others.)
        const WAYS: [(usize, usize); 3] = [(MAIN, EXIF), (MAIN, GPS), (EXIF, INTEROP)];
        for (from, to) in WAYS {
            self.dirs[from].retain(|t| t.tag != SUB_IFD[to]);
            if !self.dirs[to].is_empty() {
                let way = self.own(SUB_IFD[to], LONG, 1, &[0]);
                self.dirs[from].try_reserve(1).ok()?;
                self.dirs[from].push(way);
            }
        }
        let still = self.stays_at(form);
        let moves = self.note.filter(|_| still.is_none() && !self.the_note().is_some_and(counts_from_itself));
        if moves.is_some() {
            self.dirs[EXIF].retain(|t| t.tag != OFFSET_SCHEMA);
            self.dirs[EXIF].try_reserve(1).ok()?;
            self.dirs[EXIF].push(self.own(OFFSET_SCHEMA, SLONG, 1, &[0]));
        }
        for dir in &mut self.dirs {
            dir.sort_unstable_by_key(|t| (t.tag, t.nth));
        }
        let laid = self.lay(form, still, None)?;
        for (from, to) in WAYS {
            let way = self.own(SUB_IFD[to], LONG, 1, &[u32::try_from(laid.dirs[to]).ok()?]);
            self.dirs[from].iter_mut().filter(|t| t.tag == SUB_IFD[to]).for_each(|t| *t = way);
        }
        if let Some(was) = moves {
            let by = self.own(OFFSET_SCHEMA, SLONG, 1, &[self.moved.wrapping_add(laid.note as u32).wrapping_sub(was as u32)]);
            self.dirs[EXIF].iter_mut().filter(|t| t.tag == OFFSET_SCHEMA).for_each(|t| *t = by);
        }
        let len = laid.end.checked_sub(form.origin).filter(|&n| n <= MAX_BLOCK)?;
        let mut out = Vec::new();
        out.try_reserve_exact(len).ok()?;
        out.resize(len, 0);
        self.lay(form, still, Some(&mut out))?;
        Some((laid.dirs, out))
    }

    /// The offset the note stays at, if it does.
    fn stays_at(&self, form: Form) -> Option<usize> {
        let at = self.note.filter(|&at| form.still && at >= form.start() && at <= NOTE_FAR)?;
        let note = self.the_note()?;
        if counts_from_itself(note) && at > GAP {
            let others = self.lay(form, None, None)?.end - note.len();
            if others.saturating_add(GAP) < at {
                return None;
            }
        }
        Some(at)
    }

    /// Give every directory and value its place, and write them to `out` where
    /// there is one. `still`: where the maker's note stays; else it comes last.
    fn lay(&self, form: Form, still: Option<usize>, mut out: Option<&mut [u8]>) -> Option<Laid> {
        let (head, entry, inline) = if form.big { (8, 20, 8) } else { (2, 12, 4) };
        let mut room = match still {
            Some(at) => Room { before: form.start()..at, behind: at.checked_add(self.the_note()?.len())? },
            None => Room { before: 0..0, behind: form.start() },
        };
        let mut put = |at: usize, bytes: &[u8], tag: u16, typ: u16| -> Option<()> {
            if let Some(out) = &mut out {
                let at = at.checked_sub(form.origin)?;
                let to = out.get_mut(at..at.checked_add(bytes.len())?)?;
                to.copy_from_slice(bytes);
                if self.little != form.little {
                    turn_round(to, tag, typ);
                }
            }
            Some(())
        };
        let bytes = |v: usize, n: usize| bytes_of(v as u64, n, form.little);
        let mut laid = Laid { dirs: [0; 4], note: 0, end: 0 };
        let mut note = None;
        for (dir, tags) in self.dirs.iter().enumerate().filter(|(d, tags)| !tags.is_empty() && (form.main || *d != MAIN)) {
            let table = room.take(head + tags.len() * entry + inline)?;
            laid.dirs[dir] = table;
            put(table, &bytes(tags.len(), head)[..head], 0, 0)?;
            for (i, t) in tags.iter().enumerate() {
                let at = table + head + i * entry;
                let field = at + entry - inline;
                put(at, &bytes(t.tag as usize, 2)[..2], 0, 0)?;
                put(at + 2, &bytes(t.typ as usize, 2)[..2], 0, 0)?;
                put(at + 4, &bytes(t.count as usize, inline)[..inline], 0, 0)?;
                let value = t.value.bytes();
                if value.len() <= inline {
                    put(field, value, t.tag, t.typ)?;
                } else if t.tag == NOTE && note.is_none() {
                    note = Some((field, value));
                } else {
                    let to = room.take(value.len())?;
                    put(field, &bytes(to, inline)[..inline], 0, 0)?;
                    put(to, value, t.tag, t.typ)?;
                }
            }
        }
        if let Some((field, value)) = note {
            laid.note = match still {
                Some(at) => at,
                None => room.take(value.len())?,
            };
            put(field, &bytes(laid.note, inline)[..inline], 0, 0)?;
            put(laid.note, value, NOTE, UNDEFINED)?;
        }
        laid.end = room.behind;
        Some(laid)
    }
}

/// Where in the file everything stands, and ends.
struct Laid {
    dirs: [usize; 4],
    note: usize,
    end: usize,
}

/// A maker's note whose offsets count from its own start, so that any place
/// does: Nikon's (since 2000), Apple's, Olympus' and OM System's, Fujifilm's and Pentax's.
fn counts_from_itself(note: &[u8]) -> bool {
    [&b"Nikon\0\x02"[..], b"Apple iOS\0", b"OLYMPUS\0", b"OM SYSTEM\0", b"FUJIFILM", b"PENTAX \0"].iter().any(|m| note.starts_with(m))
}
