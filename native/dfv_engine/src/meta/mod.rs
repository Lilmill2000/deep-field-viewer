//! What a file says about its picture beside the pixels: the EXIF, XMP and
//! IPTC blocks, taken along when a picture is saved in another format
//! (PHASE6_DESIGN 6.4). `holders` knows where each kind of file keeps them,
//! `exif`, `xmp` and `iptc` read and correct one block each, and `wrap` puts
//! them the way each target wants them (M2 has the writers call it).
//!
//! A block that is damaged is left out, or its bad part is: it never stops a
//! picture from being opened or saved. No block larger than [`MAX_BLOCK`] is
//! taken along, and nothing here asks for more memory at once than that and a
//! few hundred KB; memory that can't be had leaves the block out too.

pub mod exif;
mod holders;
pub mod iptc;
pub mod wrap;
pub mod xmp;

use std::path::Path;

use self::holders::{Source, What};
use crate::mapped::Mapped;
use crate::sniff::Kind;

/// The largest block taken along. (EXIF is a few KB to 200 KB in cameras'
/// files, XMP up to some MB where a phone keeps a depth map in it.)
pub const MAX_BLOCK: usize = 32 << 20;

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

/// What the user wants left out of a saved file. Neither by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Remove {
    pub location: bool,
    pub all: bool,
}

impl Meta {
    pub const NONE: Meta = Meta { exif: None, xmp: None, iptc: None };

    /// The blocks in `data`, a whole file of `kind`.
    pub fn read(kind: Kind, data: &[u8]) -> Meta {
        let source = Source::new(kind, data);
        Meta { exif: source.find(What::Exif), xmp: xmp::found(&source), iptc: iptc::found(&source) }
    }

    /// The blocks of the file `file` of `kind`. It is mapped, as the engine
    /// opens files: of a RAW of 100 MB or a TIFF of 2 GB only the pages that
    /// hold the blocks, and the way to them, are read. One that can't be
    /// mapped (some network drives) is read up to 256 MB; a larger one, or one
    /// that can't be opened, has none.
    pub fn of_file(kind: Kind, file: &Path) -> Meta {
        Mapped::open(file, 0, "").map_or(Meta::NONE, |data| Meta::read(kind, &data))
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
