//! SVG and SVGZ, drawn by resvg: item F7 fills this in (PHASE6_DESIGN 5.3).
#![allow(dead_code)] // (until S4 calls it)

use std::path::Path;

use crate::budget::Budget;
use crate::error::Error;
use crate::planner::Planned;
use crate::sniff::Kind;

/// F7 turns this on: then the kind is opened, listed and offered.
pub const READY: bool = false;

/// The picture at `how::asked().size`, or at the size the file names. Planned
/// as `Plan::Bands`, so that F19 can have only the visible part drawn again at
/// a bigger size. `Ok(None)`: not an SVG.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Planned>, Error> {
    let _ = (path, kind, budget);
    Ok(None)
}
