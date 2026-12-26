//! What a file says about its picture beside the pixels: the EXIF, XMP and
//! IPTC blocks, taken along when a picture is saved in another format
//! (PHASE6_DESIGN 6.4). `holders` knows where each kind of file keeps them,
//! `exif`, `xmp` and `iptc` read and correct one block each, and `wrap` puts
//! them the way each target wants them. `export::details` calls all of it, once
//! for each file saved.
//!
//! A block that is damaged is left out, or its bad part is: it never stops a
//! picture from being opened or saved. No block larger than [`MAX_BLOCK`] is
//! taken along, and nothing here asks for more memory at once than that and a
//! few hundred KB; memory that can't be had leaves the block out too.

pub mod exif;
pub(crate) mod holders;
pub mod iptc;
pub mod wrap;
pub mod xmp;

use std::path::Path;

pub(crate) use self::holders::{boxes, UUID_CANON};
use self::holders::{Source, What};
use crate::error::Error;
use crate::mapped::{Mapped, Reading};
use crate::sniff::Kind;

/// The largest block taken along. (EXIF is a few KB to 200 KB in cameras'
/// files, XMP up to some MB where a phone keeps a depth map in it.)
pub const MAX_BLOCK: usize = 32 << 20;

/// What is removed is removed: the panel may show its two ticks.
pub const READY: bool = true;

/// Whether a saved file says where the picture was taken unless the user has it
/// left out. **This line alone decides it**, for `convert`, for its help and for
/// whoever starts from `Remove::default()`.
pub const KEEP_LOCATION: bool = true;

/// The blocks of one file, each as the standards define it, without what a
/// file format wraps around it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    /// A TIFF structure (`II*\0` or `MM\0*` first).
    pub exif: Option<Vec<u8>>,
    /// The XMP packet, UTF-8.
    pub xmp: Option<Vec<u8>>,
    /// The IPTC records (0x1C first).
    pub iptc: Option<Vec<u8>>,
}

/// What the user wants left out of a saved file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Remove {
    pub location: bool,
    pub all: bool,
}

impl Default for Remove {
    fn default() -> Remove {
        Remove { location: !KEEP_LOCATION, all: false }
    }
}

/// Some of the three blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Blocks {
    pub exif: bool,
    pub xmp: bool,
    pub iptc: bool,
}

impl Blocks {
    pub fn any(self) -> bool {
        self != Blocks::default()
    }

    /// These and those of `other`.
    pub fn with(self, other: Blocks) -> Blocks {
        Blocks { exif: self.exif || other.exif, xmp: self.xmp || other.xmp, iptc: self.iptc || other.iptc }
    }

    /// Those of these that `other` hasn't.
    pub fn without(self, other: Blocks) -> Blocks {
        Blocks { exif: self.exif && !other.exif, xmp: self.xmp && !other.xmp, iptc: self.iptc && !other.iptc }
    }

    /// Their names in a sentence.
    pub fn words(self) -> &'static str {
        match (self.exif, self.xmp, self.iptc) {
            (true, false, false) => "EXIF",
            (false, true, false) => "XMP",
            (false, false, true) => "IPTC",
            (true, true, false) => "EXIF and XMP",
            (true, false, true) => "EXIF and IPTC",
            (false, true, true) => "XMP and IPTC",
            _ => "EXIF, XMP and IPTC",
        }
    }
}

impl Meta {
    pub const NONE: Meta = Meta { exif: None, xmp: None, iptc: None };

    /// The blocks in `data`, a whole file of `kind`.
    pub fn read(kind: Kind, data: &[u8]) -> Meta {
        Meta::read_told(kind, data).0
    }

    /// `read`, and the blocks that aren't in it, or not whole, though they are
    /// there: they are longer than [`MAX_BLOCK`], or than the memory to be had.
    pub fn read_told(kind: Kind, data: &[u8]) -> (Meta, Blocks) {
        Meta::of_page(kind, data, None)
    }

