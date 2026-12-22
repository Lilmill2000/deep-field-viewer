//! Every kind of picture this program knows, in one table (PHASE6_DESIGN
//! 6.1): its names, extensions and MIME type, whether it can be opened, and
//! what it is saved as. Item F4 has the open dialog, paging and `dfv_app
//! formats --json` use it; the packages' file types are made from the latter.
//!
//! A kind appears when the `READY` in its reader's own file is turned on: no
//! item that adds a reader has to come here. What a system may or may not have
//! is asked when the list is wanted: [`KindRow::ready`].

use crate::rare::{jxr, legacy, more};
use crate::sniff::Kind;
use crate::{avif, jls, pdf, raw, small, svg};

/// One kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KindRow {
    /// `Kind::as_str` of the kind. (A kind `sniff` doesn't name yet has its row
    /// all the same.)
    pub key: &'static str,
    /// What messages and lists call it.
    pub name: &'static str,
    /// Its extensions, the usual one first.
    pub exts: &'static [&'static str],
    pub mime: &'static str,
    /// 1: fast and tested in every release; 2: correct, not tuned.
    pub tier: u8,
    /// This version has a reader for it.
    reader: bool,
    /// The save keys that write it (`export::extra::TABLE`); whether each can be
    /// written yet, `export::extra::ready` says.
    pub saves: &'static [&'static str],
}

const fn row(
    key: &'static str,
    name: &'static str,
    exts: &'static [&'static str],
    mime: &'static str,
    tier: u8,
    reader: bool,
    saves: &'static [&'static str],
) -> KindRow {
    KindRow { key, name, exts, mime, tier, reader, saves }
}

impl KindRow {
    /// It can be opened on this PC.
    pub fn ready(&self) -> bool {
        self.reader && (self.key != Kind::Heif.as_str() || small::heif_ready())
    }
}

/// Tier 1, then tier 2. The MIME types are those registered or, where none
/// is, those in use on Linux; F4 checks the rare ones before R1 uses them.
pub static KINDS: [KindRow; 40] = [
    row("jpeg", "JPEG", &[".jpg", ".jpeg", ".jpe", ".jfif", ".mpo"], "image/jpeg", 1, true, &["jpeg"]),
    row("png", "PNG", &[".png"], "image/png", 1, true, &["png"]),
    row("apng", "APNG", &[".apng"], "image/apng", 1, true, &["png"]),
    row("tiff", "TIFF", &[".tif", ".tiff", ".btf", ".tf8"], "image/tiff", 1, true, &["tiff"]),
    row("webp", "WebP", &[".webp"], "image/webp", 1, true, &["webp"]),
    row("gif", "GIF", &[".gif"], "image/gif", 1, true, &["gif"]),
    row("avif", "AVIF", &[".avif", ".avifs"], "image/avif", 1, avif::READY, &["avif"]),
    row("jpegxl", "JPEG XL", &[".jxl"], "image/jxl", 1, true, &["jxl"]),
    row("heif", "HEIC", &[".heic", ".heif", ".hif", ".heics"], "image/heic", 1, true, &["heic"]),
    // (F4 turns it on, once Phase 5's reader is in.)
    row("jpeg2k", "JPEG 2000", &[".jp2", ".j2k", ".j2c", ".jpc", ".jpf", ".jpx", ".jph"], "image/jp2", 1, false, &["jp2"]),
    row("jpegxr", "JPEG XR", &[".jxr", ".wdp", ".hdp"], "image/jxr", 1, jxr::READY, &["jxr"]),
    row(
        "raw",
        "camera RAW",
        &[
            ".dng", ".cr2", ".cr3", ".nef", ".nrw", ".arw", ".srf", ".sr2", ".raf", ".orf", ".rw2", ".pef", ".srw",
            ".erf", ".kdc", ".dcr", ".mrw", ".3fr", ".x3f", ".crw", ".rwl", ".iiq", ".mos", ".mef", ".fff", ".gpr", ".raw",
        ],
        "image/x-dcraw",
        1,
        raw::READY,
        &[],
    ),
    row("bmp", "BMP", &[".bmp", ".dib"], "image/bmp", 1, true, &["bmp"]),
    row("tga", "TGA", &[".tga"], "image/x-tga", 1, true, &["tga"]),
    row("qoi", "QOI", &[".qoi"], "image/qoi", 1, true, &["qoi"]),
    row("pnm", "PPM", &[".ppm", ".pgm", ".pbm", ".pnm"], "image/x-portable-anymap", 1, true, &["ppm", "pgm"]),
    row("ico", "ICO", &[".ico"], "image/vnd.microsoft.icon", 1, true, &["ico"]),
    row("fits", "FITS", &[".fits", ".fit", ".fts"], "image/fits", 1, true, &["fits"]),
    row("svg", "SVG", &[".svg", ".svgz"], "image/svg+xml", 1, svg::READY, &[]),
    row("psd", "Photoshop", &[".psd", ".psb"], "image/vnd.adobe.photoshop", 1, true, &["psd"]),
    row("exr", "OpenEXR", &[".exr"], "image/x-exr", 1, true, &["exr"]),
    row("rgbe", "Radiance HDR", &[".hdr"], "image/vnd.radiance", 1, true, &["hdr"]),
    row("pdf", "PDF", &[".pdf"], "application/pdf", 1, pdf::READY, &["pdf"]),
    row("jpegls", "JPEG-LS", &[".jls"], "image/jls", 2, jls::READY, &["jls"]),
    row("pcx", "PCX", &[".pcx"], "image/vnd.zbrush.pcx", 2, true, &["pcx"]),
    row("cur", "CUR", &[".cur"], "image/x-win-bitmap", 2, true, &["cur"]),
    row("dds", "DDS", &[".dds"], "image/vnd.ms-dds", 2, true, &["dds"]),
    row("pfm", "PFM", &[".pfm"], "image/x-portable-floatmap", 2, true, &["pfm"]),
    row("pam", "PAM", &[".pam"], "image/x-portable-arbitrarymap", 2, true, &["pam"]),
    row("icns", "ICNS", &[".icns"], "image/x-icns", 2, legacy::ready(Kind::Icns), &["icns"]),
    row("sgi", "SGI", &[".sgi", ".rgb", ".bw"], "image/x-sgi", 2, legacy::ready(Kind::Sgi), &["sgi"]),
    row("xbm", "XBM", &[".xbm"], "image/x-xbitmap", 2, legacy::ready(Kind::Xbm), &["xbm"]),
    row("xpm", "XPM", &[".xpm"], "image/x-xpixmap", 2, legacy::ready(Kind::Xpm), &["xpm"]),
    row("sun", "Sun raster", &[".ras"], "image/x-sun-raster", 2, legacy::ready(Kind::Sun), &[]),
    row("im", "IM", &[".im"], "image/x-im", 2, legacy::ready(Kind::Im), &[]),
    row("msp", "MSP", &[".msp"], "image/x-msp", 2, legacy::ready(Kind::Msp), &[]),
    row("dcx", "DCX", &[".dcx"], "image/x-dcx", 2, legacy::ready(Kind::Dcx), &[]),
    row("blp", "BLP", &[".blp"], "image/x-blp", 2, legacy::ready(Kind::Blp), &[]),
    row("pcd", "Photo CD", &[".pcd"], "image/x-photo-cd", 2, legacy::ready(Kind::Pcd), &[]),
    // Written by F16. The kinds F17 reads in `rare::more` get their rows from it.
    row("wbmp", "WBMP", &[".wbmp"], "image/vnd.wap.wbmp", 2, more::WBMP, &["wbmp"]),
];

