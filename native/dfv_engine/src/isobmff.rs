//! The boxes of the HEIF family (ISO/IEC 14496-12 and 23008-12): HEIC and
//! AVIF (PHASE5_DESIGN 4.1). One parser for both: `ftyp`; `meta` with
//! `hdlr`, `pitm`, `iinf`, `iloc`, `iref`, `idat`; `iprp` (`ipco`, `ipma`)
//! with the properties `ispe`, `pixi`, `colr` (`nclx`, `prof`, `rICC`),
//! `irot`, `imir`, `clap`, `av1C`, `a1op`, `lsel`, `hvcC` and `auxC`; and
//! `grid` items.
//!
//! It reads the boxes only, never a coded picture. Every box inside `meta`
//! is checked to lie inside its parent and every field inside its box; any
//! box that does not gives [`Bad`], whose words say which. What the caller
//! makes of that is its own rule: the HEIC reader leaves such a file to
//! Windows' codec, which decides as it does in Python (`small/wic.rs`).
//!
//! The top level is walked as libheif walks it (the libheif inside Python's
//! libvips 8.18.8, measured 2026-12-20 on edited copies of photo.heic; the
//! profile Python shows comes from it, PHASE5_DESIGN 4.2): `ftyp` first;
//! then box by box, keeping the last `meta`, which alone is read. Before a
//! `meta` has been found, a box cut short, running past the end of the file,
//! or running to it (size 0) makes the file [`Bad`]; after one, the walk
//! just stops there, so trailing bytes or a cut last box keep the profile.
//! (AVIF is Python's libavif's to read, which takes an only `meta` that runs
//! to the end of the file: [`Heif::parse_avif`].)
//! Unlike there, a second `ftyp` ends the file: what follows is another one, a
//! film mostly; and Samsung's trailer isn't damage.
//! A `meta` that is cut short is always Bad. Whatever was wrong or unusual
//! outside `meta` is kept in [`Heif::outside_meta`].
//!
//! libheif's security limits are kept too, so that a small file cannot make
//! the parser allocate much more than its own size (but more items than
//! libheif takes): at most [`MAX_ITEMS`] items, [`MAX_EXTENTS`] extents per item, [`MAX_CHILDREN`]
//! boxes in `meta`, `iprp` and `ipco`; and an item's joined data is never
//! longer than what it lies in ([`Heif::item_data`]). An `iref` reference
//! to no item is Bad as well (libheif refuses the file).
//!
//! A sequence (`avis`) has its pictures in tracks instead: [`tracks`] gives
//! each track's first picture (P5-3), [`Samples`] all of them (P6-F8b).
//!
//! And the writer of AVIF export (P5-11): [`still_av1`].

use std::collections::HashMap;
use std::fmt;
use std::ops::Range;

use crate::error::Error;
use crate::messages;
use crate::room::had;

/// The most items `iinf` may list. libheif's limit is 1000 ("iinf box contains
/// 1001 items, which exceeds the security limit of 1000 items", measured
/// 2026-12-20), and Python shows a file with more with no profile. That is a
/// picture of 262 megapixels in an iPhone's tiles of 512 x 512, so since
/// 2026-12-25 (P6-F20b) it is what 600 of them need in tiles of 256 x 256, twice.
pub const MAX_ITEMS: usize = 20_000;

/// libheif's limit on one item's extents in `iloc` ("Number of extents in
/// iloc box (33) exceeds security limit (32)", measured 2026-12-20). Here it
/// is checked on every `iloc` entry, before its extents are kept.
pub const MAX_EXTENTS: usize = 32;

/// libheif's limit on the boxes inside `meta`, `iprp` and `ipco`, as it
/// counts them: 101 pass and 102 are refused ("Maximum number of child
/// boxes (100) in 'ipco' box exceeded", measured 2026-12-20 on each of the
/// three). `iref` has no such limit (1000 references passed).
pub const MAX_CHILDREN: usize = 101;

/// Why a file's boxes can't be read: the box and what is wrong with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bad(pub String);

impl fmt::Display for Bad {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn bad<T>(why: impl Into<String>) -> Result<T, Bad> {
    Err(Bad(why.into()))
}

/// A four-character code.
pub type FourCc = [u8; 4];

fn name(kind: &FourCc) -> String {
    kind.iter().map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' }).collect()
}

/// One box: its type and where its body lies in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    kind: FourCc,
    /// The body: after the size, type (and 64-bit size) fields.
    start: usize,
    end: usize,
}

/// The header of the box at `at` in `data[..end]`: its type, the length of
/// the header, and its size (None for size 0: "to the end of its parent").
fn header(data: &[u8], at: usize, end: usize) -> Result<(FourCc, usize, Option<u64>), Bad> {
    if end - at < 8 {
        return bad(format!("a box header at byte {at} is cut short"));
    }
    let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as u64;
    let kind: FourCc = data[at + 4..at + 8].try_into().unwrap();
    let (size, head) = match size {
        0 => (None, 8usize),
        1 => {
            if end - at < 16 {
                return bad(format!("the 64-bit size of box '{}' at byte {at} is cut short", name(&kind)));
            }
            (Some(u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap())), 16)
        }
        s => (Some(s), 8),
    };
    let head = if kind == *b"uuid" { head + 16 } else { head };
    Ok((kind, head, size))
}

/// The box at `at` in `data[..end]`, checked to lie inside it.
fn one_box(data: &[u8], at: usize, end: usize) -> Result<Span, Bad> {
    let (kind, head, size) = header(data, at, end)?;
    let size = size.unwrap_or((end - at) as u64);
    if size < head as u64 || size > (end - at) as u64 {
        return bad(format!("box '{}' at byte {at} runs past its parent", name(&kind)));
    }
    Ok(Span { kind, start: at + head, end: at + size as usize })
}

/// The boxes of `data[start..end]`, each checked to lie inside it.
fn boxes(data: &[u8], start: usize, end: usize) -> Result<Vec<Span>, Bad> {
    let mut out = Vec::new();
    let mut at = start;
    while at < end {
        let span = one_box(data, at, end)?;
        out.push(span);
        at = span.end;
    }
    Ok(out)
}

/// The boxes of `parent`'s body from `start`, at most [`MAX_CHILDREN`] of
/// them (libheif's limit for `meta`, `iprp` and `ipco`).
fn children(data: &[u8], start: usize, parent: Span) -> Result<Vec<Span>, Bad> {
    let mut out = Vec::new();
    let mut at = start;
    while at < parent.end {
        if out.len() == MAX_CHILDREN {
            return bad(format!("'{}' holds more than {MAX_CHILDREN} boxes (libheif's limit)", name(&parent.kind)));
        }
        let span = one_box(data, at, parent.end)?;
        out.push(span);
        at = span.end;
    }
    Ok(out)
}

/// A cursor over one box's body: every read is checked against its end.
struct Body<'a> {
    data: &'a [u8],
    at: usize,
    end: usize,
    kind: FourCc,
}

impl<'a> Body<'a> {
    fn new(data: &'a [u8], span: Span) -> Body<'a> {
        Body { data, at: span.start, end: span.end, kind: span.kind }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Bad> {
        if self.end - self.at < n {
            return bad(format!("box '{}' is too short for its fields", name(&self.kind)));
        }
        let s = &self.data[self.at..self.at + n];
        self.at += n;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8, Bad> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Bad> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, Bad> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    /// A big-endian number of `n` bytes (0, 4 or 8; 0 gives 0).
    fn sized(&mut self, n: usize) -> Result<u64, Bad> {
        Ok(match n {
            0 => 0,
            4 => self.u32()? as u64,
            8 => u64::from_be_bytes(self.take(8)?.try_into().unwrap()),
            _ => return bad(format!("box '{}' has a field of {n} bytes", name(&self.kind))),
        })
    }

    fn fourcc(&mut self) -> Result<FourCc, Bad> {
        Ok(self.take(4)?.try_into().unwrap())
    }

    /// A FullBox's version and flags.
    fn full(&mut self) -> Result<(u8, u32), Bad> {
        let v = self.u32()?;
        Ok(((v >> 24) as u8, v & 0xFF_FFFF))
    }

    /// A string ended by a zero byte (or by the box's end).
    fn cstr(&mut self) -> Result<String, Bad> {
        let rest = &self.data[self.at..self.end];
        let n = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        let s = String::from_utf8_lossy(&rest[..n]).into_owned();
        self.at += (n + 1).min(rest.len());
        Ok(s)
    }

    fn rest(&self) -> (usize, usize) {
        (self.at, self.end - self.at)
    }
}

/// A colour property (`colr`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Colour {
    /// `nclx`: the coding-independent code points (ISO/IEC 23091-2).
    Nclx { primaries: u16, transfer: u16, matrix: u16, full_range: bool },
    /// `prof` (or `rICC`, `restricted`): an ICC profile, `len` bytes at `at`.
    Icc { restricted: bool, at: usize, len: usize },
    /// Another colour type, not read.
    Other(FourCc),
}

/// What of an `nclx` says how YCbCr becomes RGB ([`Heif::nclx`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nclx {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

/// What an `hvcC` box says of its HEVC stream (HEVCDecoderConfigurationRecord).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HvcC {
    /// 0 monochrome, 1 4:2:0, 2 4:2:2, 3 4:4:4.
    pub chroma_format: u8,
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
    /// Bytes of each NAL unit's length field in the item's data (1, 2 or 4).
    pub length_size: u8,
    /// The parameter-set NAL units (VPS, SPS, PPS, SEI), each `(at, len)`.
    pub nal_units: Vec<(usize, usize)>,
}

/// One item property (`ipco`'s boxes, numbered from 1 in `ipma`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Property {
    /// Width and height of the coded picture.
    Ispe { width: u32, height: u32 },
    /// Bits per channel.
    Pixi(Vec<u8>),
    Colr(Colour),
    /// Turned anticlockwise by `angle * 90` degrees.
    Irot(u8),
    /// Mirrored; the axis as stored.
    Imir(u8),
    /// Clean aperture: width, height and the centre's offsets, as fractions.
    Clap { width: (u32, u32), height: (u32, u32), horiz_off: (i32, u32), vert_off: (i32, u32) },
    /// The AV1 configuration record, `len` bytes at `at`.
    Av1C { at: usize, len: usize },
    /// The operating point of an AV1 stream to decode (`a1op`).
    A1op(u8),
    /// The layer of a picture in layers to show (`lsel`), 0xFFFF for none.
    Lsel(u16),
    HvcC(HvcC),
    /// An auxiliary picture's type (`urn:mpeg:hevc:2015:auxid:1`: alpha).
    AuxC { urn: String },
    /// Any other property, by its type.
    Other(FourCc),
}

