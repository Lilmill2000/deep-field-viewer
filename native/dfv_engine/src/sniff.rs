//! What a file is, by its contents (design §4.3, Appendix C; formats.py:127-198,
//! 1272-1347). The name's extension decides only where the bytes can't: a
//! camera RAW is a TIFF underneath, a TGA has no signature at all.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use crate::error::Error;
use crate::first_look::{self, open_failed, read_failed, HEAD_BYTES};

/// What a file is, by its contents (formats.sniff's names, plus identify's
/// `raw?` and `pillow`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Png,
    Apng,
    Jpeg,
    JpegLs,
    Gif,
    JpegXl,
    Jpeg2k,
    JpegXr,
    Qoi,
    Dds,
    Exr,
    Rgbe,
    Psd,
    Fits,
    Raw,
    /// `raw?`: a camera extension on a file nothing here recognises.
    RawMaybe,
    Tiff,
    Webp,
    Avif,
    Heif,
    Bmp,
    Pfm,
    Pam,
    Pnm,
    Ico,
    Cur,
    Pcx,
    Svg,
    /// A document (`%PDF-` near its start): pdf.rs.
    Pdf,
    Tga,
    /// Something only Pillow recognised, with a reader ported here (a
    /// headerless DIB, a TGA under another name: `small::pil`).
    Pillow,
    // The kinds only Pillow reads, which this version drops (PHASE5_DESIGN
    // 4.10): named so that they get the dropped-kind message. Python calls
    // each of them "pillow".
    /// Apple icon (`icns` at 0).
    Icns,
    /// SGI (`.sgi .rgb .bw`): the big-endian 474 at 0.
    Sgi,
    /// X bitmap.
    Xbm,
    /// X pixmap.
    Xpm,
    /// Sun raster.
    Sun,
    /// Microsoft Paint.
    Msp,
    /// Multi-page PCX.
    Dcx,
    /// Blizzard texture.
    Blp,
    /// IFUNC Image Memory (`.im` and a line feed in the first 100 bytes).
    Im,
    /// Kodak Photo CD (`PCD_` 2048 bytes in).
    Pcd,
    // Those of `rare::more`, which Python doesn't know (P6-F17).
    /// Wireless bitmap, known by its name alone.
    Wbmp,
    /// SMPTE 268M (`SDPX`, `XPDS`).
    Dpx,
    /// The Amiga's ILBM, and PBM (`FORM`).
    Iff,
    /// GIMP's own (`gimp xcf `).
    Xcf,
    /// Pictures of hospitals (`DICM` 128 bytes in).
    Dicom,
    /// Moving pointers of Windows (`RIFF`, `ACON`).
    Ani,
    /// QuickDraw's drawings, 512 bytes in.
    Pict,
    /// The preview in an Encapsulated PostScript.
    Eps,
}

impl Kind {
    /// Every kind, in declaration order.
    pub const ALL: [Kind; 49] = [
        Kind::Png, Kind::Apng, Kind::Jpeg, Kind::JpegLs, Kind::Gif, Kind::JpegXl, Kind::Jpeg2k,
        Kind::JpegXr, Kind::Qoi, Kind::Dds, Kind::Exr, Kind::Rgbe, Kind::Psd, Kind::Fits, Kind::Raw,
        Kind::RawMaybe, Kind::Tiff, Kind::Webp, Kind::Avif, Kind::Heif, Kind::Bmp, Kind::Pfm,
        Kind::Pam, Kind::Pnm, Kind::Ico, Kind::Cur, Kind::Pcx, Kind::Svg, Kind::Pdf, Kind::Tga, Kind::Pillow,
        Kind::Icns, Kind::Sgi, Kind::Xbm, Kind::Xpm, Kind::Sun, Kind::Msp, Kind::Dcx, Kind::Blp,
        Kind::Im, Kind::Pcd, Kind::Wbmp, Kind::Dpx, Kind::Iff, Kind::Xcf, Kind::Dicom, Kind::Ani,
        Kind::Pict, Kind::Eps,
    ];

    /// The kinds this version does not read at all (PHASE5_DESIGN 4.10):
    /// JPEG-LS, SVG and the twelve extensions only Pillow read, each until its
    /// reader is `READY`. Each gives the dropped-kind message (`messages::dropped_kind`).
    pub fn dropped(self) -> bool {
        use crate::rare::legacy;
        match self {
            Kind::JpegLs => !crate::jls::READY,
            Kind::Svg => !crate::svg::READY,
            Kind::Pdf => !crate::pdf::READY,
            Kind::Icns
            | Kind::Sgi
            | Kind::Xbm
            | Kind::Xpm
            | Kind::Sun
            | Kind::Msp
            | Kind::Dcx
            | Kind::Blp
            | Kind::Im
            | Kind::Pcd => !legacy::ready(self),
            _ => false,
        }
    }

