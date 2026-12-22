//! The IPTC records: item M1 fills this in.

use crate::sniff::Kind;

/// The records in `data`, a whole file of `kind`; None when it has none.
pub fn find(kind: Kind, data: &[u8]) -> Option<Vec<u8>> {
    let _ = (kind, data);
    None
}

/// The records for a saved picture: as they were, with `no_location` without
/// the place names. None when they can't be read.
pub fn for_saving(block: &[u8], no_location: bool) -> Option<Vec<u8>> {
    let _ = (block, no_location);
    None
}
