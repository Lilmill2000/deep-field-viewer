//! JPEG-LS, through pure_jpegls: item F13 fills this in (PHASE6_DESIGN 5.3).
//! S4 puts the call into `rare::plan`.

use crate::budget::Budget;
use crate::rare::{dropped_kind, Read};
use crate::small::Refused;
use crate::sniff::Kind;

/// F13 turns this on.
pub const READY: bool = false;

/// The picture in `data`, a whole file.
pub fn read(data: &[u8], budget: Budget) -> Read {
    let _ = (data, budget);
    Err(Refused::Error(dropped_kind(Kind::JpegLs)))
}
