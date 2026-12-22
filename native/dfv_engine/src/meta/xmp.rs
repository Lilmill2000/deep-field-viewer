//! The XMP packet: item M1 fills this in.

use crate::sniff::Kind;

/// The packet in `data`, a whole file of `kind`; None when it has none.
pub fn find(kind: Kind, data: &[u8]) -> Option<Vec<u8>> {
    let _ = (kind, data);
    None
}

/// The packet for a saved picture: what it says of orientation and size
/// corrected, with `no_location` the place taken out; everything else as it
/// was. None when it can't be read.
pub fn for_saving(block: &[u8], width: u32, height: u32, no_location: bool) -> Option<Vec<u8>> {
    let _ = (block, width, height, no_location);
    None
}
