//! T5: what a file is, by its contents (design §4.3, Appendix C;
//! formats.py:127-198, 1272-1347). Heads are built by hand, one test per
//! signature row and per structural rule; `identify` is tried on real files.
//!
//! The ignored test `same_kinds_as_python` runs the repository's own
//! `formats.identify` (with .venv's Python) over generated samples and
//! compares: `cargo test -p dfv_engine --test identify -- --ignored`.

use std::fs;
use std::path::{Path, PathBuf};

use dfv_engine::first_look::HEAD_BYTES;
use dfv_engine::paths::long_path;
use dfv_engine::sniff::{extension, identify_head, looks_svg, RAW_EXTS};
use dfv_engine::{identify, sniff, ErrorKind, Kind};

/// `head` padded with zeros to `len` bytes.
fn padded(head: &[u8], len: usize) -> Vec<u8> {
    let mut v = head.to_vec();
    v.resize(len.max(head.len()), 0);
    v
}

fn k(head: &[u8], ext: &str) -> Option<Kind> {
    sniff(head, ext)
}

/// A fresh folder under %TEMP%, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("dfv_t5_{}_{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------
// 1. Signatures at offset 0
// ---------------------------------------------------------------------------

#[test]
fn sig_png() {
    let h = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
    assert_eq!(k(h, ".png"), Some(Kind::Png));
    assert_eq!(k(h, ""), Some(Kind::Png));
    assert_eq!(k(&h[..7], ".png"), None);
}

#[test]
fn sig_png_apng() {
    let h = b"\x89PNG\r\n\x1a\n";
    assert_eq!(k(h, ".apng"), Some(Kind::Apng));
    // An APNG named .png is a PNG here (its frames are not looked for).
    assert_eq!(k(h, ".png"), Some(Kind::Png));
}

#[test]
fn sig_jpegls() {
    assert_eq!(k(b"\xff\xd8\xff\xf7\x00\x0b", ".jpg"), Some(Kind::JpegLs));
    assert_eq!(k(b"\xff\xd8\xff\xf7", ""), Some(Kind::JpegLs));
}

#[test]
fn sig_jpeg() {
    assert_eq!(k(b"\xff\xd8\xff\xe0\x00\x10JFIF\0", ".jpg"), Some(Kind::Jpeg));
    assert_eq!(k(b"\xff\xd8\xff", ""), Some(Kind::Jpeg));
    assert_eq!(k(b"\xff\xd8", ".jpg"), None);
}

#[test]
fn sig_jpeg_jls() {
    // A JPEG-LS file that begins with an application marker.
    assert_eq!(k(b"\xff\xd8\xff\xe0\x00\x10", ".jls"), Some(Kind::JpegLs));
    assert_eq!(k(b"\xff\xd8\xff\xe0", ".JLS"), Some(Kind::Jpeg)); // ext is lower-cased by the caller
}

#[test]
fn sig_gif() {
    assert_eq!(k(b"GIF87a\x01\0\x01\0", ""), Some(Kind::Gif));
    assert_eq!(k(b"GIF89a", ".png"), Some(Kind::Gif));
    assert_eq!(k(b"GIF88a", ""), None);
}

#[test]
fn sig_jpegxl_codestream() {
    assert_eq!(k(b"\xff\x0a\xfa", ""), Some(Kind::JpegXl));
}

#[test]
fn sig_jpegxl_box() {
    assert_eq!(k(b"\x00\x00\x00\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl ", ""), Some(Kind::JpegXl));
}

#[test]
fn sig_jpeg2k_jp2() {
    assert_eq!(k(b"\x00\x00\x00\x0cjP  \r\n\x87\n\0\0\0\x14ftypjp2 ", ""), Some(Kind::Jpeg2k));
}

#[test]
fn sig_jpeg2k_codestream() {
    assert_eq!(k(b"\xff\x4f\xff\x51\x00\x2f", ""), Some(Kind::Jpeg2k));
}

#[test]
fn sig_jpegxr() {
    assert_eq!(k(b"II\xbc\x01", ".jxr"), Some(Kind::JpegXr));
}

#[test]
fn sig_qoi() {
    assert_eq!(k(b"qoif\0\0\0\x40\0\0\0\x40\x03\x00", ""), Some(Kind::Qoi));
}

#[test]
fn sig_dds() {
    assert_eq!(k(b"DDS \x7c\0\0\0", ""), Some(Kind::Dds));
}

#[test]
fn sig_exr() {
    assert_eq!(k(b"\x76\x2f\x31\x01\x02\0\0\0", ""), Some(Kind::Exr));
}