    /// `read_told` of the picture whose directory lies at `page` in a TIFF.
    fn of_page(kind: Kind, data: &[u8], page: Option<u64>) -> (Meta, Blocks) {
        let source = Source::new(kind, data, page);
        let meta = Meta { exif: source.find(What::Exif), xmp: xmp::found(&source), iptc: iptc::found(&source) };
        (meta, source.long())
    }

    /// The blocks of the file `file` of `kind`. It is mapped, as the engine
    /// opens files: of a RAW of 100 MB or a TIFF of 2 GB only the pages that
    /// hold the blocks, and the way to them, are read. One that can't be
    /// mapped (some network drives) is read up to 256 MB; a larger one, or one
    /// that can't be opened, has none.
    /// (A RAW that is shown by its camera's JPEG counts as a JPEG, but its file
    /// isn't one: that JPEG often says less than the RAW does.)
    pub fn of_file(kind: Kind, file: &Path) -> Meta {
        Meta::of_file_told(kind, file, 0).map_or(Meta::NONE, |(meta, _)| meta)
    }

    /// `of_file`, with what `read_told` says besides. `page` (from 0): a TIFF's
    /// says itself what is of it alone; of other kinds only the first has any. An error
    /// when the file can't be opened, or its drive went away meanwhile (`mapped::lost_error`):
    /// then nothing of what was read is worth anything.
    pub fn of_file_told(kind: Kind, file: &Path, page: u32) -> Result<(Meta, Blocks), Error> {
        Reading::default().run(|| Ok(Meta::in_file(kind, &Mapped::open(file, 0, "")?, page)))
    }

    fn in_file(kind: Kind, data: &[u8], page: u32) -> (Meta, Blocks) {
        let kind = if kind == Kind::Jpeg && !data.starts_with(b"\xFF\xD8") { Kind::Raw } else { kind };
        if page == 0 {
            return Meta::read_told(kind, data);
        }
        let at = if kind == Kind::Tiff { crate::tiff::pages::place(&data, page) } else { None };
        at.map(|at| Meta::of_page(kind, data, Some(at))).unwrap_or_default()
    }

    /// Their bytes in all.
    pub fn len(&self) -> u64 {
        [&self.exif, &self.xmp, &self.iptc].map(|b| b.as_ref().map_or(0, |b| b.len() as u64)).iter().sum()
    }

    /// Those that are there.
    pub fn blocks(&self) -> Blocks {
        Blocks { exif: self.exif.is_some(), xmp: self.xmp.is_some(), iptc: self.iptc.is_some() }
    }

    /// The blocks for a saved picture of `width` x `height` upright pixels,
    /// without what `remove` names.
    pub fn for_saving(&self, width: u32, height: u32, remove: Remove) -> Meta {
        if remove.all {
            return Meta::NONE;
        }
        Meta {
            exif: self.exif.as_deref().and_then(|b| exif::for_saving(b, width, height, remove.location)),
            xmp: self.xmp.as_deref().and_then(|b| xmp::for_saving(b, width, height, remove.location)),
            iptc: self.iptc.as_deref().and_then(|b| iptc::for_saving(b, remove.location)),
        }
    }
}

/// `data` in memory of its own; None when it is too large or there is none.
fn copy(data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    put(&mut out, data)?;
    Some(out)
}

/// `more` after what `out` holds; None when that grows too large, or there is
/// no memory for it.
fn put(out: &mut Vec<u8>, more: &[u8]) -> Option<()> {
    let left = MAX_BLOCK.checked_sub(out.len()).filter(|&n| n >= more.len())?;
    if out.capacity() - out.len() < more.len() {
        out.try_reserve_exact(more.len().max(out.len()).min(left)).ok()?;
    }
    out.extend_from_slice(more);
    Some(())
}

fn be16(data: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(data.get(at..at.checked_add(2)?)?.try_into().ok()?) as usize)
}

fn be32(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(data.get(at..at.checked_add(4)?)?.try_into().ok()?) as usize)
}
