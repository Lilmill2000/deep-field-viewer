//! The rarer formats (PHASE6_DESIGN 6.1, tier 2): item F16 fills these in, one
//! at a time, OpenEXR, HDR, ICNS, CUR and PCX first.

use super::{not_yet, Out, Page};
use crate::export::Refusal;

/// Which of them are built. F16 turns them on one by one.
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
    exr: false,
    hdr: false,
    icns: false,
    cur: false,
    pcx: false,
    psd: false,
    dds: false,
    sgi: false,
    wbmp: false,
    xbm: false,
    xpm: false,
    jls: false,
};

pub fn exr(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("exr"))
}

pub fn hdr(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("hdr"))
}

pub fn icns(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("icns"))
}

pub fn cur(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("cur"))
}

pub fn pcx(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("pcx"))
}

/// One flat layer.
pub fn psd(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("psd"))
}

/// Uncompressed.
pub fn dds(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("dds"))
}

pub fn sgi(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("sgi"))
}

pub fn wbmp(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("wbmp"))
}

pub fn xbm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("xbm"))
}

pub fn xpm(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("xpm"))
}

pub fn jls(page: &Page, out: &mut dyn Out) -> Result<(), Refusal> {
    let _ = (page, out);
    Err(not_yet("jls"))
}
