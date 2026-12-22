//! A camera RAW's sensor data, developed by the same reader on every system:
//! item F10 fills this in with the reader that F9 chooses (PHASE6_DESIGN 5.2).
#![allow(dead_code)] // (until S4 calls it)

use std::path::Path;

use crate::budget::Budget;
use crate::error::Error;
use crate::planner::Planned;
use crate::sniff::Kind;

/// F10 turns this on: until then RAW is read by Windows' codec, on Windows only.
pub const READY: bool = false;

/// The developed picture. (The camera's own JPEG is `Store::open_how`'s
/// business: it never comes here.) `Ok(None)`: not a RAW this reader takes.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Planned>, Error> {
    let _ = (path, kind, budget);
    Ok(None)
}
