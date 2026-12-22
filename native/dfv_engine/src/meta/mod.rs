//! What a file says about its picture beside the pixels: the EXIF, XMP and
//! IPTC blocks, taken along when a picture is saved in another format
//! (PHASE6_DESIGN 6.4). Item M1 fills in the three files; M2 has each writer
//! put the blocks into its files in the format's own way.
//!
//! A block that is damaged is left out: it never stops a picture from being
//! opened or saved.

pub mod exif;
pub mod iptc;
pub mod xmp;

use crate::sniff::Kind;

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
        Meta { exif: exif::find(kind, data), xmp: xmp::find(kind, data), iptc: iptc::find(kind, data) }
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