/// One item (`iinf` and `iloc`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: u32,
    /// `hvc1`, `av01`, `grid`, `Exif`, `mime` ...; zero for an old `infe`.
    pub kind: FourCc,
    pub hidden: bool,
    /// `iloc`'s construction method: 0 the file, 1 `idat`, 2 another item.
    pub method: u8,
    /// `iloc`'s data reference: 0 this file.
    pub data_reference: u16,
    /// Where its data lies: (offset, length), from the file's start (method
    /// 0) or `idat`'s body (method 1). Length 0: to the end.
    pub extents: Vec<(u64, u64)>,
}

/// A grid item's layout (ImageGrid).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grid {
    pub rows: u32,
    pub columns: u32,
    pub width: u32,
    pub height: u32,
}

/// An `iref` entry: `from` refers to each of `to` with a reference of `kind`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub kind: FourCc,
    pub from: u32,
    pub to: Vec<u32>,
}

/// A HEIF file's boxes, as far as a reader needs them.
#[derive(Clone, Debug, PartialEq)]
pub struct Heif<'a> {
    data: &'a [u8],
    /// `ftyp`'s major brand, then its compatible brands.
    pub brands: Vec<FourCc>,
    /// `hdlr`'s handler type (`pict` for a picture).
    pub handler: FourCc,
    /// `pitm`, when the file has one.
    pub primary: Option<u32>,
    pub items: Vec<Item>,
    /// Where each item ID is in `items`.
    index: HashMap<u32, usize>,
    /// `ipco`'s properties in order (`ipma` index 1 is `properties[0]`).
    pub properties: Vec<Property>,
    /// `ipma`: each listed item's properties, `(essential, index)` in order.
    associations: HashMap<u32, Vec<(bool, u16)>>,
    pub references: Vec<Reference>,
    /// `idat`'s body, when there is one.
    idat: Option<(usize, usize)>,
    /// `ipco`'s.
    ipco: (usize, usize),
    /// What is wrong or unusual among the top-level boxes, outside the
    /// `meta` read: a box after it cut short or running past the end of the
    /// file, bytes too few for a box, or more than one `meta`. libheif reads
    /// such a file (its profile counts); a reader that needs the rest of
    /// the file to be as the boxes describe it checks this first.
    pub outside_meta: Option<Bad>,
}

/// The alpha URNs of `auxC` (HEVC and MPEG-B).
pub const ALPHA_URNS: [&str; 2] = ["urn:mpeg:hevc:2015:auxid:1", "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha"];