#[test]
fn sig_rgbe_radiance() {
    assert_eq!(k(b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n", ".pic"), Some(Kind::Rgbe));
}

#[test]
fn sig_rgbe_rgbe() {
    assert_eq!(k(b"#?RGBE\n", ""), Some(Kind::Rgbe));
}

#[test]
fn sig_psd() {
    assert_eq!(k(b"8BPS\0\x01", ".psd"), Some(Kind::Psd));
    assert_eq!(k(b"8BPS\0\x02", ".psb"), Some(Kind::Psd));
}

#[test]
fn sig_fits() {
    assert_eq!(k(b"SIMPLE  =                    T", ".fits"), Some(Kind::Fits));
    assert_eq!(k(b"SIMPLE =", ".fits"), None);
}

#[test]
fn sig_raw_fuji() {
    assert_eq!(k(b"FUJIFILMCCD-RAW 0201", ".raf"), Some(Kind::Raw));
}

#[test]
fn sig_raw_sigma() {
    assert_eq!(k(b"FOVb\x04\0", ".x3f"), Some(Kind::Raw));
}

#[test]
fn sig_raw_minolta() {
    assert_eq!(k(b"\0MRM\0\0", ".mrw"), Some(Kind::Raw));
}

#[test]
fn sig_raw_olympus() {
    assert_eq!(k(b"IIRO\x08\0", ".orf"), Some(Kind::Raw));
    assert_eq!(k(b"IIRS\x08\0", ".orf"), Some(Kind::Raw));
    assert_eq!(k(b"MMOR\0\0", ".orf"), Some(Kind::Raw));
}

#[test]
fn sig_raw_panasonic() {
    assert_eq!(k(b"IIU\0\x08\0\0\0", ".rw2"), Some(Kind::Raw));
    // Not a camera extension: still RAW (the bytes decide).
    assert_eq!(k(b"IIU\0\x08\0\0\0", ".tif"), Some(Kind::Raw));
}

#[test]
fn signatures_win_over_the_extension() {
    assert_eq!(k(b"\xff\xd8\xff\xe1", ".png"), Some(Kind::Jpeg));
    assert_eq!(k(b"\x89PNG\r\n\x1a\n", ".jpg"), Some(Kind::Png));
    assert_eq!(k(b"qoif", ".tga"), Some(Kind::Qoi));
}

// ---------------------------------------------------------------------------
// 2. Structural checks
// ---------------------------------------------------------------------------

#[test]
fn tiff_magic_all_four() {
    for m in [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"] {
        let h = padded(m, 16);
        assert_eq!(k(&h, ".tif"), Some(Kind::Tiff));
        assert_eq!(k(&h, ""), Some(Kind::Tiff));
        assert_eq!(k(&h, ".nef"), Some(Kind::Raw));
    }
    assert_eq!(k(b"II*", ".tif"), None);
    assert_eq!(k(b"MM*\0", ".tif"), None);
}

#[test]
fn tiff_magic_with_every_raw_ext() {
    for ext in RAW_EXTS {
        assert_eq!(k(b"II*\0\x08\0\0\0", ext), Some(Kind::Raw), "{ext}");
    }
    assert_eq!(k(b"II*\0\x08\0\0\0", ".tiff"), Some(Kind::Tiff));
    assert_eq!(k(b"II*\0\x08\0\0\0", ".heic"), Some(Kind::Tiff));
}

#[test]
fn webp() {
    assert_eq!(k(b"RIFF\x24\0\0\0WEBPVP8 ", ""), Some(Kind::Webp));
    assert_eq!(k(b"RIFF\x24\0\0\0WAVEfmt ", ""), None);
    assert_eq!(k(b"RIFF\x24\0\0\0WEB", ""), None);
}

/// An ISO `ftyp` box: size, "ftyp", major brand, minor version, compatible brands.
fn ftyp(size: u32, major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
    let mut v = size.to_be_bytes().to_vec();
    v.extend_from_slice(b"ftyp");
    v.extend_from_slice(major);
    v.extend_from_slice(&[0, 0, 0, 0]);
    for b in compat {
        v.extend_from_slice(*b);
    }
    v
}

#[test]
fn ftyp_avif() {
    assert_eq!(k(&ftyp(24, b"avif", &[b"mif1", b"miaf"]), ""), Some(Kind::Avif));
    assert_eq!(k(&ftyp(20, b"avis", &[b"msf1"]), ""), Some(Kind::Avif));
    // AVIF wins over a HEVC brand listed earlier.
    assert_eq!(k(&ftyp(28, b"mif1", &[b"heic", b"avif", b"miaf"]), ""), Some(Kind::Avif));
}

#[test]
fn ftyp_heic() {
    for b in [b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1"] {
        assert_eq!(k(&ftyp(16, b, &[]), ""), Some(Kind::Heif), "{}", String::from_utf8_lossy(b));
    }
    assert_eq!(k(&ftyp(24, b"isom", &[b"mif1", b"heic"]), ""), Some(Kind::Heif));
}

#[test]
fn ftyp_mif1_alone() {
    assert_eq!(k(&ftyp(16, b"mif1", &[]), ".heif"), Some(Kind::Heif));
    assert_eq!(k(&ftyp(20, b"isom", &[b"mif1"]), ""), Some(Kind::Heif));
}

#[test]
fn ftyp_crx() {
    assert_eq!(k(&ftyp(24, b"crx ", &[b"isom", b"crx "]), ".cr3"), Some(Kind::Raw));
    // Only the major brand counts for crx.
    assert_eq!(k(&ftyp(20, b"isom", &[b"crx "]), ".cr3"), None);
}

#[test]
fn ftyp_video_is_none() {
    assert_eq!(k(&ftyp(24, b"isom", &[b"iso2", b"mp41"]), ".mp4"), None);
    // A truncated box: no major brand at all.
    assert_eq!(k(b"\0\0\0\x18ftyp", ""), None);
    assert_eq!(k(b"\0\0\0\x18ftypav", ""), None);
}

#[test]
fn ftyp_brand_list_is_cut_at_the_box_size() {
    // The box says 16 bytes: the compatible brand at 16 is outside it.
    let mut h = ftyp(16, b"isom", &[]);
    h.extend_from_slice(b"avif");
    assert_eq!(k(&h, ""), None);
    // A size below 16 still reads up to 16 (max(16, size)).
    let mut h = ftyp(8, b"isom", &[]);
    h.extend_from_slice(b"avif");
    assert_eq!(k(&h, ""), None);
    // A size of 20 takes the brand at 16.
    let mut h = ftyp(20, b"isom", &[]);
    h.extend_from_slice(b"avif");
    assert_eq!(k(&h, ""), Some(Kind::Avif));
    // A huge size is cut at the head's length; a partial word is not a brand.
    let mut h = ftyp(0xFFFF_FFFF, b"isom", &[b"mp41"]);
    h.extend_from_slice(b"avi");
    assert_eq!(k(&h, ""), None);
    h.push(b'f');
    assert_eq!(k(&h, ""), Some(Kind::Avif));
}

#[test]
fn bmp() {
    for dib in [12u32, 16, 40, 52, 56, 64, 108, 124] {
        let mut h = padded(b"BM", 18);
        h[14..18].copy_from_slice(&dib.to_le_bytes());
        assert_eq!(k(&h, ""), Some(Kind::Bmp), "{dib}");
    }
    let mut h = padded(b"BM", 18);
    h[14..18].copy_from_slice(&41u32.to_le_bytes());
    assert_eq!(k(&h, ".bmp"), None);
    // Too short to hold the header size.
    assert_eq!(k(&padded(b"BM", 17), ".bmp"), None);
}

#[test]
fn pfm() {
    assert_eq!(k(b"PF\n96 64\n-1.0\n", ""), Some(Kind::Pfm));
    assert_eq!(k(b"Pf\n96 64\n-1.0\n", ""), Some(Kind::Pfm));
    assert_eq!(k(b"PF", ".pfm"), None);
    assert_eq!(k(b"PFx", ".pfm"), None);
}

#[test]
fn pam() {
    assert_eq!(k(b"P7\nWIDTH 96\n", ""), Some(Kind::Pam));
    assert_eq!(k(b"P7", ".pam"), None);
}

#[test]
fn pnm() {
    for d in b'1'..=b'6' {
        assert_eq!(k(&[b'P', d, b' '], ""), Some(Kind::Pnm), "P{}", d as char);
    }
    assert_eq!(k(b"P0 ", ".pnm"), None);
    assert_eq!(k(b"P8 ", ".pnm"), None);
    assert_eq!(k(b"P6", ".ppm"), None);
    assert_eq!(k(b"P", ".ppm"), None);
}

#[test]
fn whitespace_is_pythons_isspace() {
    // bytes.isspace(): space \t \n \r \x0b \x0c ...
    for ws in [b' ', b'\t', b'\n', b'\r', 0x0b, 0x0c] {
        assert_eq!(k(&[b'P', b'6', ws], ""), Some(Kind::Pnm), "{ws:#x}");
        assert_eq!(k(&[b'P', b'F', ws], ""), Some(Kind::Pfm), "{ws:#x}");
        assert_eq!(k(&[b'P', b'7', ws], ""), Some(Kind::Pam), "{ws:#x}");
    }
    // ... and nothing else (not \x1c-\x1f, NUL, NEL or NBSP).
    for b in [0u8, 0x1c, 0x1f, 0x85, 0xa0] {
        assert_eq!(k(&[b'P', b'6', b], ""), None, "{b:#x}");
    }
}

/// An icon directory: reserved 0, type, count, then the first entry, whose
/// offset field is at 18.
fn icon(kind: u16, count: u16, at: u32, len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len];
    v[2..4].copy_from_slice(&kind.to_le_bytes());
    v[4..6].copy_from_slice(&count.to_le_bytes());
    v[18..22].copy_from_slice(&at.to_le_bytes());
    v
}

#[test]
fn ico_and_cur() {
    assert_eq!(k(&icon(1, 1, 22, 22), ".ico"), Some(Kind::Ico));
    assert_eq!(k(&icon(2, 1, 22, 22), ".cur"), Some(Kind::Cur));
    assert_eq!(k(&icon(1, 1, 22, 22), ""), Some(Kind::Ico));
    assert_eq!(k(&icon(3, 1, 22, 22), ".ico"), None);
}

#[test]
fn ico_where_rule() {
    // The first picture can't start inside the directory: where >= 6 + 16*count.
    assert_eq!(k(&icon(1, 1, 21, 22), ".ico"), None);
    assert_eq!(k(&icon(1, 1, 22, 22), ".ico"), Some(Kind::Ico));
    assert_eq!(k(&icon(1, 3, 6 + 16 * 3 - 1, 64), ".ico"), None);
    assert_eq!(k(&icon(1, 3, 6 + 16 * 3, 64), ".ico"), Some(Kind::Ico));
    assert_eq!(k(&icon(2, 0xFFFF, 6 + 16 * 0xFFFF, 64), ".cur"), Some(Kind::Cur));
    assert_eq!(k(&icon(2, 0xFFFF, 6 + 16 * 0xFFFF - 1, 64), ".cur"), None);
    // A count of 0 is no icon.
    assert_eq!(k(&icon(1, 0, 22, 22), ".ico"), None);
    // Too short for the first entry's offset.
    assert_eq!(k(&icon(1, 1, 22, 22)[..21], ".ico"), None);
}

#[test]
fn ico_not_with_tga_name() {
    // A TGA can start 00 00 01 00: with a .tga name it is never an icon.
    assert_eq!(k(&icon(1, 1, 22, 22), ".tga"), None);
}

#[test]
fn pcx() {
    let mut h = vec![0u8; 128];
    h[0] = 0x0A;
    for (v, e, b) in [(0u8, 0u8, 1u8), (2, 1, 2), (3, 1, 4), (4, 0, 8), (5, 1, 8)] {
        h[1] = v;
        h[2] = e;
        h[3] = b;
        assert_eq!(k(&h, ""), Some(Kind::Pcx), "{v} {e} {b}");
    }
    h[1] = 1;
    assert_eq!(k(&h, ".pcx"), None);
    h[1] = 5;
    h[2] = 2;
    assert_eq!(k(&h, ".pcx"), None);
    h[2] = 1;
    h[3] = 3;
    assert_eq!(k(&h, ".pcx"), None);
    h[3] = 8;
    assert_eq!(k(&h[..127], ".pcx"), None);
}

#[test]
fn hdr_without_a_signature() {
    assert_eq!(k(b"#?PROGRAM\n", ".hdr"), Some(Kind::Rgbe));
    assert_eq!(k(b"#?PROGRAM\n", ".pic"), None);
    let mut h = b"# made by hand\n".to_vec();
    h.resize(1000, b' ');
    h.extend_from_slice(b"FORMAT=32-bit_rle_rgbe\n");
    assert_eq!(k(&h, ".hdr"), Some(Kind::Rgbe));
    // Only the first 1024 bytes are searched.
    let mut h = b"# made by hand\n".to_vec();
    h.resize(1010, b' ');
    h.extend_from_slice(b"FORMAT=32-bit_rle_rgbe\n");
    assert_eq!(k(&h, ".hdr"), None);
}

#[test]
fn svg_tag_anywhere_in_the_head() {
    assert_eq!(k(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", ""), Some(Kind::Svg));
    let mut h = vec![b'x'; HEAD_BYTES - 4];
    h.extend_from_slice(b"<svg");
    assert_eq!(k(&h, ".txt"), Some(Kind::Svg));
    assert_eq!(k(b"<SVG>", ""), None);
}

#[test]
fn svg_by_name() {
    assert_eq!(k(b"<?xml version=\"1.0\"?>", ".svg"), Some(Kind::Svg));
    assert_eq!(k(b"<?xml version=\"1.0\"?>", ".xml"), None);
    assert_eq!(k(b"\x1f\x8b\x08\0", ".svgz"), Some(Kind::Svg));
    assert_eq!(k(b"\x1f\x8b\x08\0", ".svg"), Some(Kind::Svg));
    assert_eq!(k(b"\x1f\x8b\x08\0", ".gz"), None);
    assert_eq!(k(b"hello", ".svg"), None);
}

#[test]
fn svg_strip_is_a_set_of_bytes() {
    // bytes.lstrip strips any of EF BB BF space \t \r \n, in any order and
    // any number: not one BOM followed by whitespace.
    assert_eq!(k(b"\xef\xbb\xbf<svg", ""), Some(Kind::Svg));
    assert_eq!(k(b"\xef\xbb\xbf  <x/>", ".svg"), Some(Kind::Svg));
    assert_eq!(k(b" \r\n\t\xbf\xbb\xef\xef<x/>", ".svg"), Some(Kind::Svg));
    assert_eq!(k(b"\n\xbb<x/>", ".svg"), Some(Kind::Svg));
    // \x0b and \x0c are not in the set.
    assert_eq!(k(b"\x0c<x/>", ".svg"), None);
    // The gzip test looks at the head itself, not after stripping.
    assert_eq!(k(b" \x1f\x8b", ".svgz"), None);
}

/// A TGA header: id length, colour-map type, image type, ..., width, height, depth.
fn tga(cmap: u8, kind: u8, w: u16, h: u16, depth: u8) -> Vec<u8> {
    let mut v = vec![0u8; 18];
    v[1] = cmap;
    v[2] = kind;
    v[12..14].copy_from_slice(&w.to_le_bytes());
    v[14..16].copy_from_slice(&h.to_le_bytes());
    v[16] = depth;
    v
}

#[test]
fn tga_only_with_tga_name() {
    assert_eq!(k(&tga(0, 2, 96, 64, 24), ".tga"), Some(Kind::Tga));
    assert_eq!(k(&tga(0, 2, 96, 64, 24), ""), None);
    assert_eq!(k(&tga(0, 2, 96, 64, 24), ".tpic"), None);
    for t in [1u8, 2, 3, 9, 10, 11] {
        assert_eq!(k(&tga(t & 1, t, 4, 4, 8), ".tga"), Some(Kind::Tga), "type {t}");
    }
    for d in [8u8, 15, 16, 24, 32] {
        assert_eq!(k(&tga(0, 2, 4, 4, d), ".tga"), Some(Kind::Tga), "depth {d}");
    }
}

#[test]
fn tga_rules() {
    assert_eq!(k(&tga(2, 2, 96, 64, 24), ".tga"), None);
    assert_eq!(k(&tga(0, 4, 96, 64, 24), ".tga"), None);
    assert_eq!(k(&tga(0, 2, 96, 64, 12), ".tga"), None);
    assert_eq!(k(&tga(0, 2, 0, 64, 24), ".tga"), None);
    assert_eq!(k(&tga(0, 2, 96, 0, 24), ".tga"), None);
    assert_eq!(k(&tga(0, 2, 96, 64, 24)[..17], ".tga"), None);
    // A TGA that starts 00 00 01 00 with a count and offset that look like
    // an icon's: with .tga it is a TGA.
    let mut h = tga(0, 1, 96, 64, 8);
    h.extend_from_slice(&[0; 4]);
    h[4] = 1;
    h[18] = 22;
    assert_eq!(k(&h, ".tga"), Some(Kind::Tga));
    assert_eq!(k(&h, ".ico"), Some(Kind::Ico));
}

#[test]
fn nothing_known() {
    assert_eq!(k(b"", ""), None);
    assert_eq!(k(b"", ".png"), None);
    assert_eq!(k(b"not a picture at all ", ".jpg"), None);
    assert_eq!(k(&[0u8; 4096], ".dng"), None);
}

#[test]
fn order_tiff_before_ftyp_before_bmp() {
    // TIFF magic, then "ftyp" at 4: TIFF wins (it is checked first).
    let mut h = b"II*\0ftypavif".to_vec();
    h.resize(16, 0);
    assert_eq!(k(&h, ""), Some(Kind::Tiff));
    // "BM" then ftyp at 4: the ISO rules decide, and say None.
    let mut h = b"BM\0\0ftypisom".to_vec();
    h.resize(18, 0);
    h[14] = 40;
    assert_eq!(k(&h, ""), None);
}

#[test]
fn display_names() {
    assert_eq!(Kind::Jpeg.display_name(), Some("JPEG"));
    assert_eq!(Kind::Heif.display_name(), Some("HEIC"));
    assert_eq!(Kind::Raw.display_name(), Some("camera RAW"));
    assert_eq!(Kind::Pnm.display_name(), Some("PPM"));
    assert_eq!(Kind::Exr.display_name(), Some("OpenEXR"));
    assert_eq!(Kind::Psd.display_name(), Some("Photoshop"));
    assert_eq!(Kind::RawMaybe.display_name(), None);
    assert_eq!(Kind::Pillow.display_name(), None);
    assert_eq!(Kind::RawMaybe.as_str(), "raw?");
    assert_eq!(Kind::JpegLs.as_str(), "jpegls");
}

// ---------------------------------------------------------------------------
// identify, on real files
// ---------------------------------------------------------------------------

#[test]
fn identify_png_and_apng() {
    let s = Scratch::new("png");
    let head = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR";
    assert_eq!(identify(&s.file("a.png", head)).unwrap(), Some(Kind::Png));
    assert_eq!(identify(&s.file("a.apng", head)).unwrap(), Some(Kind::Apng));
    assert_eq!(identify(&s.file("b.APNG", head)).unwrap(), Some(Kind::Apng));
}

#[test]
fn identify_jpeg_and_jls() {
    let s = Scratch::new("jpeg");
    let head = b"\xff\xd8\xff\xe0\x00\x10JFIF\0";
    assert_eq!(identify(&s.file("a.jpg", head)).unwrap(), Some(Kind::Jpeg));
    assert_eq!(identify(&s.file("a.jls", head)).unwrap(), Some(Kind::JpegLs));
    assert_eq!(identify(&s.file("b.JLS", head)).unwrap(), Some(Kind::JpegLs));
}

#[test]
fn identify_cr2_with_tiff_magic_is_raw() {
    let s = Scratch::new("cr2");
    // As a real CR2: two IFDs (IFD0 at 16 with one entry, IFD1 at 40), so
    // `plain_tiff` says no (T14; formats.identify gives "raw" for this file,
    // checked with the .venv's Python on 2026-12-12).
    let mut head = padded(b"II*\0\x10\0\0\0CR\x02\0", 64);
    head[16..18].copy_from_slice(&1u16.to_le_bytes());
    head[18..30].copy_from_slice(&[0x00, 0x01, 0x03, 0x00, 0x01, 0, 0, 0, 0x08, 0, 0, 0]);
    head[30..34].copy_from_slice(&40u32.to_le_bytes());
    assert_eq!(identify(&s.file("a.cr2", &head)).unwrap(), Some(Kind::Raw));
    assert_eq!(identify(&s.file("a.CR2", &head)).unwrap(), Some(Kind::Raw));
    assert_eq!(identify(&s.file("a.tif", &head)).unwrap(), Some(Kind::Tiff));
    // One page and nothing camera-like in it: an ordinary TIFF under a
    // camera's name, as Python's _plain_tiff says (tiff for all three).
    let one_page = padded(b"II*\0\x10\0\0\0CR\x02\0", 64);
    assert_eq!(identify(&s.file("b.cr2", &one_page)).unwrap(), Some(Kind::Tiff));
    assert_eq!(identify(&s.file("b.tif", &one_page)).unwrap(), Some(Kind::Tiff));
}

#[test]
fn identify_tga_only_by_name() {
    let s = Scratch::new("tga");
    let mut data = tga(0, 2, 2, 2, 24);
    data.extend_from_slice(&[9; 12]);
    assert_eq!(identify(&s.file("a.tga", &data)).unwrap(), Some(Kind::Tga));
    assert_eq!(identify(&s.file("a.TGA", &data)).unwrap(), Some(Kind::Tga));
    // Under another name sniff gives nothing, and formats.identify asks
    // Pillow, whose TGA reader opens it: "pillow" (P5-6; Python's
    // ImageStore reads it as "TGA via Pillow").
    assert_eq!(identify(&s.file("a.bin", &data)).unwrap(), Some(Kind::Pillow));
}

#[test]
fn identify_svg_tag_within_the_head() {
    let s = Scratch::new("svghead");
    let mut data = b"<?xml version=\"1.0\"?>\n<!-- ".to_vec();
    data.resize(HEAD_BYTES - 4, b'x');
    data.extend_from_slice(b"<svg/>");
    // "<svg" ends exactly at byte 4096: found in the head, whatever the name.
    assert_eq!(identify(&s.file("a.xml", &data)).unwrap(), Some(Kind::Svg));
    assert_eq!(identify(&s.file("a", &data)).unwrap(), Some(Kind::Svg));
}

#[test]
fn identify_svg_after_a_long_preamble() {
    let s = Scratch::new("svglong");
    let mut data = b"\xef\xbb\xbf <?xml version=\"1.0\"?>\n<!-- ".to_vec();
    data.resize(60_000, b'x');
    data.extend_from_slice(b" --><svg xmlns=\"http://www.w3.org/2000/svg\"/>");
    // The head (4096 bytes of text starting "<") has no tag: the first 64 kB
    // are searched, whatever the name.
    let p = s.file("a.xml", &data);
    assert_eq!(sniff(&data[..HEAD_BYTES], ".xml"), None);
    assert!(looks_svg(&p, &data[..HEAD_BYTES]).unwrap());
    assert_eq!(identify(&p).unwrap(), Some(Kind::Svg));
    // Past 65536 bytes it is not found.
    let mut far = data[..60_000].to_vec();
    far.resize(65_534, b'x');
    far.extend_from_slice(b"<svg/>");
    assert_eq!(identify(&s.file("far.xml", &far)).unwrap(), None);
    // A head shorter than 4096 bytes is not searched further.
    let mut short = b"<?xml?>".to_vec();
    short.resize(HEAD_BYTES - 1, b' ');
    assert_eq!(identify(&s.file("short.xml", &short)).unwrap(), None);
    // A full head that doesn't start with "<" is not searched.
    let mut text = b"x".to_vec();
    text.resize(10_000, b' ');
    text.extend_from_slice(b"<svg/>");
    assert_eq!(identify(&s.file("text.xml", &text)).unwrap(), None);
}

#[test]
fn identify_raw_maybe() {
    let s = Scratch::new("rawq");
    let junk = b"not a picture at all ".repeat(40);
    for ext in RAW_EXTS {
        let p = s.file(&format!("a{ext}"), &junk);
        assert_eq!(identify(&p).unwrap(), Some(Kind::RawMaybe), "{ext}");
    }
    assert_eq!(identify(&s.file("a.NEF", &junk)).unwrap(), Some(Kind::RawMaybe));
    assert_eq!(identify(&s.file("a.jpg", &junk)).unwrap(), None);
    // An empty file is not a RAW (0 < size).
    assert_eq!(identify(&s.file("empty.nef", b"")).unwrap(), None);
    // Nor one over RAW_MAX (by its size alone).
    let p = s.0.join("x.nef");
    assert_eq!(identify_head(&p, &junk, (1 << 30) + 1).unwrap(), None);
    assert_eq!(identify_head(&p, &junk, 1 << 30).unwrap(), Some(Kind::RawMaybe));
}

/// The names since P6-F4, and a camera's file told by its contents.
#[test]
fn canon_crw_and_pdf() {
    let crw = padded(b"II\x1a\0\0\0HEAPCCDR\x02\0\x01\0", 64);
    assert_eq!((k(&crw, ".crw"), k(&crw, ".jpg")), (Some(Kind::Raw), Some(Kind::Raw)));
    let mut pdf = padded(b"%PDF-1.7\n", 1100);
    assert_eq!(k(&pdf, ""), Some(Kind::Pdf));
    pdf.rotate_right(1000);
    assert_eq!(k(&pdf, ".pdf"), Some(Kind::Pdf));
    pdf.rotate_right(30);
    assert_eq!(k(&pdf, ".pdf"), None);
    // (A picture that holds the words is the picture.)
    assert_eq!(k(&padded(b"\x89PNG\r\n\x1a\n%PDF-", 64), ".pdf"), Some(Kind::Png));
}

/// What is no picture says what it is, once for all; nothing is tried on it.
#[test]
fn a_file_of_another_program_is_named() {
    let s = Scratch::new("foreign");
    for (name, head, want) in [
        ("a.jpg", &b"\0\0\0\x18ftypisom\0\0\x02\0isomiso2"[..], "This is a video or a sound, and Deep Field Viewer doesn't open these, only pictures."),
        ("a.wmf", b"\xd7\xcd\xc6\x9a", "This is a WMF file, a drawing or a page, which Deep Field Viewer doesn't open."),
        ("a.dat", b"NRRD0004\n", "This is an NRRD volume, a body in many slices, which Deep Field Viewer doesn't open."),
        ("a.djvu", b"AT&TFORM", "This is a DjVu file, a kind of picture Deep Field Viewer doesn't open."),
    ] {
        let e = dfv_engine::Store::open(&s.file(name, &padded(head, 600)), dfv_engine::Budget::now()).err().unwrap();
        assert!(e.kind == ErrorKind::Unreadable && e.reason.starts_with(want), "{name}: {e:?}");
    }
}

#[test]
fn identify_reads_only_the_head() {
    let s = Scratch::new("bighead");
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    data.resize(1 << 20, 7);
    assert_eq!(identify(&s.file("big.png", &data)).unwrap(), Some(Kind::Png));
}

#[test]
fn identify_missing_file() {
    let s = Scratch::new("missing");
    let e = identify(&s.0.join("gone.png")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::FileNotFound);
}

#[test]
fn identify_long_path() {
    let s = Scratch::new("long");
    let mut dir = s.0.clone();
    while dir.as_os_str().len() < 240 {
        dir = dir.join("abcdefghijklmnopqrstuvwxyz");
    }
    fs::create_dir_all(long_path(&dir)).unwrap();
    let p = dir.join("a.jls");
    fs::write(long_path(&p), b"\xff\xd8\xff\xe0").unwrap();
    assert_eq!(identify(&long_path(&p)).unwrap(), Some(Kind::JpegLs));
    let _ = fs::remove_dir_all(long_path(&s.0));
}

#[test]
fn extension_of_odd_names() {
    assert_eq!(extension(Path::new(r"C:\x\.png")), "");
    assert_eq!(extension(Path::new(r"C:\x\a.")), ".");
    assert_eq!(extension(Path::new(r"C:\x.y\a")), "");
    assert_eq!(extension(Path::new(r"C:\x\A.SvGz")), ".svgz");
}

// ---------------------------------------------------------------------------
// The same kinds as Python's formats.identify (optional; needs .venv)
// ---------------------------------------------------------------------------

/// The repository root (native/dfv_engine/../..).
fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// Hand-built files for the Python comparison: (name, bytes).
fn hand_built() -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add = |name: &str, b: Vec<u8>| v.push((name.to_string(), b));
    add("sig.png", b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec());
    add("sig.apng", b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec());
    add("sig_ls.jpg", b"\xff\xd8\xff\xf7\x00\x0b".to_vec());
    add("sig.jls", b"\xff\xd8\xff\xe0\x00\x10JFIF\0".to_vec());
    add("sig87.gif", b"GIF87a".to_vec());
    add("sig.jxl", b"\xff\x0a\xfa".to_vec());
    add("box.jxl", b"\x00\x00\x00\x0cJXL \r\n\x87\n".to_vec());
    add("box.jp2", b"\x00\x00\x00\x0cjP  \r\n\x87\n".to_vec());
    add("cs.j2k", b"\xff\x4f\xff\x51".to_vec());
    add("sig.jxr", b"II\xbc\x01".to_vec());
    add("sig.qoi", b"qoif".to_vec());
    add("sig.dds", b"DDS ".to_vec());
    add("sig.exr", b"\x76\x2f\x31\x01".to_vec());
    add("radiance.pic", b"#?RADIANCE\n".to_vec());
    add("rgbe.bin", b"#?RGBE\n".to_vec());
    add("sig.psd", b"8BPS".to_vec());
    add("sig.fits", b"SIMPLE  =".to_vec());
    for (i, m) in [&b"FUJIFILMCCD-RAW"[..], b"FOVb", b"\0MRM", b"IIRO", b"IIRS", b"MMOR", b"IIU\0"].iter().enumerate() {
        add(&format!("raw{i}.bin"), m.to_vec());
    }
    for (i, m) in [b"II*\0", b"MM\0*", b"II+\0", b"MM\0+"].iter().enumerate() {
        add(&format!("magic{i}.tif"), padded(*m, 8));
        add(&format!("magic{i}.cr2"), padded(*m, 8));
    }
    add("riff.webp", b"RIFF\x24\0\0\0WEBPVP8 ".to_vec());
    add("avif.bin", ftyp(24, b"avif", &[b"mif1", b"miaf"]));
    add("heic.bin", ftyp(24, b"heic", &[b"mif1", b"heic"]));
    add("mif1.bin", ftyp(16, b"mif1", &[]));
    add("crx.cr3", ftyp(24, b"crx ", &[b"isom", b"crx "]));
    add("video.mp4", ftyp(24, b"isom", &[b"iso2", b"mp41"]));
    let mut cut = ftyp(16, b"isom", &[]);
    cut.extend_from_slice(b"avif");
    add("cut.avif", cut);
    let mut bm = padded(b"BM", 18);
    bm[14] = 40;
    add("dib.bmp", bm.clone());
    bm[14] = 41;
    add("bad.bmp", bm);
    add("a.pfm", b"Pf\x0b".to_vec());
    add("a.pam", b"P7\x0c".to_vec());
    add("a.ppm", b"P6\x0b".to_vec());
    add("b.ppm", b"P6\x1c".to_vec());
    add("a.ico", icon(1, 1, 22, 22));
    add("b.ico", icon(1, 1, 21, 22));
    add("c.cur", icon(2, 3, 54, 64));
    add("d.cur", icon(2, 3, 53, 64));
    add("icon.tga", icon(1, 1, 22, 22));
    let mut pcx = vec![0u8; 128];
    pcx[..4].copy_from_slice(&[0x0A, 5, 1, 8]);
    add("a.pcx", pcx.clone());
    add("short.pcx", pcx[..127].to_vec());
    add("a.hdr", b"#?PROGRAM\n".to_vec());
    let mut fmt = b"# by hand\n".to_vec();
    fmt.resize(1000, b' ');
    fmt.extend_from_slice(b"FORMAT=32-bit_rle_rgbe\n");
    add("b.hdr", fmt);
    add("tag.txt", b"hello <svg/>".to_vec());
    add("bom.svg", b"\n\xbb\xef <x/>".to_vec());
    add("gz.svgz", b"\x1f\x8b\x08\0".to_vec());
    add("ff.svg", b"\x0c<x/>".to_vec());
    let mut long = b"\xef\xbb\xbf <?xml version=\"1.0\"?>\n<!-- ".to_vec();
    long.resize(60_000, b'x');
    long.extend_from_slice(b" --><svg/>");
    add("long.xml", long);
    add("a.tga", tga(0, 2, 4, 4, 24));
    add("a.tgx", tga(0, 2, 4, 4, 24));
    add("b.tga", tga(0, 2, 0, 4, 24));
    add("junk.nef", b"not a picture at all ".repeat(40));
    add("junk.jpg", b"not a picture at all ".repeat(40));
    add("empty.dng", Vec::new());
    add("dotted.", b"\x89PNG\r\n\x1a\n".to_vec());
    add(".apng", b"\x89PNG\r\n\x1a\n".to_vec());
    v
}

#[test]
#[ignore = "runs the repository's Python (.venv) over generated samples"]
fn same_kinds_as_python() {
    let python = repo().join(".venv").join("Scripts").join("python.exe");
    assert!(python.exists(), "no {}", python.display());
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("identify_compare.py");
    let s = Scratch::new("python");
    for (name, bytes) in hand_built() {
        s.file(&name, &bytes);
    }
    let out = std::process::Command::new(&python)
        .arg(&script)
        .arg(repo())
        .arg(&s.0)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "python failed:\n{stderr}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let mut compared = 0;
    let mut generated = 0;
    let mut problems = Vec::new();
    for line in stdout.lines() {
        // "name\tkind" (kind "None" for None); written by identify_compare.py.
        let Some((name, py)) = line.split_once('\t') else { continue };
        if name.starts_with("gen_") {
            generated += 1;
        }
        let ours = identify(&s.0.join(name)).unwrap();
        let ours_s = ours.map_or("None", Kind::as_str);
        let fine = ours_s == py
            // Python's Pillow step is not ported (design §4.3).
            || (py == "pillow" && ours.is_none());
        if !fine {
            problems.push(format!("{name}: python {py}, engine {ours_s}"));
        }
        compared += 1;
    }
    eprintln!("{compared} files compared ({generated} generated by Python)");
    assert!(problems.is_empty(), "differences:\n{}", problems.join("\n"));
    assert!(compared >= hand_built().len(), "only {compared} compared:\n{stderr}");
    assert!(generated >= 40, "only {generated} generated samples:\n{stderr}");
}
