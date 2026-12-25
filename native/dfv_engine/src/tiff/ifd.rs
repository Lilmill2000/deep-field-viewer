//! A hand-written reader for the first IFD of a classic or BigTIFF file, in
//! either byte order: only the tags the engine uses (design §5.3), read the
//! way tifffile reads them (tifffile 2026.11.26, `TiffFile.__init__`,
//! `TiffPages._seek`, `TiffPage.__init__`, `TiffTag._read_value`).
//!
//! - The header: `II`, `EP` (little-endian) or `MM`; version 42 (classic),
//!   43 (BigTIFF, offset size 8) or 0x4352 (DNG DCP, read as classic).
//!   tifffile reads the camera variants 0x55, 0x4F52, 0x5352 and 0x4E31 too;
//!   here they are refused (`Variety`).
//! - The IFD: a tag count over 4096, or entries cut off by the end of the
//!   file, make the IFD unreadable, as in tifffile. An entry of a type
//!   tifffile does not know is skipped, as tifffile skips it. When a tag is
//!   listed twice the first one counts.
//! - Values are read only when asked for. One whose offset is below 8 is
//!   absent (tifffile drops it). One that lies past the end of the file is
//!   `Value::Past`: the planner reports the file as incomplete (design §5.3,
//!   a deliberate difference: tifffile drops that tag too), while
//!   `plain_tiff` takes the tag as absent, as tifffile does.

use std::fs::File;
use std::io;

/// Somewhere to read a TIFF from: a file (positional reads) or bytes.
pub trait Source {
    fn size(&self) -> u64;
    /// Read into `buf` from `offset`: fewer bytes only at the end of the source.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
}

/// Bytes in memory (`&data` of a `&[u8]` is a `&dyn Source`).
impl Source for &[u8] {
    fn size(&self) -> u64 {
        self.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let start = offset.min(self.len() as u64) as usize;
        let n = buf.len().min(self.len() - start);
        buf[..n].copy_from_slice(&self[start..start + n]);
        Ok(n)
    }
}

/// A file and its size (taken once: the size tifffile's `FileHandle` holds).
pub struct FileSource {
    pub file: File,
    pub size: u64,
}

impl Source for FileSource {
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut got = 0;
        while got < buf.len() {
            match crate::sys::read_at(&self.file, &mut buf[got..], offset + got as u64) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(got)
    }
}

/// Why the first IFD can't be read.
#[derive(Debug)]
pub enum IfdError {
    /// The file is not a TIFF tifffile could read (its words, roughly).
    Structure(String),
    /// A TIFF variant tifffile reads and this reader doesn't.
    Variety(String),
    /// Reading the file failed.
    Io(io::Error),
}

impl From<io::Error> for IfdError {
    fn from(e: io::Error) -> IfdError {
        IfdError::Io(e)
    }
}

/// The file's header: byte order, layout and where the first IFD is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub little: bool,
    pub big: bool,
    /// Where the first IFD's offset is stored, and the offset itself.
    pub first: u64,
}

impl Layout {
    pub(super) fn u16(&self, b: &[u8]) -> u16 {
        let a = [b[0], b[1]];
        if self.little { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }
    }
    pub(super) fn u32(&self, b: &[u8]) -> u32 {
        let a = [b[0], b[1], b[2], b[3]];
        if self.little { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
    }
    pub(super) fn u64(&self, b: &[u8]) -> u64 {
        let a = b[..8].try_into().unwrap();
        if self.little { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) }
    }
    /// An offset (4 bytes classic, 8 BigTIFF).
    pub(super) fn offset(&self, b: &[u8]) -> u64 {
        if self.big { self.u64(b) } else { self.u32(b) as u64 }
    }
    pub(super) fn offset_size(&self) -> usize {
        if self.big { 8 } else { 4 }
    }
    pub(super) fn tagno_size(&self) -> usize {
        if self.big { 8 } else { 2 }
    }
    pub(super) fn tag_size(&self) -> usize {
        if self.big { 20 } else { 12 }
    }
}

/// The items as a list, or the OutOfMemory error.
pub(super) fn list<T>(items: impl ExactSizeIterator<Item = T>) -> io::Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(items.len())?;
    v.extend(items);
    Ok(v)
}