impl<'a> Heif<'a> {
    /// The boxes of the file `data`: `ftyp` first, then the top level as
    /// libheif walks it (the module's notes), and the last `meta` read.
    pub fn parse(data: &'a [u8]) -> Result<Heif<'a>, Bad> {
        Heif::walk(data, false)
    }

    /// [`Heif::parse`] for AVIF: a `meta` of size 0, the first, is read to
    /// the end of the file, as libavif reads it.
    pub fn parse_avif(data: &'a [u8]) -> Result<Heif<'a>, Bad> {
        Heif::walk(data, true)
    }

    fn walk(data: &'a [u8], open_meta: bool) -> Result<Heif<'a>, Bad> {
        let end = data.len();
        let ftyp = match header(data, 0, end) {
            Ok((kind, _, _)) if kind == *b"ftyp" => one_box(data, 0, end)?,
            _ => return bad("the file does not start with an 'ftyp' box"),
        };
        let mut brands = Vec::new();
        let mut b = Body::new(data, ftyp);
        brands.push(b.fourcc()?);
        b.u32()?; // minor version
        while b.end - b.at >= 4 {
            brands.push(b.fourcc()?);
        }
        let mut meta: Option<Span> = None;
        let mut metas = 0;
        let mut outside = None;
        let mut at = ftyp.end;
        while at < end {
            let (kind, head, size) = match header(data, at, end) {
                Ok(h) => h,
                Err(e) if meta.is_some() => {
                    outside = Some(e);
                    break;
                }
                Err(e) => return Err(e),
            };
            let open = open_meta && meta.is_none() && kind == *b"meta";
            let Some(size) = size.or(open.then_some((end - at) as u64)) else {
                // Size 0, to the end of the file: libheif stops here, and a
                // `meta` of that size is not taken (the earlier one is).
                if meta.is_none() && kind == *b"meta" {
                    return bad(format!("the 'meta' box at byte {at} gives no size (it runs to the end of the file)"));
                }
                if meta.is_none() {
                    return bad(format!("the file has no 'meta' box before box '{}' at byte {at}, which runs to its end", name(&kind)));
                }
                if kind == *b"meta" {
                    outside = Some(Bad(format!("a second 'meta' box at byte {at} runs to the end of the file")));
                }
                break;
            };
            if kind == *b"ftyp" && meta.is_some() {
                // Another file behind this one: the film of a phone's picture that moves.
                // Its boxes, and what follows them, aren't this file's (P6-L10).
                break;
            }
            if size < head as u64 || size > (end - at) as u64 {
                let e = Bad(format!("box '{}' at byte {at} runs past its parent", name(&kind)));
                if meta.is_none() || kind == *b"meta" {
                    return Err(e);
                }
                outside = Some(e);
                break;
            }
            let size = size as usize;
            if kind == *b"meta" {
                meta = Some(Span { kind, start: at + head, end: at + size });
                metas += 1;
            }
            at += size;
        }
        let Some(meta) = meta else { return bad("the file has no 'meta' box") };
        if data.ends_with(b"SEFT") {
            // (Samsung's trailer, which is no box: nothing is damaged.)
            outside = None;
        }
        if metas > 1 && outside.is_none() {
            outside = Some(Bad(format!("the file has {metas} 'meta' boxes; the last is read")));
        }
        let mut file = Heif {
            data,
            brands,
            handler: [0; 4],
            primary: None,
            items: Vec::new(),
            index: HashMap::new(),
            properties: Vec::new(),
            associations: HashMap::new(),
            references: Vec::new(),
            idat: None,
            ipco: (0, 0),
            outside_meta: outside,
        };
        file.read_meta(meta)?;
        Ok(file)
    }

    fn read_meta(&mut self, meta: Span) -> Result<(), Bad> {
        let data = self.data;
        let mut m = Body::new(data, meta);
        m.full()?;
        let inside = children(data, m.at, meta)?;
        let one = |kind: &FourCc| -> Result<Option<Span>, Bad> {
            let found: Vec<&Span> = inside.iter().filter(|s| s.kind == *kind).collect();
            match found.as_slice() {
                [] => Ok(None),
                [s] => Ok(Some(**s)),
                _ => bad(format!("'meta' holds more than one '{}' box", name(kind))),
            }
        };
        let Some(hdlr) = one(b"hdlr")? else { return bad("'meta' has no 'hdlr' box") };
        let mut h = Body::new(data, hdlr);
        h.full()?;
        h.u32()?; // pre_defined
        self.handler = h.fourcc()?;
        if let Some(pitm) = one(b"pitm")? {
            let mut p = Body::new(data, pitm);
            let (version, _) = p.full()?;
            self.primary = Some(if version == 0 { p.u16()? as u32 } else { p.u32()? });
        }
        if let Some(iinf) = one(b"iinf")? {
            self.read_iinf(iinf)?;
        }
        if let Some(iloc) = one(b"iloc")? {
            self.read_iloc(iloc)?;
        }
        if let Some(iref) = one(b"iref")? {
            self.read_iref(iref)?;
        }
        if let Some(idat) = one(b"idat")? {
            self.idat = Some((idat.start, idat.end - idat.start));
        }
        if let Some(iprp) = one(b"iprp")? {
            self.read_iprp(iprp)?;
        }
        Ok(())
    }

    fn read_iinf(&mut self, iinf: Span) -> Result<(), Bad> {
        let data = self.data;
        let mut b = Body::new(data, iinf);
        let (version, _) = b.full()?;
        let count = if version == 0 { b.u16()? as usize } else { b.u32()? as usize };
        if count > MAX_ITEMS {
            return bad(format!("'iinf' lists {count} items, over the limit of {MAX_ITEMS}"));
        }
        let entries = boxes(data, b.at, iinf.end)?;
        let infes: Vec<&Span> = entries.iter().filter(|s| s.kind == *b"infe").collect();
        if infes.len() != count {
            return bad(format!("'iinf' says {count} items but holds {}", infes.len()));
        }
        // (Said as a refusal, not as damage: `work::may_be_memory`.)
        if !had(&mut self.items, count) {
            return bad(messages::NO_MEMORY_TO_READ);
        }
        for infe in infes {
            let mut e = Body::new(data, *infe);
            let (v, flags) = e.full()?;
            let (id, kind) = match v {
                0 | 1 => (e.u16()? as u32, [0; 4]),
                2 => {
                    let id = e.u16()? as u32;
                    e.u16()?; // protection index
                    (id, e.fourcc()?)
                }
                3 => {
                    let id = e.u32()?;
                    e.u16()?;
                    (id, e.fourcc()?)
                }
                _ => return bad(format!("an 'infe' box of version {v}")),
            };
            if self.index.insert(id, self.items.len()).is_some() {
                return bad(format!("item {id} is listed twice"));
            }
            self.items.push(Item { id, kind, hidden: flags & 1 != 0, method: 0, data_reference: 0, extents: Vec::new() });
        }
        Ok(())
    }

    fn read_iloc(&mut self, iloc: Span) -> Result<(), Bad> {
        let mut b = Body::new(self.data, iloc);
        let (version, _) = b.full()?;
        if version > 2 {
            return bad(format!("an 'iloc' box of version {version}"));
        }
        let sizes = b.u8()?;
        let (offset_size, length_size) = ((sizes >> 4) as usize, (sizes & 15) as usize);
        let more = b.u8()?;
        let base_size = (more >> 4) as usize;
        let index_size = if version >= 1 { (more & 15) as usize } else { 0 };
        let count = if version < 2 { b.u16()? as usize } else { b.u32()? as usize };
        for _ in 0..count {
            let id = if version < 2 { b.u16()? as u32 } else { b.u32()? };
            let method = if version >= 1 { (b.u16()? & 15) as u8 } else { 0 };
            let data_reference = b.u16()?;
            let base = b.sized(base_size)?;
            let n = b.u16()? as usize;
            if n > MAX_EXTENTS {
                return bad(format!("'iloc' gives item {id} {n} extents, over libheif's limit of {MAX_EXTENTS}"));
            }
            let mut extents = Vec::with_capacity(n);
            for _ in 0..n {
                b.sized(index_size)?;
                let offset = b.sized(offset_size)?;
                let length = b.sized(length_size)?;
                let Some(offset) = base.checked_add(offset) else { return bad(format!("item {id}'s data lies past any file")) };
                extents.push((offset, length));
            }
            let Some(&i) = self.index.get(&id) else {
                // A location for an item 'iinf' does not list: nothing reads it.
                continue;
            };
            let item = &mut self.items[i];
            item.method = method;
            item.data_reference = data_reference;
            item.extents = extents;
        }
        Ok(())
    }

    fn read_iref(&mut self, iref: Span) -> Result<(), Bad> {
        let data = self.data;
        let mut b = Body::new(data, iref);
        let (version, _) = b.full()?;
        for r in boxes(data, b.at, iref.end)? {
            let mut e = Body::new(data, r);
            let id = |e: &mut Body| -> Result<u32, Bad> { if version == 0 { Ok(e.u16()? as u32) } else { e.u32() } };
            let from = id(&mut e)?;
            let n = e.u16()? as usize;
            if n == 0 {
                // libheif refuses the file ("Input file has an 'iref' box with no references", measured 2026-12-20).
                return bad(format!("'iref' has a '{}' reference from item {from} to no item", name(&r.kind)));
            }
            let mut to = Vec::with_capacity(n);
            for _ in 0..n {
                to.push(id(&mut e)?);
            }
            self.references.push(Reference { kind: r.kind, from, to });
        }
        Ok(())
    }

    fn read_iprp(&mut self, iprp: Span) -> Result<(), Bad> {
        let data = self.data;
        let inside = children(data, iprp.start, iprp)?;
        let ipcos: Vec<&Span> = inside.iter().filter(|s| s.kind == *b"ipco").collect();
        let [ipco] = ipcos.as_slice() else { return bad("'iprp' does not hold exactly one 'ipco' box") };
        self.ipco = (ipco.start, ipco.end);
        for p in children(data, ipco.start, **ipco)? {
            self.properties.push(property(data, p)?);
        }
        for ipma in inside.iter().filter(|s| s.kind == *b"ipma") {
            let mut b = Body::new(data, *ipma);
            let (version, flags) = b.full()?;
            let count = b.u32()? as usize;
            if self.associations.try_reserve(count.min(self.items.len())).is_err() {
                return bad(messages::NO_MEMORY_TO_READ);
            }
            for _ in 0..count {
                let id = if version < 1 { b.u16()? as u32 } else { b.u32()? };
                let n = b.u8()? as usize;
                let mut assoc = Vec::with_capacity(n);
                for _ in 0..n {
                    let (essential, index) = if flags & 1 != 0 {
                        let v = b.u16()?;
                        (v & 0x8000 != 0, v & 0x7FFF)
                    } else {
                        let v = b.u8()?;
                        (v & 0x80 != 0, (v & 0x7F) as u16)
                    };
                    if index as usize > self.properties.len() {
                        return bad(format!("item {id} names property {index}, past the {} in 'ipco'", self.properties.len()));
                    }
                    assoc.push((essential, index));
                }
                if !self.index.contains_key(&id) {
                    // The properties of an item 'iinf' does not list: nothing reads them.
                    continue;
                }
                if self.associations.insert(id, assoc).is_some() {
                    return bad(format!("item {id} has its properties listed twice"));
                }
            }
        }
        Ok(())
    }

    /// The bytes of the file.
    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    pub fn item(&self, id: u32) -> Option<&Item> {
        self.index.get(&id).map(|&i| &self.items[i])
    }

    /// The primary item, when `pitm` names one `iinf` lists.
    pub fn primary_item(&self) -> Option<&Item> {
        self.primary.and_then(|id| self.item(id))
    }

    /// The properties of item `id`, in the order `ipma` lists them, each
    /// with whether it is essential. Index 0 ("none") is left out.
    pub fn properties_of(&self, id: u32) -> Vec<(&Property, bool)> {
        let Some(assoc) = self.associations.get(&id) else { return Vec::new() };
        assoc
            .iter()
            .filter(|(_, index)| *index > 0)
            .map(|&(essential, index)| (&self.properties[index as usize - 1], essential))
            .collect()
    }

    /// Item `id`'s `ispe`, if it has one.
    pub fn ispe(&self, id: u32) -> Option<(u32, u32)> {
        self.properties_of(id).into_iter().find_map(|(p, _)| match p {
            Property::Ispe { width, height } => Some((*width, *height)),
            _ => None,
        })
    }

    /// Item `id`'s `hvcC`, if it has one.
    pub fn hvcc(&self, id: u32) -> Option<&HvcC> {
        self.properties_of(id).into_iter().find_map(|(p, _)| match p {
            Property::HvcC(h) => Some(h),
            _ => None,
        })
    }

    /// Item `id`'s `pixi`, if it has one.
    pub fn pixi(&self, id: u32) -> Option<&[u8]> {
        self.properties_of(id).into_iter().find_map(|(p, _)| match p {
            Property::Pixi(bits) => Some(bits.as_slice()),
            _ => None,
        })
    }

    /// The items `from` refers to with references of `kind`, in order
    /// (`dimg`: a grid's tiles, row by row).
    pub fn references_from(&self, kind: &FourCc, from: u32) -> Vec<u32> {
        self.references.iter().filter(|r| r.kind == *kind && r.from == from).flat_map(|r| r.to.iter().copied()).collect()
    }

    /// The items that refer to `to` with a reference of `kind` (`auxl`: its
    /// auxiliary pictures; `cdsc`: its metadata).
    pub fn references_to(&self, kind: &FourCc, to: u32) -> Vec<u32> {
        self.references.iter().filter(|r| r.kind == *kind && r.to.contains(&to)).map(|r| r.from).collect()
    }

    /// The `auxC` types of the auxiliary pictures of item `id`.
    pub fn auxiliaries(&self, id: u32) -> Vec<String> {
        self.references_to(b"auxl", id)
            .into_iter()
            .flat_map(|aux| {
                self.properties_of(aux).into_iter().filter_map(|(p, _)| match p {
                    Property::AuxC { urn } => Some(urn.clone()),
                    _ => None,
                })
            })
            .collect()
    }

    /// Whether item `id` has an alpha picture.
    pub fn has_alpha(&self, id: u32) -> bool {
        self.auxiliaries(id).iter().any(|u| ALPHA_URNS.contains(&u.as_str()))
    }

    /// The bytes of item `id`'s data, its extents joined (`iloc`). Bad when
    /// an extent lies outside the file (or `idat`, for construction method
    /// 1), or when the extents add up to more than its length: an extent of
    /// length 0 runs to its end, so [`MAX_EXTENTS`] of them would otherwise
    /// join that many copies of the file.
    pub fn item_data(&self, id: u32) -> Result<Vec<u8>, Bad> {
        self.item_data_head(id, usize::MAX)
    }

    /// The first `most` bytes of item `id`'s data (all of it when shorter),
    /// for a reader that needs only its head. Every extent is checked as
    /// [`Heif::item_data`] checks it; only `most` bytes are copied.
    pub fn item_data_head(&self, id: u32, most: usize) -> Result<Vec<u8>, Bad> {
        let mut out = Vec::new();
        for (from, to) in self.item_ranges(id)? {
            let take = (to - from).min(most - out.len());
            out.extend_from_slice(&self.data[from..from + take]);
        }
        Ok(out)
    }

    /// Where item `id`'s data lies in the file: its extents in order, each
    /// from its first byte to the one after its last, checked as
    /// [`Heif::item_data`] says.
    pub fn item_ranges(&self, id: u32) -> Result<Vec<(usize, usize)>, Bad> {
        let Some(item) = self.item(id) else { return bad(format!("no item {id}")) };
        if item.data_reference != 0 {
            return bad(format!("item {id}'s data is in another file"));
        }
        let (base, size) = match item.method {
            0 => (0usize, self.data.len()),
            1 => match self.idat {
                Some(idat) => idat,
                None => return bad(format!("item {id}'s data is in an 'idat' box the file does not have")),
            },
            m => return bad(format!("item {id}'s data is built by construction method {m}")),
        };
        let mut out = Vec::with_capacity(item.extents.len());
        let mut total = 0u64;
        for &(offset, length) in &item.extents {
            let end = if length == 0 { Some(size as u64) } else { offset.checked_add(length) };
            let (from, to) = match end {
                Some(end) if offset <= end && end <= size as u64 => (offset as usize, end as usize),
                _ => return bad(format!("item {id}'s data runs past the end of the file")),
            };
            total += (to - from) as u64;
            if total > size as u64 {
                return bad(format!("item {id}'s extents add up to more than the {size} bytes they lie in"));
            }
            out.push((base + from, base + to));
        }
        Ok(out)
    }

    /// Item `id`'s grid layout, when it is a `grid` item.
    pub fn grid(&self, id: u32) -> Result<Option<Grid>, Bad> {
        match self.item(id) {
            Some(item) if item.kind == *b"grid" => {}
            _ => return Ok(None),
        }
        // The layout is the data's first 8 bytes, or 12 for 32-bit sizes.
        let d = self.item_data_head(id, 12)?;
        if d.len() < 8 {
            return bad(format!("grid item {id}'s data is cut short"));
        }
        if d[0] != 0 {
            return bad(format!("grid item {id} is of version {}", d[0]));
        }
        let wide = d[1] & 1 != 0;
        let (rows, columns) = (d[2] as u32 + 1, d[3] as u32 + 1);
        let (width, height) = if wide {
            if d.len() < 12 {
                return bad(format!("grid item {id}'s data is cut short"));
            }
            (u32::from_be_bytes(d[4..8].try_into().unwrap()), u32::from_be_bytes(d[8..12].try_into().unwrap()))
        } else {
            (u16::from_be_bytes([d[4], d[5]]) as u32, u16::from_be_bytes([d[6], d[7]]) as u32)
        };
        Ok(Some(Grid { rows, columns, width, height }))
    }

    /// The ICC profile of item `id`: its last `colr` of type `prof` or
    /// `rICC`, as libheif keeps it (a later one replaces an earlier one; an
    /// `nclx` is kept apart and does not count). A grid with none takes its
    /// first tile's. Checked against Python's (libvips 8.18.8 and its
    /// libheif) on 2026-12-20 with profiles added to photo.heic.
    pub fn icc(&self, id: u32) -> Option<&'a [u8]> {
        let own = self.properties_of(id).into_iter().rev().find_map(|(p, _)| match p {
            Property::Colr(Colour::Icc { at, len, .. }) => Some(&self.data[*at..*at + *len]),
            _ => None,
        });
        if own.is_some() {
            return own;
        }
        if self.item(id).is_some_and(|i| i.kind == *b"grid") {
            if let Some(&first) = self.references_from(b"dimg", id).first() {
                if first != id {
                    return self.properties_of(first).into_iter().rev().find_map(|(p, _)| match p {
                        Property::Colr(Colour::Icc { at, len, .. }) => Some(&self.data[*at..*at + *len]),
                        _ => None,
                    });
                }
            }
        }
        None
    }

    /// Item `id`'s `nclx` (its last one); a grid with none takes its first
    /// tile's, as [`Heif::icc`] does. None: neither has one.
    pub fn nclx(&self, id: u32) -> Option<Nclx> {
        let of = |id: u32| {
            self.properties_of(id).into_iter().rev().find_map(|(p, _)| match p {
                Property::Colr(Colour::Nclx { primaries, transfer, matrix, full_range }) => {
                    Some(Nclx { primaries: *primaries, transfer: *transfer, matrix: *matrix, full_range: *full_range })
                }
                _ => None,
            })
        };
        of(id).or_else(|| {
            let grid = self.item(id).is_some_and(|i| i.kind == *b"grid");
            grid.then(|| self.references_from(b"dimg", id).first().and_then(|&t| of(t))).flatten()
        })
    }
}

/// One property box of `ipco`.
fn property(data: &[u8], span: Span) -> Result<Property, Bad> {
    let mut b = Body::new(data, span);
    Ok(match &span.kind {
        b"ispe" => {
            b.full()?;
            Property::Ispe { width: b.u32()?, height: b.u32()? }
        }
        b"pixi" => {
            b.full()?;
            let n = b.u8()? as usize;
            Property::Pixi(b.take(n)?.to_vec())
        }
        b"colr" => {
            let kind = b.fourcc()?;
            Property::Colr(match &kind {
                b"nclx" => {
                    let (primaries, transfer, matrix) = (b.u16()?, b.u16()?, b.u16()?);
                    Colour::Nclx { primaries, transfer, matrix, full_range: b.u8()? & 0x80 != 0 }
                }
                b"prof" | b"rICC" => {
                    let (at, len) = b.rest();
                    Colour::Icc { restricted: kind == *b"rICC", at, len }
                }
                _ => Colour::Other(kind),
            })
        }
        b"irot" => Property::Irot(b.u8()? & 3),
        b"imir" => Property::Imir(b.u8()? & 1),
        b"clap" => {
            let width = (b.u32()?, b.u32()?);
            let height = (b.u32()?, b.u32()?);
            let horiz_off = (b.u32()? as i32, b.u32()?);
            let vert_off = (b.u32()? as i32, b.u32()?);
            Property::Clap { width, height, horiz_off, vert_off }
        }
        b"av1C" => {
            let (at, len) = b.rest();
            Property::Av1C { at, len }
        }
        b"a1op" => Property::A1op(b.u8()?),
        b"lsel" => Property::Lsel(b.u16()?),
        b"hvcC" => Property::HvcC(hvcc(&mut b)?),
        b"auxC" => {
            b.full()?;
            Property::AuxC { urn: b.cstr()? }
        }
        k => Property::Other(*k),
    })
}

/// A track of pictures (`trak`), as far as its first picture needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub id: u32,
    /// The size it is shown at (`tkhd`), in whole pixels.
    pub size: (u32, u32),
    /// The kind of its first sample entry (`av01`), and that entry's boxes.
    pub kind: FourCc,
    pub properties: Vec<Property>,
    /// The tracks it is an auxiliary picture of (`auxl`: their alpha), and
    /// those it is the alpha of whose colours are multiplied by it (`prem`
    /// names the alpha from the colour track).
    pub references: Vec<(FourCc, Vec<u32>)>,
    /// Where its first sample lies in the file, from its first byte to the
    /// one after its last.
    pub first: (usize, usize),
    /// All of them; None: the file says too little.
    pub samples: Option<Samples>,
}

impl Track {
    pub fn refers(&self, kind: &FourCc, to: u32) -> bool {
        self.references.iter().any(|(k, ids)| k == kind && ids.contains(&to))
    }
}

/// Where the tables of a track's samples lie in the file. They are read as the
/// samples are asked for ([`Samples::next`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Samples {
    /// What a tick is of a second.
    pub per_second: u32,
    /// How often the track is played; 0: for ever, and where the file doesn't say.
    pub plays: u32,
    count: u32,
    /// Bytes of each sample, or 0 and where the list of them starts.
    each: (u32, usize),
    /// The entries of a table: where they start and how many there are.
    chunks: (usize, usize),
    wide: bool,
    runs: (usize, usize),
    times: (usize, usize),
}

