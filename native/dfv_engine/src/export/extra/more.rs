//! The rarer formats (PHASE6_DESIGN 6.1, tier 2; P6-F16): which of them are
//! written, and by whom.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

pub use super::bits::{wbmp, xbm};
pub use super::dds::write as dds;
pub use super::exr::write as exr;
pub use super::hdr::write as hdr;
pub use super::icns::write as icns;
pub use super::ico::pointer as cur;
pub use super::pcx::write as pcx;
pub use super::psd::write as psd;
pub use super::sgi::write as sgi;
pub use super::xpm::write as xpm;

/// Which of them are built.
pub struct Ready {
    pub exr: bool,
    pub hdr: bool,
    pub icns: bool,
    pub cur: bool,
    pub pcx: bool,
    pub psd: bool,
    pub dds: bool,
    pub sgi: bool,
    pub wbmp: bool,
    pub xbm: bool,
    pub xpm: bool,
    pub jls: bool,
}

pub const READY: Ready = Ready {
    exr: true,
    hdr: true,
    icns: true,
    cur: true,
    pcx: true,
    psd: true,
    dds: true,
    sgi: true,
    wbmp: true,
    xbm: true,
    xpm: true,
    jls: false,
};

/// JPEG-LS waits for a library (row F13).
pub fn jls(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("jls"))
}