/// Read exactly `n` bytes at `offset`, or fewer at the end of the source.
fn read(src: &dyn Source, offset: u64, n: usize) -> io::Result<Vec<u8>> {
    let mut buf = list((0..n).map(|_| 0u8))?;
    let got = src.read_at(offset, &mut buf)?;
    buf.truncate(got);
    Ok(buf)
}

/// The header (tifffile's `TiffFile.__init__`).
pub fn layout(src: &dyn Source) -> Result<Layout, IfdError> {
    let head = read(src, 0, 16)?;
    let little = match head.get(..2) {
        Some(b"II") | Some(b"EP") => true,
        Some(b"MM") => false,
        _ => return Err(IfdError::Structure(format!("not a TIFF file: header={:?}", Bytes(&head[..head.len().min(4)])))),
    };
    if head.len() < 4 {
        return Err(IfdError::Structure("unpack_from requires a buffer of at least 4 bytes".into()));
    }
    let mut lay = Layout { little, big: false, first: 0 };
    let version = lay.u16(&head[2..]);
    match version {
        43 => {
            if head.len() < 16 {
                return Err(IfdError::Structure("the BigTIFF header is cut short".into()));
            }
            let (size, zero) = (lay.u16(&head[4..]), lay.u16(&head[6..]));
            if zero != 0 || size != 8 {
                return Err(IfdError::Structure(format!("invalid BigTIFF offset size ({size}, {zero})")));
            }
            lay.big = true;
            lay.first = lay.u64(&head[8..]);
        }
        42 | 0x4352 => {
            if head.len() < 8 {
                return Err(IfdError::Structure("unpack requires a buffer of 4 bytes".into()));
            }
            lay.first = lay.u32(&head[4..]) as u64;
        }
        0x55 | 0x4F52 | 0x5352 | 0x4E31 => {
            return Err(IfdError::Variety(format!("TIFF variant 0x{version:04X} (a camera's RAW or NIFF file)")));
        }
        _ => return Err(IfdError::Structure(format!("invalid TIFF version={version}"))),
    }
    Ok(lay)
}

/// Bytes shown as Python shows them (for the words of an error).
struct Bytes<'a>(&'a [u8]);

impl std::fmt::Debug for Bytes<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("b'")?;
        for &b in self.0 {
            match b {
                b'\\' => f.write_str("\\\\")?,
                b'\'' => f.write_str("\\'")?,
                0x20..=0x7e => write!(f, "{}", b as char)?,
                b'\t' => f.write_str("\\t")?,
                b'\n' => f.write_str("\\n")?,
                b'\r' => f.write_str("\\r")?,
                _ => write!(f, "\\x{b:02x}")?,
            }
        }
        f.write_str("'")
    }
}

/// One IFD entry, its value not read yet.
#[derive(Clone, Debug)]
pub struct Entry {
    pub tag: u16,
    pub typ: u16,
    pub count: u64,
    /// The entry's value field (4 or 8 bytes): the value itself when it fits.
    field: [u8; 8],
}

/// Bytes a value of TIFF type `typ` takes (tifffile's DATA_FORMATS), or None
/// for a type tifffile does not know.
pub fn type_size(typ: u16) -> Option<u64> {
    Some(match typ {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 | 16 | 17 | 18 => 8,
        _ => return None,
    })
}

/// A tag's value as read.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Not in the IFD (or dropped as tifffile drops it).
    Absent,
    /// Its data lies past the end of the file: it would end at byte `end`.
    Past { end: u128 },
    /// The raw bytes, in the file's byte order.
    Bytes(Vec<u8>),
}

/// The first IFD of a TIFF.
#[derive(Clone)]
pub struct Ifd {
    pub layout: Layout,
    /// Where the IFD starts.
    pub offset: u64,
    pub entries: Vec<Entry>,
    /// The next IFD's offset, None when it could not be read.
    pub next: Option<u64>,
    /// libtiff's `TIFFReadDirectoryCheckOrder` would warn: the tags, as the
    /// file lists them (each one, before any is dropped), are not in
    /// strictly ascending order.
    pub unsorted: bool,
    file_size: u64,
}