/// The row of what `sniff` or `identify` called a file; None for `raw?` and
/// `pillow`, which are guesses, not kinds.
pub fn of(kind: Kind) -> Option<&'static KindRow> {
    KINDS.iter().find(|r| r.key == kind.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::extra;

    #[test]
    fn every_kind_has_its_row_and_name() {
        for kind in Kind::ALL {
            let name = of(kind).map(|r| r.name);
            assert_eq!(name, kind.display_name(), "{kind:?}");
        }
        for r in KINDS.iter().filter(|r| r.ready()) {
            let kind = Kind::from_name(r.key).unwrap_or_else(|| panic!("{} is ready but has no kind", r.key));
            assert!(!kind.dropped(), "{kind:?}");
        }
    }

    #[test]
    fn heic_is_listed_where_it_is_read() {
        let heic = of(Kind::Heif).unwrap();
        assert_eq!(heic.ready(), small::heif_ready());
        assert!(heic.ready() || !cfg!(windows));
    }

    #[test]
    fn keys_and_extensions_are_unique_and_the_save_keys_exist() {
        let mut exts: Vec<&str> = KINDS.iter().flat_map(|r| r.exts).copied().collect();
        assert!(exts.iter().all(|e| e.starts_with('.') && *e == e.to_lowercase()));
        let (mut keys, n): (Vec<&str>, usize) = (KINDS.iter().map(|r| r.key).collect(), exts.len());
        exts.sort_unstable();
        exts.dedup();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!((exts.len(), keys.len()), (n, KINDS.len()));
        for ext in crate::sniff::RAW_EXTS {
            assert!(of(Kind::Raw).unwrap().exts.contains(&ext), "{ext}");
        }
        for key in KINDS.iter().flat_map(|r| r.saves) {
            assert!(extra::of(key).is_some(), "{key}");
        }
    }
}
