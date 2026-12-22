//! More kinds to read, as far as time allows (PHASE6_DESIGN 6.1, tier 2:
//! WBMP, DICOM, XCF, OpenRaster, Krita, IFF, DPX, ANI, PICT, PaintShop Pro,
//! the preview inside an EPS). Item F17 fills this in, one at a time: each
//! gets a flag here, its `Kind` in `sniff` and its row in `kinds`.

use std::path::Path;

use super::{dropped_kind, Read};
use crate::budget::Budget;
use crate::small::Refused;
use crate::sniff::Kind;

/// WBMP is read. (F17; the others get a flag of their own beside it.)
pub const WBMP: bool = false;

/// Whether `kind` is one of these and its reader is built.
pub const fn ready(kind: Kind) -> bool {
    let _ = kind;
    false
}

/// Read `data`, the whole of `file`, as `kind`. (The name is for messages.)
pub fn read(kind: Kind, file: &Path, data: &[u8], budget: Budget) -> Read {
    let _ = (file, data, budget);
    Err(Refused::Error(dropped_kind(kind)))
}