/// Read the IFD at `lay.first` (tifffile's `TiffPages.__init__` and
/// `TiffPage.__init__`).
pub fn first_ifd(src: &dyn Source, lay: Layout) -> Result<Ifd, IfdError> {
    let size = src.size();
    let offset = lay.first;
    if offset == 0 {
        return Err(IfdError::Structure("the TIFF file contains no pages".into()));
    }
    if offset >= size {
        return Err(IfdError::Structure(format!("invalid offset to first page {offset}")));
    }
    let entries_at = offset + lay.tagno_size() as u64;
    let tagno = read(src, offset, lay.tagno_size())?;
    if tagno.len() < lay.tagno_size() {
        return Err(IfdError::Structure(format!("corrupted tag list @{offset}")));
    }
    let tagno = if lay.big { lay.u64(&tagno) } else { lay.u16(&tagno) as u64 };
    if tagno > 4096 {
        return Err(IfdError::Structure(format!("suspicious number of tags {tagno}")));
    }
    let want = tagno as usize * lay.tag_size();
    let data = read(src, entries_at, want + lay.offset_size())?;
    if data.len() < want {
        return Err(IfdError::Structure("corrupted IFD structure".into()));
    }
    let mut entries: Vec<Entry> = Vec::new();
    entries.try_reserve_exact(tagno as usize).map_err(io::Error::from)?;
    let (mut unsorted, mut least) = (false, 0u32);
    for raw in data[..want].chunks_exact(lay.tag_size()) {
        let tag = lay.u16(raw);
        unsorted |= (tag as u32) < least;
        least = tag as u32 + 1;
        let typ = lay.u16(&raw[2..]);
        let (count, value) = if lay.big { (lay.u64(&raw[4..]), &raw[12..20]) } else { (lay.u32(&raw[4..]) as u64, &raw[8..12]) };
        if type_size(typ).is_none() {
            continue; // tifffile: "invalid data type", the tag is skipped
        }
        if entries.iter().any(|e| e.tag == tag) {
            continue;
        }
        let mut field = [0u8; 8];
        field[..value.len()].copy_from_slice(value);
        entries.push(Entry { tag, typ, count, field });
    }
    let next = (data.len() >= want + lay.offset_size()).then(|| lay.offset(&data[want..]));
    Ok(Ifd { layout: lay, offset, entries, next, unsorted, file_size: size })
}

impl Ifd {
    pub fn entry(&self, tag: u16) -> Option<&Entry> {
        self.entries.iter().find(|e| e.tag == tag)
    }

    pub fn has(&self, tag: u16) -> bool {
        self.entry(tag).is_some()
    }

    /// Where a tag's value lies in the file and its length, if that isn't in the
    /// entry itself. (Whether the file goes so far isn't looked up.)
    pub(crate) fn place(&self, tag: u16) -> Option<(u64, u64)> {
        let e = self.entry(tag)?;
        let len = e.count.checked_mul(type_size(e.typ)?)?;
        (len > self.layout.offset_size() as u64).then(|| (self.layout.offset(&e.field), len))
    }

    /// The raw bytes of a tag's value (tifffile's `_read_value` bounds).
    pub fn value(&self, src: &dyn Source, tag: u16) -> io::Result<Value> {
        let Some(e) = self.entry(tag) else { return Ok(Value::Absent) };
        let Some(each) = type_size(e.typ) else { return Ok(Value::Absent) };
        let bytes = e.count as u128 * each as u128;
        let inline = self.layout.offset_size() as u128;
        if bytes <= inline {
            return Ok(Value::Bytes(e.field[..bytes as usize].to_vec()));
        }
        let at = self.layout.offset(&e.field);
        if at < 8 {
            return Ok(Value::Absent);
        }
        let end = at as u128 + bytes;
        if end > self.file_size as u128 {
            return Ok(Value::Past { end });
        }
        let data = read(src, at, bytes as usize)?;
        if (data.len() as u128) < bytes {
            // The file got shorter since its size was taken.
            return Ok(Value::Past { end });
        }
        Ok(Value::Bytes(data))
    }