    /// The Python engine's name for the kind (a key of formats.READERS).
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Png => "png",
            Kind::Apng => "apng",
            Kind::Jpeg => "jpeg",
            Kind::JpegLs => "jpegls",
            Kind::Gif => "gif",
            Kind::JpegXl => "jpegxl",
            Kind::Jpeg2k => "jpeg2k",
            Kind::JpegXr => "jpegxr",
            Kind::Qoi => "qoi",
            Kind::Dds => "dds",
            Kind::Exr => "exr",
            Kind::Rgbe => "rgbe",
            Kind::Psd => "psd",
            Kind::Fits => "fits",
            Kind::Raw => "raw",
            Kind::RawMaybe => "raw?",
            Kind::Tiff => "tiff",
            Kind::Webp => "webp",
            Kind::Avif => "avif",
            Kind::Heif => "heif",
            Kind::Bmp => "bmp",
            Kind::Pfm => "pfm",
            Kind::Pam => "pam",
            Kind::Pnm => "pnm",
            Kind::Ico => "ico",
            Kind::Cur => "cur",
            Kind::Pcx => "pcx",
            Kind::Svg => "svg",
            Kind::Pdf => "pdf",
            Kind::Tga => "tga",
            Kind::Pillow => "pillow",
            // (native names only: Python's identify says "pillow")
            Kind::Icns => "icns",
            Kind::Sgi => "sgi",
            Kind::Xbm => "xbm",
            Kind::Xpm => "xpm",
            Kind::Sun => "sun",
            Kind::Msp => "msp",
            Kind::Dcx => "dcx",
            Kind::Blp => "blp",
            Kind::Im => "im",
            Kind::Pcd => "pcd",
            Kind::Wbmp => "wbmp",
            Kind::Dpx => "dpx",
            Kind::Iff => "iff",
            Kind::Xcf => "xcf",
            Kind::Dicom => "dicom",
            Kind::Ani => "ani",
            Kind::Pict => "pict",
            Kind::Eps => "eps",
        }
    }

    /// The kind with Python's name `name`.
    pub fn from_name(name: &str) -> Option<Kind> {
        Kind::ALL.iter().copied().find(|k| k.as_str() == name)
    }

    /// What the kind is called in messages and in the status line
    /// (formats._NAMES, formats.py:144-148); None for `raw?` and `pillow`,
    /// which have no entry there. The dropped Pillow-only kinds are named
    /// for the dropped-kind message (Pillow's names, Sun's and Kodak's spelt out).
    pub fn display_name(self) -> Option<&'static str> {
        Some(match self {
            Kind::Png => "PNG",
            Kind::Apng => "APNG",
            Kind::Jpeg => "JPEG",
            Kind::JpegLs => "JPEG-LS",
            Kind::Gif => "GIF",
            Kind::Webp => "WebP",
            Kind::Tiff => "TIFF",
            Kind::JpegXl => "JPEG XL",
            Kind::Jpeg2k => "JPEG 2000",
            Kind::JpegXr => "JPEG XR",
            Kind::Qoi => "QOI",
            Kind::Bmp => "BMP",
            Kind::Dds => "DDS",
            Kind::Exr => "OpenEXR",
            Kind::Rgbe => "Radiance HDR",
            Kind::Tga => "TGA",
            Kind::Pcx => "PCX",
            Kind::Psd => "Photoshop",
            Kind::Pfm => "PFM",
            Kind::Pam => "PAM",
            Kind::Pnm => "PPM",
            Kind::Ico => "ICO",
            Kind::Cur => "CUR",
            Kind::Avif => "AVIF",
            Kind::Heif => "HEIC",
            Kind::Raw => "camera RAW",
            Kind::Fits => "FITS",
            Kind::Svg => "SVG",
            Kind::Pdf => "PDF",
            Kind::Icns => "ICNS",
            Kind::Sgi => "SGI",
            Kind::Xbm => "XBM",
            Kind::Xpm => "XPM",
            Kind::Sun => "Sun raster",
            Kind::Msp => "MSP",
            Kind::Dcx => "DCX",
            Kind::Blp => "BLP",
            Kind::Im => "IM",
            Kind::Pcd => "Photo CD",
            Kind::Wbmp => "WBMP",
            Kind::Dpx => "DPX",
            Kind::Iff => "IFF",
            Kind::Xcf => "XCF",
            Kind::Dicom => "DICOM",
            Kind::Ani => "ANI",
            Kind::Pict => "PICT",
            Kind::Eps => "EPS",
            Kind::RawMaybe | Kind::Pillow => return None,
        })
    }
}

