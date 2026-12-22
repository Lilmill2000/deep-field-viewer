//! The EXIF block: item M1 fills this in.

use crate::sniff::Kind;

/// The block in `data`, a whole file of `kind`; None when it has none, or
/// none that can be read.
pub fn find(kind: Kind, data: &[u8]) -> Option<Vec<u8>> {
    let _ = (kind, data);
    None
}

/// The block for a saved picture: Orientation 1, the sizes corrected, the
/// small picture inside dropped, with `no_location` the GPS part too;
/// everything else as it was. None when it can't be read.
pub fn for_saving(block: &[u8], width: u32, height: u32, no_location: bool) -> Option<Vec<u8>> {
    let _ = (block, width, height, no_location);
    None
}
