//! Every kind of picture this program knows, in one table (PHASE6_DESIGN
//! 6.1): its names, extensions and MIME type, whether it can be opened, and
//! what it is saved as. The open dialog, paging, dropping, `convert` with a
//! folder and `dfv_app formats --json` take them from here; the packages' file
//! types are made from the latter.
//!
//! A kind appears when the `READY` in its reader's own file is turned on: no
//! item that adds a reader has to come here. What a system may or may not have
//! is asked when the list is wanted: [`KindRow::ready`].

use crate::rare::{jxr, legacy, more};
use crate::sniff::{Kind, RAW_EXTS};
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

    /// The other MIME types that its files go by: as Linux' shared-mime-info 2.4
    /// calls them where it has another name than IANA, and those of its varieties.
    pub fn more_mimes(&self) -> &'static [&'static str] {
        match self.key {
            "heif" => &["image/heif", "image/heic-sequence", "image/heif-sequence"],
            "jpeg2k" => &["image/x-jp2-codestream", "image/j2c", "image/jpx", "image/jph"],
            "jpegxr" => &["image/vnd.ms-photo"],
            "raw" => &[
                "image/x-adobe-dng", "image/x-canon-cr2", "image/x-canon-cr3", "image/x-canon-crw", "image/x-epson-erf", "image/x-fuji-raf",
                "image/x-kodak-dcr", "image/x-kodak-kdc", "image/x-minolta-mrw", "image/x-nikon-nef", "image/x-nikon-nrw", "image/x-olympus-orf",
                "image/x-panasonic-rw", "image/x-panasonic-rw2", "image/x-pentax-pef", "image/x-sigma-x3f", "image/x-sony-arw", "image/x-sony-sr2",
                "image/x-sony-srf",
            ],
            "pnm" => &["image/x-portable-pixmap", "image/x-portable-graymap", "image/x-portable-bitmap"],
            "ico" => &["image/x-icon"],
            "fits" => &["application/fits"],
            "svg" => &["image/svg+xml-compressed"],
            "dds" => &["image/x-dds"],
            "sgi" => &["image/x-rgb"],
            "sun" => &["image/x-cmu-raster"],
            _ => &[],
        }
    }
}