/// How far a track has been read.
#[derive(Clone, Debug, Default)]
pub struct At {
    sample: u32,
    /// The next chunk and the run it is in; samples still to come of this one,
    /// and where the next of them lies.
    chunk: usize,
    run: usize,
    left: u32,
    byte: u64,
    /// The next entry of the times, and what is left of this one.
    time: usize,
    same: u32,
    ticks: u32,
}

/// One picture of a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    /// Its first byte in the file, and the one after its last.
    pub data: (usize, usize),
    pub ticks: u32,
}

impl Samples {
    /// The next sample; None after the last; an error for one that the file
    /// doesn't hold, and then no more of them can be had.
    pub fn next(&self, data: &[u8], at: &mut At) -> Result<Option<Sample>, Bad> {
        let word = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
        if at.sample == self.count {
            return Ok(None);
        }
        while at.left == 0 {
            if at.chunk == self.chunks.1 {
                return bad("a track has fewer pictures than it says");
            }
            // (An entry holds from its first chunk on, counted from 1, up to the next one's.)
            while at.run + 1 < self.runs.1 && word(self.runs.0 + 12 * (at.run + 1)) as usize <= at.chunk + 1 {
                at.run += 1;
            }
            at.left = word(self.runs.0 + 12 * at.run + 4);
            at.byte = if self.wide {
                u64::from_be_bytes(data[self.chunks.0 + 8 * at.chunk..][..8].try_into().unwrap())
            } else {
                word(self.chunks.0 + 4 * at.chunk).into()
            };
            at.chunk += 1;
        }
        while at.same == 0 && at.time < self.times.1 {
            (at.same, at.ticks) = (word(self.times.0 + 8 * at.time), word(self.times.0 + 8 * at.time + 4));
            at.time += 1;
        }
        let len = if self.each.0 > 0 { self.each.0 } else { word(self.each.1 + 4 * at.sample as usize) };
        let end = at.byte.saturating_add(len.into());
        // (No sound file has more samples than bytes, which is why this comes to an end.)
        if len == 0 || end > data.len() as u64 || at.sample as usize > data.len() {
            return bad(format!("picture {} of a track is not in the file", at.sample + 1));
        }
        let sample = Sample { data: (at.byte as usize, end as usize), ticks: at.ticks };
        (at.byte, at.sample, at.left, at.same) = (end, at.sample + 1, at.left - 1, at.same.saturating_sub(1));
        Ok(Some(sample))
    }
}

/// The tracks of the file `data` (`moov`) whose first sample can be found;
/// those that say too little, or are of another kind, are left out.
pub fn tracks(data: &[u8]) -> Result<Vec<Track>, Bad> {
    let mut at = 0;
    while at < data.len() {
        let span = one_box(data, at, data.len())?;
        if span.kind == *b"moov" {
            let traks = boxes(data, span.start, span.end)?;
            return Ok(traks.into_iter().filter(|s| s.kind == *b"trak").filter_map(|s| track(data, s).ok()).collect());
        }
        at = span.end;
    }
    bad("the file has no 'moov' box")
}

/// The one box of `kind` in `parent`, whose boxes start at `start`.
fn child(data: &[u8], start: usize, parent: Span, kind: &FourCc) -> Result<Span, Bad> {
    match boxes(data, start, parent.end)?.into_iter().find(|s| s.kind == *kind) {
        Some(s) => Ok(s),
        None => bad(format!("'{}' has no '{}' box", name(&parent.kind), name(kind))),
    }
}

