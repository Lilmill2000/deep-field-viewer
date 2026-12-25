//! The ten old kinds that 1.1.0 read through Pillow (PHASE6_DESIGN 6.1, tier
//! 2), each a port of Pillow's reader in a file of its own. Items F1 (SGI, Sun
//! raster, MSP, DCX, XBM, XPM) and F2 (ICNS, BLP, IM, Photo CD) fill the files
//! in; nothing here changes then: a file's `READY` makes its kind appear.

mod blp;
mod dcx;
mod icns;
mod im;
mod msp;
mod pcd;
pub(super) mod rows;
mod sgi;
mod sun;
pub(crate) mod xbm;
pub(crate) mod xpm;

use std::path::Path;
use std::sync::Arc;

pub(super) use rows::make;

use super::{dropped_kind, Read};
use crate::budget::Budget;
use crate::mapped::Mapped;
use crate::small::Refused;
use crate::sniff::Kind;

/// Whether `kind` is one of the ten and its reader is built.
pub const fn ready(kind: Kind) -> bool {
    match kind {
        Kind::Icns => icns::READY,
        Kind::Sgi => sgi::READY,
        Kind::Xbm => xbm::READY,
        Kind::Xpm => xpm::READY,
        Kind::Sun => sun::READY,
        Kind::Msp => msp::READY,
        Kind::Dcx => dcx::READY,
        Kind::Blp => blp::READY,
        Kind::Im => im::READY,
        Kind::Pcd => pcd::READY,
        _ => false,
    }
}

/// Read `data`, the whole of `file`, as `kind`. (The name is for messages.)
pub fn read(kind: Kind, file: &Path, mapped: &Arc<Mapped>, budget: Budget) -> Read {
    let data: &[u8] = mapped;
    match kind {
        Kind::Icns => icns::read(file, data, budget),
        Kind::Sgi => sgi::read(mapped, budget),
        Kind::Xbm => xbm::read(file, data, budget),
        Kind::Xpm => xpm::read(file, data, budget),
        Kind::Sun => sun::read(mapped, budget),
        Kind::Msp => msp::read(file, data, budget),
        Kind::Dcx => dcx::read(file, data, budget),
        Kind::Blp => blp::read(file, data, budget),
        Kind::Im => im::read(file, data, budget),
        Kind::Pcd => pcd::read(file, data, budget),
        _ => not_yet(kind),
    }
}

/// The answer of a reader that isn't built: the dropped-kind message.
fn not_yet(kind: Kind) -> Read {
    Err(Refused::Error(dropped_kind(kind)))
}
