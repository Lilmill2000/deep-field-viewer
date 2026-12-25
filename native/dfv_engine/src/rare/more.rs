//! More kinds to read (PHASE6_DESIGN 6.1, tier 2; item F17), each in a file of
//! its own in `more/`, written from the formats' public descriptions. A kind is
//! here once its reader is built and was checked against another program's files
//! or readers; it has its `Kind` in `sniff` and its row in `kinds`.

mod ani;
mod dicom;
mod dpx;
mod eps;
mod iff;
mod pict;
mod wbmp;
mod xcf;

use std::path::Path;

use super::{dropped_kind, Read};
use crate::budget::Budget;
use crate::small::Refused;
use crate::sniff::{extension, Kind};

/// Whether `kind` is one of these.
pub const fn ready(kind: Kind) -> bool {
    matches!(kind, Kind::Wbmp | Kind::Dpx | Kind::Iff | Kind::Xcf | Kind::Dicom | Kind::Ani | Kind::Pict | Kind::Eps)
}

/// Which of these a file is, by its first bytes and its name's ending. Asked
/// last: none of the other kinds is taken for one of them.
pub fn sniff(head: &[u8], ext: &str) -> Option<Kind> {
    Some(match head {
        _ if ext == ".wbmp" && wbmp::is(head) => Kind::Wbmp,
        _ if dpx::is(head) => Kind::Dpx,
        _ if iff::is(head) => Kind::Iff,
        _ if xcf::is(head) => Kind::Xcf,
        _ if dicom::is(head, ext) => Kind::Dicom,
        _ if ani::is(head) => Kind::Ani,
        _ if pict::is(head, ext) => Kind::Pict,
        _ if eps::is(head, ext) => Kind::Eps,
        _ => return None,
    })
}

/// Read `data`, the whole of `file`, as `kind`. (The name is for messages.)
pub fn read(kind: Kind, file: &Path, data: &[u8], budget: Budget) -> Read {
    match kind {
        Kind::Wbmp => wbmp::read(data, budget),
        Kind::Dpx => dpx::read(data, budget),
        Kind::Iff => iff::read(data, budget),
        Kind::Xcf => xcf::read(data, budget),
        Kind::Dicom => dicom::read(data, budget),
        Kind::Ani => ani::read(file, data, budget),
        Kind::Pict => pict::read(&extension(file), data, budget),
        Kind::Eps => eps::read(data, budget),
        _ => Err(Refused::Error(dropped_kind(kind))),
    }
}
