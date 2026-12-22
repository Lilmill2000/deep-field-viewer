//! DCX, several PCX pictures in one file: the first: item F1 fills this in with a port of Pillow's reader.

use std::path::Path;

use super::super::Read;
use crate::budget::Budget;
use crate::sniff::Kind;

/// F1 turns this on.
pub const READY: bool = false;

pub fn read(file: &Path, data: &[u8], budget: Budget) -> Read {
    let _ = (file, data, budget);
    super::not_yet(Kind::Dcx)
}