/// Tier 1, then tier 2. The MIME types are those registered with IANA or, where
/// none is, those in use on Linux (P6-F4 compared them with shared-mime-info 2.4;
/// `more_mimes` has the other names).
pub static KINDS: [KindRow; 47] = [
    row("jpeg", "JPEG", &[".jpg", ".jpeg", ".jpe", ".jfif", ".mpo"], "image/jpeg", 1, true, &["jpeg"]),
    row("png", "PNG", &[".png"], "image/png", 1, true, &["png"]),
    row("apng", "APNG", &[".apng"], "image/apng", 1, true, &["png"]),
    row("tiff", "TIFF", &[".tif", ".tiff", ".btf", ".tf8"], "image/tiff", 1, true, &["tiff"]),
    row("webp", "WebP", &[".webp"], "image/webp", 1, true, &["webp"]),
    row("gif", "GIF", &[".gif"], "image/gif", 1, true, &["gif"]),
    row("avif", "AVIF", &[".avif", ".avifs"], "image/avif", 1, avif::READY, &["avif"]),
    row("jpegxl", "JPEG XL", &[".jxl"], "image/jxl", 1, true, &["jxl"]),
    row("heif", "HEIC", &[".heic", ".heif", ".hif", ".heics"], "image/heic", 1, true, &["heic"]),
    row("jpeg2k", "JPEG 2000", &[".jp2", ".j2k", ".j2c", ".jpc", ".jpf", ".jpx", ".jph"], "image/jp2", 1, true, &["jp2"]),
    row("jpegxr", "JPEG XR", &[".jxr", ".wdp", ".hdp"], "image/jxr", 1, jxr::READY, &["jxr"]),
    row(
        "raw",
        "camera RAW",
        &RAW_EXTS,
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
    // Those that `rare::more` reads (F17).
    row("wbmp", "WBMP", &[".wbmp"], "image/vnd.wap.wbmp", 2, more::ready(Kind::Wbmp), &["wbmp"]),
    row("dpx", "DPX", &[".dpx"], "image/x-dpx", 2, more::ready(Kind::Dpx), &[]),
    row("iff", "IFF", &[".iff", ".lbm", ".ilbm"], "image/x-ilbm", 2, more::ready(Kind::Iff), &[]),
    row("xcf", "XCF", &[".xcf"], "image/x-xcf", 2, more::ready(Kind::Xcf), &[]),
    row("dicom", "DICOM", &[".dcm", ".dicom"], "application/dicom", 2, more::ready(Kind::Dicom), &[]),
    row("ani", "ANI", &[".ani"], "application/x-navi-animation", 2, more::ready(Kind::Ani), &[]),
    row("pict", "PICT", &[".pict", ".pct"], "image/x-pict", 2, more::ready(Kind::Pict), &[]),
    row("eps", "EPS", &[".eps", ".epsi", ".epsf"], "image/x-eps", 2, more::ready(Kind::Eps), &[]),
];

/// The row of what `sniff` or `identify` called a file; None for `raw?` and
/// `pillow`, which are guesses, not kinds.
pub fn of(kind: Kind) -> Option<&'static KindRow> {
    KINDS.iter().find(|r| r.key == kind.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{extra, formats};
    use std::path::Path;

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

    /// A kind that its contents don't name yet isn't read either: none now.
    #[test]
    fn sniff_names_every_kind() {
        let unnamed: Vec<&str> = KINDS.iter().map(|r| r.key).filter(|key| Kind::from_name(key).is_none()).collect();
        assert!(unnamed.is_empty(), "{unnamed:?}");
        for r in KINDS.iter().filter(|r| r.tier == 1 || r.reader) {
            assert!(Kind::from_name(r.key).is_some(), "{}", r.key);
        }
    }

    /// The names a file is saved by (`formats::format_for_path`) are of kinds that
    /// are saved so.
    #[test]
    fn names_to_save_by_are_the_kinds() {
        let mut keys = Vec::new();
        for (ext, r) in KINDS.iter().flat_map(|r| r.exts.iter().map(move |e| (e, r))) {
            if let Some(f) = formats::format_for_path(Path::new(&format!("a{ext}"))) {
                assert!(r.saves.contains(&f.key), "{ext}: {}", f.key);
                keys.push(f.key);
            }
        }
        for r in extra::TABLE.iter().filter(|r| extra::ready(r.key)) {
            assert!(keys.contains(&r.key), "{}: no name", r.key);
        }
        for (ext, _) in formats::EXT_TO_KEY {
            assert!(KINDS.iter().any(|r| r.exts.contains(&ext)), "{ext}");
        }
        // Each is the save key of one kind, but PNG's, which APNG has too.
        for r in &extra::TABLE {
            let kinds: Vec<&str> = KINDS.iter().filter(|k| k.saves.contains(&r.key)).map(|k| k.key).collect();
            assert_eq!(kinds.len(), 1 + usize::from(r.key == "png"), "{}: {kinds:?}", r.key);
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
        let mut mimes: Vec<&str> = KINDS.iter().flat_map(|r| r.more_mimes().iter().chain([&r.mime])).copied().collect();
        let n = mimes.len();
        mimes.sort_unstable();
        mimes.dedup();
        assert_eq!(mimes.len(), n, "one kind for each MIME type");
        let mut exts: Vec<&str> = KINDS.iter().flat_map(|r| r.exts).copied().collect();
        assert!(exts.iter().all(|e| e.starts_with('.') && *e == e.to_lowercase()));
        let (mut keys, n): (Vec<&str>, usize) = (KINDS.iter().map(|r| r.key).collect(), exts.len());
        exts.sort_unstable();
        exts.dedup();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!((exts.len(), keys.len()), (n, KINDS.len()));
        for key in KINDS.iter().flat_map(|r| r.saves) {
            assert!(extra::of(key).is_some(), "{key}");
        }
    }
}