    /// A tag's values as numbers: whole numbers for the integer types,
    /// numerator and denominator in turn for the rational ones, and the
    /// floats as they are. Absent, Past or Other (a type whose values are not
    /// numbers here: ASCII and UNDEFINED).
    pub fn numbers(&self, src: &dyn Source, tag: u16) -> io::Result<Numbers> {
        let typ = match self.entry(tag) {
            Some(e) => e.typ,
            None => return Ok(Numbers::Absent),
        };
        let raw = match self.value(src, tag)? {
            Value::Absent => return Ok(Numbers::Absent),
            Value::Past { end } => return Ok(Numbers::Past { end }),
            Value::Bytes(b) => b,
        };
        let l = &self.layout;
        let out: Vec<f64> = match typ {
            1 => list(raw.iter().map(|&b| b as f64))?,
            6 => list(raw.iter().map(|&b| b as i8 as f64))?,
            3 => list(raw.chunks_exact(2).map(|c| l.u16(c) as f64))?,
            8 => list(raw.chunks_exact(2).map(|c| l.u16(c) as i16 as f64))?,
            4 | 13 => list(raw.chunks_exact(4).map(|c| l.u32(c) as f64))?,
            9 => list(raw.chunks_exact(4).map(|c| l.u32(c) as i32 as f64))?,
            5 => list(raw.chunks_exact(4).map(|c| l.u32(c) as f64))?,
            10 => list(raw.chunks_exact(4).map(|c| l.u32(c) as i32 as f64))?,
            11 => list(raw.chunks_exact(4).map(|c| f32::from_bits(l.u32(c)) as f64))?,
            12 => list(raw.chunks_exact(8).map(|c| f64::from_bits(l.u64(c))))?,
            16 | 18 => {
                // Exact as u64: kept apart (`whole`), as f64 would round them.
                let whole: Vec<u64> = list(raw.chunks_exact(8).map(|c| l.u64(c)))?;
                return Ok(Numbers::Whole(whole));
            }
            17 => list(raw.chunks_exact(8).map(|c| l.u64(c) as i64 as f64))?,
            _ => return Ok(Numbers::Other),
        };
        // Whole numbers that fit in a u64 exactly are given as such.
        if matches!(typ, 1 | 3 | 4 | 13) {
            return Ok(Numbers::Whole(list(out.iter().map(|&v| v as u64))?));
        }
        if matches!(typ, 6 | 8 | 9 | 17) {
            return Ok(Numbers::Signed(list(out.iter().map(|&v| v as i64))?));
        }
        Ok(Numbers::Float(out))
    }
}

/// A tag's values (see `Ifd::numbers`).
#[derive(Clone, Debug, PartialEq)]
pub enum Numbers {
    Absent,
    Past { end: u128 },
    /// BYTE, SHORT, LONG, IFD, LONG8, IFD8.
    Whole(Vec<u64>),
    /// SBYTE, SSHORT, SLONG, SLONG8.
    Signed(Vec<i64>),
    /// RATIONAL and SRATIONAL (numerator, denominator, ...), FLOAT, DOUBLE.
    Float(Vec<f64>),
    /// ASCII or UNDEFINED.
    Other,
}

impl Numbers {
    /// As f64s, whatever the type (None for Absent, Past and Other).
    pub fn floats(&self) -> Option<Vec<f64>> {
        match self {
            Numbers::Whole(v) => Some(v.iter().map(|&x| x as f64).collect()),
            Numbers::Signed(v) => Some(v.iter().map(|&x| x as f64).collect()),
            Numbers::Float(v) => Some(v.clone()),
            _ => None,
        }
    }
}

/// How many pages tifffile's `len(tif.pages)` finds, as far as telling one
/// from more goes (`TiffPages._seek`): the chain stops at a next offset of 0,
/// one past the end of the file, or one whose tag count can't be read or is
/// over 4096. A first IFD that points back at itself is one page (tifffile's
/// loop check). Answers 1 or 2 (2: two or more).
pub fn pages(src: &dyn Source, ifd: &Ifd) -> io::Result<u32> {
    let Some(next) = ifd.next else { return Ok(1) };
    if next == 0 || next >= src.size() || next == ifd.offset {
        return Ok(1);
    }
    let lay = ifd.layout;
    let tagno = read(src, next, lay.tagno_size())?;
    if tagno.len() < lay.tagno_size() {
        return Ok(1);
    }
    let tagno = if lay.big { lay.u64(&tagno) } else { lay.u16(&tagno) as u64 };
    Ok(if tagno > 4096 { 1 } else { 2 })
}