/// Camera RAW extensions: 1.1.0's (formats.py:88-89), and since P6-F4 the last
/// line. The kinds' table has them from here.
pub const RAW_EXTS: [&str; 27] = [
    ".dng", ".cr2", ".cr3", ".nef", ".nrw", ".arw", ".srf", ".sr2", ".raf", ".orf", ".rw2", ".pef",
    ".srw", ".erf", ".kdc", ".dcr", ".mrw", ".3fr", ".x3f",
    ".crw", ".rwl", ".iiq", ".mos", ".mef", ".fff", ".gpr", ".raw",
];

/// No camera's RAW file is anywhere near this (formats.py:1268).
pub const RAW_MAX: u64 = 1 << 30;

/// How much of a file `looks_svg` searches for "<svg" (formats.py:1301).
pub const SVG_SEARCH: usize = 65536;

/// Classic and BigTIFF, either byte order (formats.py:128).
pub const TIFF_MAGIC: [&[u8; 4]; 4] = [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"];

/// (bytes at offset 0, kind), first match wins (formats.py:129-139).
const SIGNATURES: &[(&[u8], Kind)] = &[
    (b"\x89PNG\r\n\x1a\n", Kind::Png),
    (b"\xff\xd8\xff\xf7", Kind::JpegLs),
    (b"\xff\xd8\xff", Kind::Jpeg),
    (b"GIF87a", Kind::Gif),
    (b"GIF89a", Kind::Gif),
    (b"\xff\x0a", Kind::JpegXl),
    (b"\x00\x00\x00\x0cJXL \r\n\x87\n", Kind::JpegXl),
    (b"\x00\x00\x00\x0cjP  \r\n\x87\n", Kind::Jpeg2k),
    (b"\xff\x4f\xff\x51", Kind::Jpeg2k),
    (b"II\xbc", Kind::JpegXr),
    (b"qoif", Kind::Qoi),
    (b"DDS ", Kind::Dds),
    (b"\x76\x2f\x31\x01", Kind::Exr),
    (b"#?RADIANCE", Kind::Rgbe),
    (b"#?RGBE", Kind::Rgbe),
    (b"8BPS", Kind::Psd),
    (b"SIMPLE  =", Kind::Fits),
    // Camera RAW files that are not TIFFs underneath: Fuji, Sigma, Minolta, Olympus, Panasonic.
    (b"FUJIFILMCCD-RAW", Kind::Raw),
    (b"FOVb", Kind::Raw),
    (b"\0MRM", Kind::Raw),
    (b"IIRO", Kind::Raw),
    (b"IIRS", Kind::Raw),
    (b"MMOR", Kind::Raw),
    (b"IIU\0", Kind::Raw),
    // Canon's before CR2.
    (b"II\x1A\0\0\0HEAPCCDR", Kind::Raw),
    (b"%PDF-", Kind::Pdf),
];

const AVIF_BRANDS: [&[u8]; 2] = [b"avif", b"avis"];
const HEVC_BRANDS: [&[u8]; 10] = [
    b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1",
];

/// Python's `bytes.isspace()` for one byte: space, \t, \n, \r, \x0b, \x0c
/// (`u8::is_ascii_whitespace` leaves out \x0b).
fn py_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// Whether head[2:3].isspace(): a third byte that is whitespace.
fn third_is_space(head: &[u8]) -> bool {
    head.get(2).is_some_and(|&b| py_space(b))
}

/// `head.lstrip(b"\xef\xbb\xbf \t\r\n")`: leading bytes from that *set*, in any order.
fn lstrip_bom_space(head: &[u8]) -> &[u8] {
    let n = head.iter().take_while(|b| matches!(b, 0xEF | 0xBB | 0xBF | b' ' | b'\t' | b'\r' | b'\n')).count();
    &head[n..]
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn le_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub(crate) fn is_raw_ext(ext: &str) -> bool {
    RAW_EXTS.contains(&ext)
}

/// Whether `head` starts with TIFF magic (classic or BigTIFF, either byte order).
pub fn is_tiff_magic(head: &[u8]) -> bool {
    head.len() >= 4 && TIFF_MAGIC.iter().any(|m| head[..4] == m[..])
}

/// The ISO container (`ftyp` at 4): AVIF, HEIC, Canon's CR3 (formats.py:170-176).
fn iso_kind(head: &[u8]) -> Option<Kind> {
    let declared = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let size = head.len().min(declared.max(16));
    let first = &head[8.min(head.len())..12.min(head.len())];
    let mut brands = vec![first];
    let mut at = 16;
    while at + 3 < size {
        brands.push(&head[at..at + 4]);
        at += 4;
    }
    if brands.iter().any(|b| AVIF_BRANDS.contains(b)) {
        return Some(Kind::Avif);
    }
    if brands.iter().any(|b| HEVC_BRANDS.contains(b)) {
        return Some(Kind::Heif);
    }
    (first == b"crx ").then_some(Kind::Raw)
}

/// Whether the first frame of a JPEG is one of JPEG-LS (SOF55), when it begins
/// with other markers.
fn jpeg_ls_frame(head: &[u8]) -> bool {
    let mut at = 2;
    while let Some(&[0xFF, code, high, low]) = head.get(at..at + 4) {
        match code {
            0xF7 => return true,
            0xE0..=0xEF | 0xFE => at += 2 + u16::from_be_bytes([high, low]) as usize,
            _ => return false,
        }
    }
    false
}

/// What kind of picture a file is, going by its first bytes (HEAD_BYTES of
/// them are plenty), or None when they carry no signature known here
/// (formats.sniff, formats.py:151-198). `ext` is the lower-cased extension
/// with its dot (see `extension`).
pub fn sniff(head: &[u8], ext: &str) -> Option<Kind> {
    if let Some(&(_, kind)) = SIGNATURES.iter().find(|(magic, _)| head.starts_with(magic)) {
        return Some(match kind {
            Kind::Png if ext == ".apng" => Kind::Apng,
            // A JPEG-LS file that begins with an application marker.
            Kind::Jpeg if ext == ".jls" || jpeg_ls_frame(head) => Kind::JpegLs,
            k => k,
        });
    }
    if is_tiff_magic(head) {
        return Some(if is_raw_ext(ext) { Kind::Raw } else { Kind::Tiff });
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        return Some(Kind::Webp);
    }
    if head.get(4..8) == Some(b"ftyp") {
        return iso_kind(head);
    }
    if head.starts_with(b"BM")
        && head.len() >= 18
        && [12, 16, 40, 52, 56, 64, 108, 124].contains(&le_u32(head, 14))
    {
        return Some(Kind::Bmp);
    }
    if (head.starts_with(b"PF") || head.starts_with(b"Pf")) && third_is_space(head) {
        return Some(Kind::Pfm);
    }
    if head.starts_with(b"P7") && third_is_space(head) {
        return Some(Kind::Pam);
    }
    if head.first() == Some(&b'P') && head.get(1).is_some_and(|b| (b'1'..=b'6').contains(b)) && third_is_space(head) {
        return Some(Kind::Pnm);
    }
    if head.len() >= 22
        && head.starts_with(b"\0\0")
        && (head[2..4] == *b"\x01\0" || head[2..4] == *b"\x02\0")
        && ext != ".tga"
    {
        // An icon or cursor: a count of pictures, then a list saying where each one is.
        let count = le_u16(head, 4) as u64;
        let at = le_u32(head, 18) as u64;
        if count != 0 && at >= 6 + 16 * count {
            return Some(if head[2] == 1 { Kind::Ico } else { Kind::Cur });
        }
    }
    if head.len() >= 128
        && head[0] == 0x0A
        && [0, 2, 3, 4, 5].contains(&head[1])
        && [0, 1].contains(&head[2])
        && [1, 2, 4, 8].contains(&head[3])
    {
        return Some(Kind::Pcx);
    }
    if ext == ".hdr" && (head.starts_with(b"#?") || contains(&head[..head.len().min(1024)], b"FORMAT=32-bit_rle_")) {
        // Written by a program that put its own name in the first line, or left it out.
        return Some(Kind::Rgbe);
    }
    let start = lstrip_bom_space(head);
    if has_svg_tag(head)
        || ((ext == ".svg" || ext == ".svgz") && (start.first() == Some(&b'<') || head.starts_with(b"\x1f\x8b")))
    {
        return Some(Kind::Svg);
    }
    // (Some have a line of something else before it: readers look in the first 1,024 bytes.)
    if contains(&head[..head.len().min(1024)], b"%PDF-") {
        return Some(Kind::Pdf);
    }
    if ext == ".tga"
        && head.len() >= 18
        && [0, 1].contains(&head[1])
        && [1, 2, 3, 9, 10, 11].contains(&head[2])
        && [8, 15, 16, 24, 32].contains(&head[16])
        && head[12..14] != [0, 0]
        && head[14..16] != [0, 0]
    {
        return Some(Kind::Tga);
    }
    crate::rare::more::sniff(head, ext)
}

/// The lower-cased extension of `file` by `os.path.splitext` rules (Windows
/// separators `\` and `/`): the text from the last dot of the last name on,
/// unless that dot only follows leading dots (".bashrc" and "..x" have none;
/// "a." has "."). Not `Path::extension`, which differs on both.
/// (Of a file that came without its name: what its contents said, `named`.)
pub fn extension(file: &Path) -> String {
    crate::named::of(file).map_or_else(|| own_extension(file), str::to_string)
}

/// `extension` by the file's own name, whatever it goes by now.
pub fn own_extension(file: &Path) -> String {
    let s = file.to_string_lossy();
    let chars: Vec<char> = s.chars().collect();
    let sep = chars.iter().rposition(|&c| c == '\\' || c == '/');
    let Some(dot) = chars.iter().rposition(|&c| c == '.') else {
        return String::new();
    };
    let name_at = sep.map_or(0, |i| i + 1);
    if dot < name_at || chars[name_at..dot].iter().all(|&c| c == '.') {
        return String::new();
    }
    chars[dot..].iter().collect::<String>().to_lowercase()
}

/// Read up to `n` bytes from the start of `fh` (Python's buffered `read(n)`:
/// it loops until `n` or the end). Read errors are put as the first look puts
/// them; one Python's read would stop quietly at ends the read there.
pub(crate) fn read_up_to(fh: &mut File, n: usize, file: &Path) -> Result<Vec<u8>, Error> {
    let mut buf = vec![0u8; n];
    let mut got = 0;
    while got < n {
        match fh.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(k) => got += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => match read_failed(&e, file) {
                Some(err) => return Err(err),
                None => break,
            },
        }
    }
    buf.truncate(got);
    Ok(buf)
}

/// Whether the file is an SVG drawing (formats.looks_svg, formats.py:1292-1303).
/// Its "<svg" tag can come after any amount of preamble (a licence, a DOCTYPE
/// with entities), so when the head is a full `HEAD_BYTES` of text that has no
/// tag yet, the first 64 kB are searched.
pub fn looks_svg(file: &Path, head: &[u8]) -> Result<bool, Error> {
    let kind = sniff(head, &extension(file));
    if kind.is_none() && head.len() == HEAD_BYTES && lstrip_bom_space(head).first() == Some(&b'<') {
        let mut fh = File::open(file).map_err(|e| open_failed(&e, file))?;
        let text = read_up_to(&mut fh, SVG_SEARCH, file)?;
        return Ok(has_svg_tag(&text));
    }
    Ok(kind == Some(Kind::Svg))
}

/// An "<svg" tag in 8-bit text, or in UTF-16 that says so at its start.
fn has_svg_tag(text: &[u8]) -> bool {
    let wide = text.starts_with(b"\xff\xfe") || text.starts_with(b"\xfe\xff");
    contains(text, b"<svg") || (wide && contains(text, b"<\0s\0v\0g"))
}

/// Whether a TIFF is one ordinary picture, not a camera RAW whose first page
/// is only a small preview (formats._plain_tiff, formats.py:1272-1289).
///
/// Read with the TIFF IFD reader (`tiff::plain_tiff`); any failure to read
/// the file gives false, as Python's does when tifffile fails.
pub fn plain_tiff(file: &Path) -> bool {
    crate::tiff::plain_tiff(file)
}

/// What kind of picture the file at `file` is, given its head (up to
/// `HEAD_BYTES` from the start) and its size in bytes: the part of
/// formats.identify (formats.py:1323-1347) after the file is read.
///
/// Python's Pillow step (`_pillow_open`) is followed in Pillow's order
/// (`small::pil::open`): a file one of the readers ported there opens is
/// `Kind::Pillow`; one that the reader of a dropped kind would take (its
/// own test, PHASE5_DESIGN 4.10) is that kind, which has no reader and
/// gives the dropped-kind message. IM has no test in Pillow: a `.im` file
/// with a line feed in its first 100 bytes (the first check of Pillow's
/// parser) is IM. Any other file Pillow would read (FLI, SPIDER ...) stays
/// unnamed: `NOT_A_PICTURE`, a listed deviation.
pub fn identify_head(file: &Path, head: &[u8], size: u64) -> Result<Option<Kind>, Error> {
    let ext = extension(file);
    let kind = sniff(head, &ext);
    if kind == Some(Kind::Raw) && is_tiff_magic(head) && plain_tiff(file) && !crate::raw::behind_a_small_page(file) {
        return Ok(Some(Kind::Tiff)); // an ordinary TIFF under a camera's extension
    }
    if kind.is_none() {
        if looks_svg(file, head)? {
            return Ok(Some(Kind::Svg));
        }
        // `_pillow_open`: a file Pillow opens with a reader ported here (a
        // headerless DIB, a TGA under another name; `small::pil`), or one a
        // dropped kind's reader would take.
        if let Some(data) = crate::mapped::Mapped::open_view(file) {
            if let Some(kind) = crate::small::pil::identify(file, &data) {
                return Ok(Some(kind));
            }
        }
        if is_raw_ext(&ext) && 0 < size && size <= RAW_MAX {
            // A camera format not listed here, which Windows may still know.
            return Ok(Some(Kind::RawMaybe));
        }
    }
    Ok(kind)
}

/// What kind of picture the file at `file` is, or None when nothing here
/// recognises it (formats.identify). Only the head of the file is read,
/// however big it is. `file` is the name to open (Header::file); errors are
/// put in the first look's words.
pub fn identify(file: &Path) -> Result<Option<Kind>, Error> {
    if let Some(data) = crate::lent::of(file) {
        return identify_head(file, &data[..data.len().min(HEAD_BYTES)], data.len() as u64);
    }
    let mut fh = first_look::open(file)?;
    let head = read_up_to(&mut fh, HEAD_BYTES, file)?;
    let size = fh.metadata().map_err(|e| open_failed(&e, file))?.len();
    drop(fh);
    identify_head(file, &head, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        for k in Kind::ALL {
            assert_eq!(Kind::from_name(k.as_str()), Some(k));
        }
        assert_eq!(Kind::from_name("dib"), None);
    }

    #[test]
    fn a_kind_is_dropped_until_its_reader_is_ready() {
        // JPEG-LS, ten Pillow kinds (twelve extensions) and PDF.
        let later = [
            Kind::JpegLs, Kind::Icns, Kind::Sgi, Kind::Xbm, Kind::Xpm, Kind::Sun, Kind::Msp,
            Kind::Dcx, Kind::Blp, Kind::Im, Kind::Pcd, Kind::Pdf,
        ];
        for k in Kind::ALL {
            let ready = crate::kinds::of(k).is_some_and(|r| r.ready());
            assert_eq!(k.dropped(), later.contains(&k) && !ready, "{k:?}");
            assert!(!k.dropped() || k.display_name().is_some(), "{k:?}");
        }
    }

    #[test]
    fn extension_follows_splitext() {
        let e = |s: &str| extension(Path::new(s));
        assert_eq!(e(r"C:\a\b.PNG"), ".png");
        assert_eq!(e(r"C:\a\b.tar.GZ"), ".gz");
        assert_eq!(e(r"C:\a\.bashrc"), "");
        assert_eq!(e(r"C:\a\..x"), "");
        assert_eq!(e(r"C:\a\...x.y"), ".y");
        assert_eq!(e(r"C:\a\b."), ".");
        assert_eq!(e(r"C:\a.d\b"), "");
        assert_eq!(e(r"C:/a.d/b"), "");
        assert_eq!(e(r"C:\a\b.Cr2"), ".cr2");
        assert_eq!(e("b"), "");
        assert_eq!(e(r"\\?\C:\x\y.DNG"), ".dng");
    }

    #[test]
    fn python_whitespace() {
        for b in [b' ', b'\t', b'\n', b'\r', 0x0b, 0x0c] {
            assert!(py_space(b));
        }
        for b in [0u8, 0x1c, 0x85, 0xa0, b'a'] {
            assert!(!py_space(b));
        }
    }
}