fn track(data: &[u8], trak: Span) -> Result<Track, Bad> {
    let inside = boxes(data, trak.start, trak.end)?;
    let mut head = Body::new(data, child(data, trak.start, trak, b"tkhd")?);
    let (version, _) = head.full()?;
    let times = if version == 1 { 8 } else { 4 };
    head.take(2 * times)?;
    let id = head.u32()?;
    head.take(4)?;
    let lasts = head.sized(times)?;
    let lasts = if version == 1 || lasts != u32::MAX.into() { lasts } else { u64::MAX };
    head.take(8 + 8 + 36)?; // layer, group, volume, matrix
    let size = (head.u32()? >> 16, head.u32()? >> 16);
    let mut references = Vec::new();
    for tref in inside.iter().filter(|s| s.kind == *b"tref") {
        for r in boxes(data, tref.start, tref.end)? {
            let to = data[r.start..r.end].chunks_exact(4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).collect();
            references.push((r.kind, to));
        }
    }
    // How often it plays (libavif's rule): an edit list that repeats says so.
    let edit = inside.iter().find(|s| s.kind == *b"edts").and_then(|&s| child(data, s.start, s, b"elst").ok());
    let plays = edit.and_then(|s| {
        let mut b = Body::new(data, s);
        let (version, flags) = b.full().ok()?;
        b.u32().ok()?;
        let once = b.sized(if version == 1 { 8 } else { 4 }).ok()?;
        Some(match flags & 1 {
            0 => 1,
            _ if lasts == u64::MAX || once == 0 => 0,
            _ => u32::try_from(lasts.div_ceil(once)).unwrap_or(0),
        })
    });
    let clock = child(data, trak.start, trak, b"mdia").and_then(|s| child(data, s.start, s, b"mdhd"));
    let mut stbl = trak;
    for kind in [b"mdia", b"minf", b"stbl"] {
        stbl = child(data, stbl.start, stbl, kind)?;
    }
    let table = |kind: &FourCc| -> Result<Body, Bad> {
        let mut b = Body::new(data, child(data, stbl.start, stbl, kind)?);
        b.full()?;
        Ok(b)
    };
    let mut stsd = table(b"stsd")?;
    if stsd.u32()? == 0 {
        return bad("'stsd' has no entry");
    }
    let entry = one_box(data, stsd.at, stsd.end)?;
    let mut e = Body::new(data, entry);
    e.take(78)?; // a VisualSampleEntry's fields
    let properties = boxes(data, e.at, entry.end)?.into_iter().map(|s| property(data, s)).collect::<Result<_, _>>()?;
    let mut stsz = table(b"stsz")?;
    let (each, count) = (stsz.u32()?, stsz.u32()?);
    let sizes = stsz.rest();
    let len = if each == 0 && count > 0 { stsz.u32()? } else { each } as u64;
    let (mut chunks, wide) = match table(b"stco") {
        Ok(b) => (b, 4),
        Err(_) => (table(b"co64")?, 8),
    };
    let known = chunks.u32()? as usize; // how many
    let all_chunks = chunks.rest();
    let from = chunks.sized(wide)?;
    let samples = || -> Option<Samples> {
        let mut clock = Body::new(data, clock.ok()?);
        let (version, _) = clock.full().ok()?;
        clock.take(if version == 1 { 16 } else { 8 }).ok()?;
        let per_second = clock.u32().ok().filter(|&n| n > 0)?;
        // (No more entries than there is room for.)
        let entries = |kind: &FourCc, size: usize| {
            let mut b = table(kind).ok()?;
            let n = b.u32().ok()? as usize;
            let (at, room) = b.rest();
            Some((at, n.min(room / size))).filter(|e| e.1 > 0)
        };
        Some(Samples {
            per_second,
            plays: plays.unwrap_or(0),
            count: if each == 0 { count.min((sizes.1 / 4) as u32) } else { count },
            each: (each, sizes.0),
            chunks: (all_chunks.0, known.min(all_chunks.1 / wide)),
            wide: wide == 8,
            runs: entries(b"stsc", 12)?,
            times: entries(b"stts", 8)?,
        })
    };
    match from.checked_add(len) {
        Some(to) if count > 0 && len > 0 && to <= data.len() as u64 => {
            Ok(Track { id, size, kind: entry.kind, properties, references, first: (from as usize, to as usize), samples: samples() })
        }
        _ => bad(format!("track {id}'s first picture runs past the end of the file")),
    }
}

/// An HEVCDecoderConfigurationRecord (ISO/IEC 14496-15 8.3.3.1).
fn hvcc(b: &mut Body) -> Result<HvcC, Bad> {
    b.take(16)?; // version, profile, compatibility, constraints, level, segmentation, parallelism
    let chroma_format = b.u8()? & 3;
    let bit_depth_luma = (b.u8()? & 7) + 8;
    let bit_depth_chroma = (b.u8()? & 7) + 8;
    b.u16()?; // average frame rate
    let length_size = (b.u8()? & 3) + 1;
    let arrays = b.u8()?;
    let mut nal_units = Vec::new();
    for _ in 0..arrays {
        b.u8()?; // completeness and type
        let n = b.u16()?;
        for _ in 0..n {
            let len = b.u16()? as usize;
            let at = b.at;
            b.take(len)?;
            nal_units.push((at, len));
        }
    }
    Ok(HvcC { chroma_format, bit_depth_luma, bit_depth_chroma, length_size, nal_units })
}

/// A still AV1 picture to be written: the boxes libheif 1.23.7 writes for
/// Python (measured 2026-12-22), in its order.
pub struct StillAv1<'a> {
    pub width: u32,
    pub height: u32,
    /// Of a sample: 8 or 10.
    pub bits: u8,
    /// The encoder's bytes: a sequence header and a frame.
    pub frame: &'a [u8],
    /// The same of its opacity, which comes last in the file.
    pub opacity: Option<&'a [u8]>,
    /// With a profile there is no `nclx`, which libheif leaves out then.
    pub icc: Option<&'a [u8]>,
    /// Primaries, transfer and matrix, of the full range.
    pub nclx: [u16; 3],
    /// The bytes of the Exif item, which follows the frame.
    pub exif: usize,
    /// Those of XMP's, which follows that; 0: there is none.
    pub xmp: usize,
}

/// The file up to the frame. None when the file would pass 4 GB. (The profile, which
/// may have megabytes, is in it: refused when there is no memory for that.)
pub fn still_av1(p: &StillAv1) -> Result<Option<Vec<u8>>, Error> {
    let refused = std::cell::Cell::new(None);
    // One after the other; nothing when there is no room, and what comes of it isn't used.
    let joined = |parts: &[&[u8]]| -> Vec<u8> {
        let mut out = Vec::new();
        match crate::room::more(&mut out, parts.iter().map(|p| p.len()).sum()) {
            Ok(()) => parts.iter().for_each(|p| out.extend_from_slice(p)),
            Err(e) => refused.set(Some(e)),
        }
        out
    };
    let boxed = |kind: &FourCc, parts: &[&[u8]]| -> Vec<u8> {
        let size = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
        joined(&[&[&(size as u32).to_be_bytes(), &kind[..]], parts].concat())
    };
    // (Version and flags first.)
    let full = |kind: &FourCc, version: u8, flags: u8, parts: &[&[u8]]| -> Vec<u8> {
        let head = [version, 0, 0, flags];
        boxed(kind, &[&[&head[..]], parts].concat())
    };
    let colour = match p.icc {
        Some(icc) => boxed(b"colr", &[b"rICC", icc]),
        None => {
            let [a, b, c] = p.nclx.map(u16::to_be_bytes);
            boxed(b"colr", &[b"nclx", &a, &b, &c, &[0x80]])
        }
    };
    let (width, height) = (p.width.to_be_bytes(), p.height.to_be_bytes());
    let of_opacity = |what: Vec<u8>| if p.opacity.is_some() { what } else { Vec::new() };
    let properties = boxed(
        b"ipco",
        &[
            &boxed(b"av1C", &[&av1c(p.frame, p.bits, false)]),
            &colour,
            &full(b"ispe", 0, 0, &[&width, &height]),
            &full(b"pixi", 0, 0, &[&[3, p.bits, p.bits, p.bits]]),
            &of_opacity(boxed(b"av1C", &[&av1c(p.opacity.unwrap_or_default(), p.bits, true)])),
            &of_opacity(full(b"pixi", 0, 0, &[&[1, p.bits]])),
            &of_opacity(full(b"auxC", 0, 0, &[b"urn:mpeg:mpegB:cicp:systems:auxiliary:alpha\0"])),
        ],
    );
    let of_xmp = |what: Vec<u8>| if p.xmp > 0 { what } else { Vec::new() };
    let cover = if p.xmp > 0 { 4 } else { 3 };
    let items = cover - p.opacity.is_none() as u8;
    // Item 1 has the first four, the opacity its size and the others; what
    // each is coded as is essential.
    let of_item = match p.opacity {
        None => full(b"ipma", 0, 0, &[&1u32.to_be_bytes(), &[0, 1, 4, 0x81, 2, 3, 4]]),
        Some(_) => full(b"ipma", 0, 0, &[&2u32.to_be_bytes(), &[0, 1, 4, 0x81, 2, 3, 4], &[0, cover, 4, 0x85, 3, 6, 7]]),
    };
    let meta = |at: u32| {
        let part = |id: u8, at: u32, size: usize| {
            [&[0, id, 0, 0][..], &at.to_be_bytes(), &[0, 1, 0, 0, 0, 0], &(size as u32).to_be_bytes()].concat()
        };
        let exif = at.wrapping_add(p.frame.len() as u32);
        full(
            b"meta",
            0,
            0,
            &[
                &full(b"hdlr", 0, 0, &[&[0; 4], b"pict", &[0; 13]]),
                // Places and sizes of 4 bytes: an item's own, its one part's in it.
                &full(
                    b"iloc",
                    0,
                    0,
                    &[
                        &[0x44, 0x40, 0, items],
                        &part(1, at, p.frame.len()),
                        &part(2, exif, p.exif),
                        &of_xmp(part(3, exif.wrapping_add(p.exif as u32), p.xmp)),
                        &of_opacity(part(cover, exif.wrapping_add((p.exif + p.xmp) as u32), p.opacity.map_or(0, <[u8]>::len))),
                    ],
                ),
                // (The Exif item is hidden, and so is XMP's.)
                &full(
                    b"iinf",
                    0,
                    0,
                    &[
                        &[0, items],
                        &full(b"infe", 2, 0, &[&[0, 1, 0, 0], b"av01", &[0]]),
                        &full(b"infe", 2, 1, &[&[0, 2, 0, 0], b"Exif", &[0]]),
                        &of_xmp(full(b"infe", 2, 1, &[&[0, 3, 0, 0], b"mime", &[0], b"application/rdf+xml\0"])),
                        &of_opacity(full(b"infe", 2, 0, &[&[0, cover, 0, 0], b"av01", &[0]])),
                    ],
                ),
                &full(b"pitm", 0, 0, &[&[0, 1]]),
                &boxed(b"iprp", &[&properties, &of_item]),
                &full(
                    b"iref",
                    0,
                    0,
                    &[
                        &boxed(b"cdsc", &[&[0, 2, 0, 1, 0, 1]]),
                        &of_xmp(boxed(b"cdsc", &[&[0, 3, 0, 1, 0, 1]])),
                        &of_opacity(boxed(b"auxl", &[&[0, cover, 0, 1, 0, 1]])),
                    ],
                ),
            ],
        )
    };
    let data = p.frame.len() + p.exif + p.xmp + p.opacity.map_or(0, <[u8]>::len);
    let start = boxed(b"ftyp", &[b"avif", &[0; 4], b"mif1", b"avif", b"miaf"]);
    let at = start.len() + meta(0).len() + 8;
    if u32::try_from(at as u64 + data as u64).is_err() {
        return Ok(None);
    }
    let data = ((8 + data) as u32).to_be_bytes();
    let head = joined(&[&start, &meta(at as u32), &data, b"mdat"]);
    refused.take().map_or(Ok(Some(head)), Err)
}

