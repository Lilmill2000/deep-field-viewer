//! PDF pages, drawn by hayro: item F18 fills this in (PHASE6_DESIGN 5.3). F4
//! names the kind (`Kind::Pdf`) and calls this from `rare::plan`.
#![allow(dead_code)] // (until F4 calls it)

use std::path::Path;

use crate::budget::Budget;
use crate::error::Error;
use crate::planner::Planned;
use crate::sniff::Kind;

/// F18 turns this on.
pub const READY: bool = false;

/// Page `how::asked().page` at `how::asked().size`, or at the page's own size. The
/// header's `pages` is the document's count. Planned as `Plan::Bands` for the
/// same reason as an SVG. `Ok(None)`: not a PDF.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Planned>, Error> {
    let _ = (path, kind, budget);
    Ok(None)
}