impl Heif<'_> {
    /// The picture of item `id` that is its transparency.
    fn alpha_of(&self, id: u32) -> Option<u32> {
        let is_alpha = |p: &Property| matches!(p, Property::AuxC { urn } if ALPHA_URNS.contains(&urn.as_str()));
        self.references_to(b"auxl", id).into_iter().find(|&a| self.properties_of(a).iter().any(|(p, _)| is_alpha(p)))
    }

    /// Some tiles of the picture `id`, which is a grid, as a file of their own: the
    /// columns `across` and the rows `down` of them, a picture of `size`, turned as
    /// this one, and cropped to `[left, top, right, bottom]` if this one is cropped,
    /// with their transparency. For a reader that takes files
    /// only (`big`). None: that can't be cut the same way, or the file names what it
    /// hasn't got.
    #[inline(never)]
    pub(crate) fn cut(&self, id: u32, across: Range<usize>, down: Range<usize>, size: (u32, u32), crop: [usize; 4]) -> Option<Vec<u8>> {
        let grid = self.grid(id).ok()??;
        // What is in it, by its numbers in this file; and what refers to what, by the new.
        let mut items: Vec<u32> = Vec::new();
        let mut refs: Vec<(&FourCc, usize, Range<usize>)> = Vec::new();
        let alpha = self.alpha_of(id);
        for of in [Some(id), alpha].into_iter().flatten() {
            let all = self.references_from(b"dimg", of);
            if of != id && (self.grid(of).ok()? != Some(grid) || self.ispe(*all.first()?) != self.ispe(*self.references_from(b"dimg", id).first()?)) {
                return None;
            }
            items.push(of);
            let top = items.len();
            for y in down.clone() {
                for x in across.clone() {
                    items.push(*all.get(y * grid.columns as usize + x)?);
                }
            }
            refs.push((b"dimg", top, top + 1..items.len() + 1));
            if of != id {
                refs.push((b"auxl", top, 1..2));
                if self.references_from(b"prem", id).contains(&of) {
                    refs.push((b"prem", 1, top..top + 1));
                }
            }
        }
        if alpha.is_none() {
            for tile in 2..items.len() + 1 {
                if let Some(alpha) = self.alpha_of(items[tile - 1]) {
                    items.push(alpha);
                    refs.push((b"auxl", items.len(), tile..tile + 1));
                }
            }
        }
        let whole = |of: u32| self.item(of).is_some_and(|i| i.kind == *b"grid");
        let last = self.properties.len() as u32;
        let count = items.len() as u32;
        let ftyp = &self.data[..one_box(self.data, 0, self.data.len()).ok()?.end];
        // (Its large parts ask for their room; what is said of each item is a few bytes.)
        let room = |to: &mut Boxes, n: usize| crate::room::had(&mut to.0, n).then_some(());
        let mut to = Boxes(Vec::new());
        room(&mut to, ftyp.len() + (self.ipco.1 - self.ipco.0) + 256 * (items.len() + 4))?;
        to.bytes(ftyp);
        let meta = to.start(b"meta", Some([0; 4]));
        let hdlr = to.start(b"hdlr", Some([0; 4]));
        to.bytes(&[0, 0, 0, 0, b'p', b'i', b'c', b't', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        to.end(hdlr);
        let pitm = to.start(b"pitm", Some([0; 4]));
        to.number(1, 2);
        to.end(pitm);
        let iloc = to.start(b"iloc", Some([0; 4]));
        to.number(0x4400, 2);
        to.number(count, 2);
        // (Where each begins and how long it is: filled in when that is known.)
        let mut places = to.0.len() + 6;
        for k in 1..=count {
            to.number(k, 2);
            to.numbers(&[1, 0, 0]);
        }
        to.end(iloc);
        let iinf = to.start(b"iinf", Some([0; 4]));
        to.number(count, 2);
        for (k, &of) in (1..).zip(&items) {
            let infe = to.start(b"infe", Some([2, 0, 0, u8::from(k > 1)]));
            to.number(k << 16, 4);
            to.bytes(&self.item(of)?.kind);
            to.number(0, 1);
            to.end(infe);
        }
        to.end(iinf);
        let iref = to.start(b"iref", Some([0; 4]));
        for (kind, from, numbers) in refs {
            let one = to.start(kind, None);
            to.number(from as u32, 2);
            to.number(numbers.len() as u32, 2);
            numbers.for_each(|n| to.number(n as u32, 2));
            to.end(one);
        }
        to.end(iref);
        let iprp = to.start(b"iprp", None);
        let ipco = to.start(b"ipco", None);
        to.bytes(&self.data[self.ipco.0..self.ipco.1]);
        let ispe = to.start(b"ispe", Some([0; 4]));
        to.numbers(&[size.0, size.1]);
        to.end(ispe);
        // (The crop's middle from the picture's, in halves.)
        let clap = to.start(b"clap", None);
        let [l, t, r, b] = crop.map(|v| v as u32);
        to.numbers(&[r - l, 1, b - t, 1, (l + r).wrapping_sub(size.0), 2, (t + b).wrapping_sub(size.1), 2]);
        to.end(clap);
        to.end(ipco);
        let ipma = to.start(b"ipma", Some([0, 0, 0, 1]));
        to.number(count, 4);
        for (k, &of) in (1..).zip(&items) {
            to.number(k, 2);
            let (n, whole) = (to.0.len(), whole(of));
            to.number(0, 1);
            let mut own = |needed: bool, index: u32| {
                to.number(u32::from(needed) << 15 | index, 2);
                to.0[n] += 1;
            };
            for &(needed, index) in self.associations.get(&of)? {
                match index.checked_sub(1).and_then(|i| self.properties.get(i as usize)) {
                    None | Some(Property::Ispe { .. }) if whole => {}
                    Some(Property::Clap { .. }) if whole => own(needed, last + 2),
                    _ => own(needed, index.into()),
                }
            }
            if whole {
                own(false, last + 1);
            }
        }
        to.end(ipma);
        to.end(iprp);
        to.end(meta);
        let mdat = to.start(b"mdat", None);
        for &of in &items {
            let from = to.0.len();
            if whole(of) {
                to.bytes(&[0, 1, down.len() as u8 - 1, across.len() as u8 - 1]);
                to.numbers(&[size.0, size.1]);
            } else {
                for (a, b) in self.item_ranges(of).ok()? {
                    room(&mut to, b - a)?;
                    to.bytes(&self.data[a..b]);
                }
            }
            to.0[places..places + 4].copy_from_slice(&(from as u32).to_be_bytes());
            let len = (to.0.len() - from) as u32;
            to.0[places + 4..places + 8].copy_from_slice(&len.to_be_bytes());
            places += 14;
        }
        to.end(mdat);
        Some(to.0)
    }
}

/// A file as it is written, box by box.
struct Boxes(Vec<u8>);

impl Boxes {
    #[inline(never)]
    fn bytes(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// The last `bytes` bytes of `v`.
    #[inline(never)]
    fn number(&mut self, v: u32, bytes: usize) {
        self.bytes(&v.to_be_bytes()[4 - bytes..]);
    }

    /// Each in four bytes.
    #[inline(never)]
    fn numbers(&mut self, all: &[u32]) {
        for &v in all {
            self.number(v, 4);
        }
    }

    /// A box begins (`full`: with its version and flags), to be ended by what this gives.
    #[inline(never)]
    fn start(&mut self, kind: &FourCc, full: Option<[u8; 4]>) -> usize {
        let at = self.0.len();
        self.number(0, 4);
        self.bytes(kind);
        if let Some(full) = full {
            self.bytes(&full);
        }
        at
    }

    #[inline(never)]
    fn end(&mut self, at: usize) {
        let size = (self.0.len() - at) as u32;
        self.0[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
}

/// `av1C` for a still picture of 8 or 10 bits, 4:4:4 or without colours, whose
/// level stands in the first bytes of its sequence header.
fn av1c(frame: &[u8], bits: u8, grey: bool) -> [u8; 4] {
    // A temporal delimiter (12 00), the header's own two bytes, then the
    // profile (3 bits), two that say "still", and the level.
    let (profile, level) = match frame {
        [0x12, 0, 0x0A, _, a, b, ..] if a & 0x18 == 0x18 => (a >> 5, (a & 7) << 2 | b >> 6),
        _ => (1, 31),
    };
    // (Nothing in a 4:4:4 stream says where chroma lies: together, 2. One
    // without is said to have it halved both ways.)
    [0x81, profile << 5 | level, ((bits > 8) as u8) << 6 | if grey { 0x1C } else { 2 }, 0]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut b = vec![version];
        b.extend_from_slice(&flags.to_be_bytes()[1..]);
        b.extend_from_slice(body);
        bx(kind, &b)
    }

    fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    /// What [`sample_with`] adds to the small HEIF, to reach libheif's limits.
    #[derive(Clone, Copy, Default)]
    struct More {
        /// Hidden `mime` items with no data, after the three.
        items: usize,
        /// The grid item's data (in idat) as this many extents of length 0,
        /// each the whole of idat, in an iloc with no offset or length fields.
        grid_extents: Option<u16>,
        /// Unassociated properties after the seven of `ipco`.
        props: usize,
        /// `free` boxes after the seven boxes of `meta`, and after the two of `iprp`.
        in_meta: usize,
        in_iprp: usize,
    }

    /// A HEIF with one hvc1 item (id 1) and one grid item (id 2, primary)
    /// over it twice, its data in idat; properties: ispe, colr nclx, colr
    /// prof, irot, hvcC, auxC.
    fn sample(prof_on: u8) -> Vec<u8> {
        sample_with(prof_on, More::default())
    }

    fn sample_with(prof_on: u8, more: More) -> Vec<u8> {
        let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
        let hdlr = full(b"hdlr", 0, 0, &cat(&[vec![0; 4], b"pict".to_vec(), vec![0; 13]]));
        let pitm = full(b"pitm", 0, 0, &[0, 2]);
        let infe1 = full(b"infe", 2, 0, &cat(&[vec![0, 1, 0, 0], b"hvc1".to_vec(), vec![0]]));
        let infe2 = full(b"infe", 2, 0, &cat(&[vec![0, 2, 0, 0], b"grid".to_vec(), vec![0]]));
        let infe3 = full(b"infe", 2, 1, &cat(&[vec![0, 3, 0, 0], b"hvc1".to_vec(), vec![0]]));
        let mut iinf_body = cat(&[((3 + more.items) as u16).to_be_bytes().to_vec(), infe1, infe2, infe3]);
        for i in 0..more.items {
            iinf_body.extend(full(b"infe", 2, 1, &cat(&[((100 + i) as u16).to_be_bytes().to_vec(), vec![0, 0], b"mime\0text/plain\0".to_vec()])));
        }
        let iinf = full(b"iinf", 0, 0, &iinf_body);
        // iloc v1: offset 4, length 4, base 0, index 0; item 1 in the file
        // (offset 0, length 4); item 2 in idat (method 1, offset 0, length 8).
        let iloc = match more.grid_extents {
            None => full(
                b"iloc",
                1,
                0,
                &[0x44, 0x00, 0, 2, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 4, 0, 2, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 8],
            ),
            Some(n) => {
                // No offset or length fields, a 4-byte base: item 1 is the
                // whole file (one extent from 0); item 2 is n times idat.
                let mut body = vec![0x00, 0x40, 0, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
                body.extend_from_slice(&[0, 2, 0, 1, 0, 0, 0, 0, 0, 0]);
                body.extend_from_slice(&n.to_be_bytes());
                full(b"iloc", 1, 0, &body)
            }
        };
        let iref = full(b"iref", 0, 0, &cat(&[bx(b"dimg", &[0, 2, 0, 2, 0, 1, 0, 1]), bx(b"auxl", &[0, 3, 0, 1, 0, 2])]));
        let idat = bx(b"idat", &[0, 0, 0, 1, 0x01, 0x00, 0x00, 0x80]);
        let ispe = full(b"ispe", 0, 0, &[0, 0, 0x01, 0, 0, 0, 0x01, 0]);
        let grid_ispe = full(b"ispe", 0, 0, &[0, 0, 0x01, 0, 0, 0, 0, 0x80]);
        let nclx = bx(b"colr", b"nclx\0\x01\0\x0d\0\x06\x80");
        let prof = bx(b"colr", b"profICCDATA");
        let irot = bx(b"irot", &[3]);
        let mut hv = vec![1, 1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x5d, 0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0, 0x0f, 1];
        hv.extend_from_slice(&[0x20, 0, 1, 0, 3, 0x40, 0x01, 0x0c]);
        let hvcc = bx(b"hvcC", &hv);
        let auxc = full(b"auxC", 0, 0, b"urn:mpeg:hevc:2015:auxid:1\0");
        let extra_props: Vec<Vec<u8>> = (0..more.props).map(|_| bx(b"abcd", b"")).collect();
        let ipco = bx(b"ipco", &cat(&[vec![ispe, grid_ispe, nclx, prof, irot, hvcc, auxc], extra_props].concat()));
        // item 1: ispe(1), hvcC(6, essential), prof(4) if asked; item 2:
        // grid ispe(2), nclx(3), irot(5, essential), prof(4) if asked; item 3: auxC(7).
        let mut one = vec![0x01, 0x86];
        let mut two = vec![0x02, 0x03, 0x85];
        if prof_on & 1 != 0 {
            one.push(0x04);
        }
        if prof_on & 2 != 0 {
            two.push(0x04);
        }
        let mut ipma_body = vec![0, 0, 0, 3];
        ipma_body.extend_from_slice(&[0, 1, one.len() as u8]);
        ipma_body.extend_from_slice(&one);
        ipma_body.extend_from_slice(&[0, 2, two.len() as u8]);
        ipma_body.extend_from_slice(&two);
        ipma_body.extend_from_slice(&[0, 3, 1, 0x07]);
        let ipma = full(b"ipma", 0, 0, &ipma_body);
        let free = |n: usize| -> Vec<Vec<u8>> { (0..n).map(|_| bx(b"free", b"")).collect() };
        let iprp = bx(b"iprp", &cat(&[vec![ipco, ipma], free(more.in_iprp)].concat()));
        let meta = full(b"meta", 0, 0, &cat(&[vec![hdlr, pitm, iinf, iloc, iref, idat, iprp], free(more.in_meta)].concat()));
        cat(&[ftyp, meta, bx(b"mdat", b"")])
    }

    /// The `meta` box of a file made by [`sample_with`] (it starts at byte 24).
    fn meta_of(data: &[u8]) -> &[u8] {
        let size = u32::from_be_bytes(data[24..28].try_into().unwrap()) as usize;
        assert_eq!(&data[28..32], b"meta");
        &data[24..24 + size]
    }

    /// `data` with `extra` put between `ftyp` and `meta` (item 1's data, the
    /// file's first 4 bytes, stays where it is).
    fn before_meta(data: &[u8], extra: &[u8]) -> Vec<u8> {
        cat(&[data[..24].to_vec(), extra.to_vec(), data[24..].to_vec()])
    }

    #[test]
    fn every_box_of_a_small_heif() {
        let data = sample(0);
        let h = Heif::parse(&data).unwrap();
        assert_eq!(h.brands, vec![*b"heic", *b"mif1", *b"heic"]);
        assert_eq!(h.handler, *b"pict");
        assert_eq!(h.primary, Some(2));
        assert_eq!(h.items.iter().map(|i| (i.id, i.kind, i.hidden)).collect::<Vec<_>>(), [(1, *b"hvc1", false), (2, *b"grid", false), (3, *b"hvc1", true)]);
        assert_eq!(h.item(2).unwrap().method, 1);
        assert_eq!(h.grid(2).unwrap(), Some(Grid { rows: 1, columns: 2, width: 256, height: 128 }));
        assert_eq!(h.grid(1).unwrap(), None);
        assert_eq!(h.references_from(b"dimg", 2), vec![1, 1]);
        assert_eq!(h.ispe(1), Some((256, 256)));
        assert_eq!(h.ispe(2), Some((256, 128)));
        let hv = h.hvcc(1).unwrap();
        assert_eq!((hv.chroma_format, hv.bit_depth_luma, hv.bit_depth_chroma, hv.length_size), (1, 8, 8, 4));
        assert_eq!(hv.nal_units.len(), 1);
        assert_eq!(&data[hv.nal_units[0].0..hv.nal_units[0].0 + 3], &[0x40, 0x01, 0x0c]);
        let two: Vec<(&Property, bool)> = h.properties_of(2);
        assert_eq!(two.len(), 3);
        assert_eq!(two[1], (&Property::Colr(Colour::Nclx { primaries: 1, transfer: 13, matrix: 6, full_range: true }), false));
        assert_eq!(two[2], (&Property::Irot(3), true));
        assert!(h.has_alpha(2));
        assert!(!h.has_alpha(1));
        assert_eq!(h.icc(2), None, "an nclx is no profile");
        assert_eq!(h.item_data(1).unwrap(), &data[0..4]);
    }

    /// A track of a sequence: `kind`'s first sample entry with `props`, the
    /// tables `sizes` (stsz after its flags) and `chunks`, and its references.
    fn trak(version: u8, id: u32, kind: &[u8; 4], props: &[u8], sizes: &[u32], chunks: Vec<u8>, refs: Vec<u8>) -> Vec<u8> {
        let numbers = |v: &[u32]| v.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>();
        let time = if version == 1 { 8 } else { 4 };
        let shown = numbers(&[320 << 16, 200 << 16]);
        let tkhd = full(b"tkhd", version, 1, &cat(&[vec![0; 2 * time], numbers(&[id, 0]), vec![0; time + 16 + 36], shown]));
        let entry = bx(kind, &cat(&[vec![0; 78], props.to_vec()]));
        let stbl = bx(b"stbl", &cat(&[full(b"stsd", 0, 0, &cat(&[numbers(&[1]), entry])), full(b"stsz", 0, 0, &numbers(sizes)), chunks]));
        bx(b"trak", &cat(&[tkhd, refs, bx(b"mdia", &bx(b"minf", &stbl))]))
    }

    #[test]
    fn a_sequence_has_its_first_pictures_in_tracks() {
        let numbers = |v: &[u32]| v.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>();
        let stco = |at: u32| full(b"stco", 0, 0, &numbers(&[2, at, 9999]));
        let co64 = full(b"co64", 0, 0, &numbers(&[1, 0, 12]));
        let props = cat(&[bx(b"av1C", &[0x81, 0, 0, 0]), bx(b"a1op", &[3]), bx(b"colr", b"nclx\0\x09\0\x10\0\x09\0")]);
        let refs = cat(&[bx(b"tref", &cat(&[bx(b"auxl", &numbers(&[1, 7])), bx(b"cdsc", &numbers(&[1]))]))]);
        let ftyp = bx(b"ftyp", b"avis\0\0\0\0avis");
        let file = |traks: &[Vec<u8>]| cat(&[ftyp.clone(), bx(b"moov", &cat(&[bx(b"mvhd", &[0; 100]), cat(traks)])), bx(b"mdat", &[5; 50])]);
        let data = file(&[
            trak(0, 1, b"av01", &props, &[0, 2, 30, 11], stco(20), vec![]),
            trak(1, 2, b"av01", &[], &[25, 2], co64, refs),
            trak(0, 3, b"mp4a", &[], &[1, 5], stco(16), vec![]),
        ]);
        let t = tracks(&data).unwrap();
        assert_eq!(t.iter().map(|t| (t.id, t.kind, t.size, t.first)).collect::<Vec<_>>(), [
            (1, *b"av01", (320, 200), (20, 50)),
            (2, *b"av01", (320, 200), (12, 37)),
            (3, *b"mp4a", (320, 200), (16, 17)),
        ]);
        assert!(t[0].properties.contains(&Property::A1op(3)));
        assert!(t[0].properties.contains(&Property::Colr(Colour::Nclx { primaries: 9, transfer: 16, matrix: 9, full_range: false })));
        assert_eq!((t[0].references.len(), &t[1].references), (0, &vec![(*b"auxl", vec![1, 7]), (*b"cdsc", vec![1])]));
        // A track whose first picture is not in the file, or that says too little, is left out.
        let odd = file(&[
            trak(0, 1, b"av01", &[], &[0, 1, 30], stco(1 << 20), vec![]),
            trak(0, 2, b"av01", &[], &[0, 0], stco(20), vec![]),
            trak(0, 3, b"av01", &[], &[0, 1, 30], vec![], vec![]),
            trak(0, 4, b"av01", &[], &[0, 1, 30], stco(20), vec![]),
        ]);
        assert_eq!(tracks(&odd).unwrap().iter().map(|t| t.id).collect::<Vec<_>>(), [4]);
        // Cut anywhere: tracks or none, never a panic; and no `moov`.
        for n in 0..data.len() {
            if let Ok(t) = tracks(&data[..n]) {
                assert!(t.iter().all(|t| t.first.1 <= n));
            }
        }
        assert!(tracks(&ftyp).is_err());
    }

    #[test]
    fn the_profile_is_the_items_own_or_its_first_tiles() {
        for (on, want) in [(0u8, None), (1, Some(&b"ICCDATA"[..])), (2, Some(&b"ICCDATA"[..])), (3, Some(&b"ICCDATA"[..]))] {
            let data = sample(on);
            let h = Heif::parse(&data).unwrap();
            assert_eq!(h.icc(2), want, "prof on {on}");
        }
    }

    #[test]
    fn a_box_past_its_parent_is_bad() {
        let mut data = sample(0);
        // The meta box claims 100 bytes more than the file has.
        let at = 24;
        assert_eq!(&data[at + 4..at + 8], b"meta");
        let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) + 100;
        data[at..at + 4].copy_from_slice(&size.to_be_bytes());
        let e = Heif::parse(&data).unwrap_err();
        assert!(e.0.contains("'meta'") && e.0.contains("runs past its parent"), "{e}");
        // Cut inside ipma: a field past its box.
        let data = sample(0);
        let ipma = data.windows(4).position(|w| w == b"ipma").unwrap() - 4;
        let mut cut = data.clone();
        let size = u32::from_be_bytes(cut[ipma..ipma + 4].try_into().unwrap());
        cut[ipma..ipma + 4].copy_from_slice(&(size - 3).to_be_bytes());
        assert!(Heif::parse(&cut).is_err());
        assert!(Heif::parse(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic\0\x01\x02\x03").is_err());
        assert!(Heif::parse(b"").is_err());
    }

    #[test]
    fn junk_after_ftyp_is_bad() {
        let mut junk = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic".to_vec();
        for _ in 0..4 {
            junk.extend(0u8..200);
        }
        assert!(Heif::parse(&junk).is_err());
    }

    const ICC: Option<&[u8]> = Some(b"ICCDATA");

    /// After `meta`, libheif stops at whatever it cannot walk and keeps the
    /// profile (measured 2026-12-20 on photo_p3.heic with each of these tails:
    /// Python's profile is there every time).
    #[test]
    fn damage_after_meta_keeps_the_profile() {
        let data = sample(2);
        assert_eq!(Heif::parse(&data).unwrap().outside_meta, None);
        let tails: [&[u8]; 6] = [
            &[0; 4],                                // too few bytes for a box (a box of size 0 needs 8)
            &[0; 3],                                // too few bytes for a box
            b"\0\0\x10\0free\0\0\0\0",              // a box that claims 4096 bytes and has 12
            b"\0\0\0\x04free",                      // a box shorter than its own header
            b"\0\0\0\x01mdat\0\0\x01\0",            // a 64-bit size cut short
            b"\0\0\0\x01mdat\0\0\x01\0\0\0\0\0abc", // a 64-bit size past the end
        ];
        for tail in tails {
            let d = cat(&[data.clone(), tail.to_vec()]);
            let h = Heif::parse(&d).unwrap_or_else(|e| panic!("{tail:?}: {e}"));
            assert_eq!(h.icc(2), ICC, "{tail:?}");
            assert_eq!(h.grid(2).unwrap(), Some(Grid { rows: 1, columns: 2, width: 256, height: 128 }));
            assert!(h.outside_meta.is_some(), "{tail:?}");
        }
        // A sound box after it, and a last box that runs to the end (size 0): nothing is wrong.
        for tail in [&b"\0\0\0\x0cfreeabcd"[..], &b"\0\0\0\0mdatabc"[..]] {
            let d = cat(&[data.clone(), tail.to_vec()]);
            let h = Heif::parse(&d).unwrap();
            assert_eq!((h.icc(2), h.outside_meta), (ICC, None), "{tail:?}");
        }
    }

    /// Before `meta`, the same damage makes libheif refuse the file (measured:
    /// no profile in Python), and so it is Bad here.
    #[test]
    fn damage_before_meta_is_bad() {
        let data = sample(2);
        for extra in [&b"\0\0\x10\0free"[..], b"\0\0\0\0free", b"\0\0\0\x04free"] {
            assert!(Heif::parse(&before_meta(&data, extra)).is_err(), "{extra:?}");
        }
        // The only `meta` with size 0 (to the end of the file): libheif refuses it
        // ("Cannot read meta box with unspecified size").
        let mut zero = data.clone();
        zero[24..28].copy_from_slice(&[0; 4]);
        assert!(Heif::parse(&zero).unwrap_err().0.contains("gives no size"));
        // libavif reads it: the same picture, when nothing comes after it.
        zero.truncate(data.len() - 8);
        let (h, whole) = (Heif::parse_avif(&zero).unwrap(), Heif::parse_avif(&data).unwrap());
        assert_eq!((h.icc(2), h.grid(2), h.outside_meta.clone()), (ICC, whole.grid(2), None));
        assert!(Heif::parse_avif(&before_meta(&zero, b"\0\0\0\0free")).is_err(), "another box that takes the rest");
        let d = before_meta(&data, b"\0\0\0\x0cfreeabcd");
        let h = Heif::parse(&d).unwrap();
        assert_eq!((h.icc(2), h.outside_meta), (ICC, None));
    }

    /// libheif reads the last `meta` (measured: photo.heic followed by
    /// photo_p3.heic's `meta` has the profile, the other way round none).
    #[test]
    fn the_last_meta_is_read() {
        let (plain, p3) = (sample(0), sample(2));
        let d = cat(&[plain.clone(), meta_of(&p3).to_vec()]);
        let h = Heif::parse(&d).unwrap();
        assert_eq!(h.icc(2), ICC);
        assert!(h.outside_meta.is_some());
        let d = cat(&[p3.clone(), meta_of(&plain).to_vec()]);
        let h = Heif::parse(&d).unwrap();
        assert_eq!(h.icc(2), None);
        // A junk `meta` before the last is not read; as the last it is Bad.
        let junk = cat(&[b"\0\0\0\x28meta".to_vec(), vec![0; 32]]);
        assert_eq!(Heif::parse(&cat(&[plain.clone(), junk.clone(), meta_of(&p3).to_vec()])).unwrap().icc(2), ICC);
        assert!(Heif::parse(&cat(&[p3.clone(), junk])).is_err());
        // A later `meta` running past the end is Bad; one of size 0 (to the end) is not taken.
        assert!(Heif::parse(&cat(&[p3.clone(), b"\0\0\x10\0meta\0\0\0\0".to_vec()])).is_err());
        let d = cat(&[p3.clone(), b"\0\0\0\0meta".to_vec(), meta_of(&plain)[8..].to_vec()]);
        let h = Heif::parse(&d).unwrap();
        assert_eq!(h.icc(2), ICC);
        assert!(h.outside_meta.is_some());
    }

    /// libheif's security limits (measured 2026-12-20 with Python's libvips:
    /// one over each, and the file is refused, so it shows no profile).
    #[test]
    fn libheifs_limits() {
        let ok = |more: More| Heif::parse(&sample_with(2, more)).map(|h| h.icc(2).is_some());
        assert_eq!(ok(More { items: MAX_ITEMS - 3, ..More::default() }), Ok(true));
        assert!(ok(More { items: MAX_ITEMS - 2, ..More::default() }).unwrap_err().0.contains("20001 items"));
        assert_eq!(ok(More { props: MAX_CHILDREN - 7, ..More::default() }), Ok(true));
        assert!(ok(More { props: MAX_CHILDREN - 6, ..More::default() }).unwrap_err().0.contains("'ipco' holds more than 101"));
        assert_eq!(ok(More { in_meta: MAX_CHILDREN - 7, ..More::default() }), Ok(true));
        assert!(ok(More { in_meta: MAX_CHILDREN - 6, ..More::default() }).unwrap_err().0.contains("'meta' holds more than 101"));
        assert_eq!(ok(More { in_iprp: MAX_CHILDREN - 2, ..More::default() }), Ok(true));
        assert!(ok(More { in_iprp: MAX_CHILDREN - 1, ..More::default() }).unwrap_err().0.contains("'iprp' holds more than 101"));
        let extents = |n: u16| ok(More { grid_extents: Some(n), ..More::default() });
        assert_eq!(extents(1), Ok(true));
        assert_eq!(extents(MAX_EXTENTS as u16), Ok(true));
        assert!(extents(MAX_EXTENTS as u16 + 1).unwrap_err().0.contains("33 extents"));
        // The crafted file of the P5-2 review: 65,535 extents of no bytes, each
        // the whole of the data. Refused while reading 'iloc', before any is kept.
        assert!(extents(u16::MAX).unwrap_err().0.contains("65535 extents"));
    }

    /// libheif refuses a reference to no item ("Input file has an 'iref' box
    /// with no references", measured 2026-12-20), so Python shows no profile.
    #[test]
    fn a_reference_to_no_item_is_bad() {
        let mut data = sample(2);
        let auxl = data.windows(4).position(|w| w == b"auxl").unwrap() + 4;
        assert_eq!(&data[auxl..auxl + 6], &[0, 3, 0, 1, 0, 2]);
        data[auxl + 3] = 0;
        assert!(Heif::parse(&data).unwrap_err().0.contains("'auxl' reference from item 3 to no item"));
    }

    /// An item's data is never longer than what it lies in, and the grid's
    /// layout is read from its first bytes only (the P5-2 review: 65,535
    /// extents of "to the end" made one copy of the file each).
    #[test]
    fn item_data_is_never_longer_than_the_file() {
        let one = sample_with(0, More { grid_extents: Some(1), ..More::default() });
        let h = Heif::parse(&one).unwrap();
        assert_eq!(h.item_data(1).unwrap(), one, "one extent from 0 of length 0: the whole file");
        assert_eq!(h.item_data(2).unwrap(), [0, 0, 0, 1, 0x01, 0x00, 0x00, 0x80], "the whole of idat");
        assert_eq!(h.item_data_head(1, 12).unwrap(), &one[..12]);
        assert_eq!(h.item_data_head(1, 0).unwrap(), b"");
        assert_eq!(h.grid(2).unwrap(), Some(Grid { rows: 1, columns: 2, width: 256, height: 128 }));
        let many = sample_with(0, More { grid_extents: Some(MAX_EXTENTS as u16), ..More::default() });
        let h = Heif::parse(&many).unwrap();
        let e = h.item_data(2).unwrap_err();
        assert!(e.0.contains("add up to more than the 8 bytes"), "{e}");
        assert_eq!(h.item_data_head(2, 12).unwrap_err(), e, "the head is checked as the whole");
        assert_eq!(h.grid(2).unwrap_err(), e);
    }
}
