//! P3-9 (PHASE3_DESIGN §12b): the embedded JPEG of a camera RAW
//! (`raw_preview::find`) and `Store::open_range`.
//!
//! CR2-, NEF- and DNG-like files are built here from the JPEG fixtures of
//! `tests/fixtures/make.py`: the largest JPEG of IFD0, its SubIFDs and the IFDs
//! after it must be found (never a lossless or 12-bit one), with
//! IFD0's orientation; and `open_range` on it must give exactly the pixels
//! and facts of the same bytes opened as a file. The corpus photo.CR2, when
//! present, must give its 5184 x 3456 JPEG of IFD0, loaded with no COM DLL.

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use common::fixture;
use dfv_engine::raw_preview::{find, find_in, RawPreview};
use dfv_engine::{How, Kind, Store};

fn jpeg(name: &str) -> Vec<u8> {
    fs::read(fixture::dir().join(name)).unwrap_or_else(|e| panic!("{name}: {e} (run make.py)"))
}

/// A fake lossless (SOF3, 14-bit) sensor JPEG: a header the walker reads,
/// then filler, `len` bytes in all.
fn lossless(len: usize, w: u16, h: u16) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8, 0xFF, 0xC3, 0, 14, 14];
    v.extend_from_slice(&h.to_be_bytes());
    v.extend_from_slice(&w.to_be_bytes());
    v.extend_from_slice(&[2, 1, 0x11, 0, 2, 0x11, 0]);
    // SOS (one component), then "data".
    v.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 1, 0, 0]);
    v.resize(len - 2, 0x55);
    v.extend_from_slice(&[0xFF, 0xD9]);
    v
}

#[derive(Clone)]
enum V {
    Short(u16),
    Long(u32),
    /// A blob's offset, and its length.
    Blob(usize),
    BlobLen(usize),
    /// IFD offsets (SubIFDs).
    Ifds(Vec<usize>),
}

struct Ifd {
    entries: Vec<(u16, V)>,
    next: Option<usize>,
}

/// A classic TIFF: header, the blobs, then the IFDs (IFD 0 first in the chain).
fn tiff(little: bool, blobs: &[Vec<u8>], ifds: &[Ifd]) -> (Vec<u8>, Vec<u64>) {
    let u16b = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let u32b = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
    let mut blob_at = Vec::new();
    let mut at = 8usize;
    for b in blobs {
        blob_at.push(at);
        at += b.len() + (b.len() & 1);
    }
    let mut ifd_at = Vec::new();
    for ifd in ifds {
        ifd_at.push(at);
        let extra: usize = ifd.entries.iter().map(|(_, v)| if let V::Ifds(l) = v { if l.len() > 1 { 4 * l.len() } else { 0 } } else { 0 }).sum();
        at += 2 + 12 * ifd.entries.len() + 4 + extra;
    }
    let mut out = Vec::with_capacity(at);
    out.extend_from_slice(if little { b"II" } else { b"MM" });
    out.extend_from_slice(&u16b(42));
    out.extend_from_slice(&u32b(ifd_at[0] as u32));
    for b in blobs {
        out.extend_from_slice(b);
        if b.len() & 1 == 1 {
            out.push(0);
        }
    }
    for (k, ifd) in ifds.iter().enumerate() {
        assert_eq!(out.len(), ifd_at[k]);
        let mut entries = ifd.entries.clone();
        entries.sort_by_key(|e| e.0);
        let mut extra_at = ifd_at[k] + 2 + 12 * entries.len() + 4;
        let mut extra = Vec::new();
        out.extend_from_slice(&u16b(entries.len() as u16));
        for (tag, v) in &entries {
            out.extend_from_slice(&u16b(*tag));
            match v {
                V::Short(s) => {
                    out.extend_from_slice(&u16b(3));
                    out.extend_from_slice(&u32b(1));
                    out.extend_from_slice(&u16b(*s));
                    out.extend_from_slice(&[0, 0]);
                }
                V::Long(l) => {
                    out.extend_from_slice(&u16b(4));
                    out.extend_from_slice(&u32b(1));
                    out.extend_from_slice(&u32b(*l));
                }
                V::Blob(i) => {
                    out.extend_from_slice(&u16b(4));
                    out.extend_from_slice(&u32b(1));
                    out.extend_from_slice(&u32b(blob_at[*i] as u32));
                }
                V::BlobLen(i) => {
                    out.extend_from_slice(&u16b(4));
                    out.extend_from_slice(&u32b(1));
                    out.extend_from_slice(&u32b(blobs[*i].len() as u32));
                }
                V::Ifds(list) => {
                    out.extend_from_slice(&u16b(13));
                    out.extend_from_slice(&u32b(list.len() as u32));
                    if list.len() == 1 {
                        out.extend_from_slice(&u32b(ifd_at[list[0]] as u32));
                    } else {
                        out.extend_from_slice(&u32b(extra_at as u32));
                        for &i in list {
                            extra.extend_from_slice(&u32b(ifd_at[i] as u32));
                        }
                        extra_at += 4 * list.len();
                    }
                }
            }
        }
        out.extend_from_slice(&u32b(ifd.next.map_or(0, |n| ifd_at[n] as u32)));
        out.extend_from_slice(&extra);
    }
    (out, blob_at.iter().map(|&a| a as u64).collect())
}

fn strip(i: usize, compression: u16) -> Vec<(u16, V)> {
    vec![(0x103, V::Short(compression)), (0x111, V::Blob(i)), (0x117, V::BlobLen(i))]
}

fn interchange(i: usize) -> Vec<(u16, V)> {
    vec![(0x201, V::Blob(i)), (0x202, V::BlobLen(i))]
}

struct Built {
    data: Vec<u8>,
    at: Vec<u64>,
    blobs: Vec<Vec<u8>>,
}

/// Canon CR2: IFD0 a JPEG strip (compression 6) with the orientation, IFD1
/// a small JPEG (0x201), IFD2 a small picture without compression (whatever its
/// tag says) and IFD3 the lossless sensor data.
fn cr2_like(orientation: u16) -> Built {
    let blobs = vec![jpeg("dri_420_r5.jpg"), jpeg("jpeg_420.jpg"), vec![7; 80_000], lossless(2_000_000, 5202, 3464)];
    let mut ifd0 = strip(0, 6);
    ifd0.extend([(0x100, V::Short(1450)), (0x101, V::Short(550)), (0x112, V::Short(orientation))]);
    let ifds = [
        Ifd { entries: ifd0, next: Some(1) },
        Ifd { entries: interchange(1), next: Some(2) },
        Ifd { entries: strip(2, 6), next: Some(3) },
        Ifd { entries: strip(3, 6), next: None },
    ];
    let (data, at) = tiff(true, &blobs, &ifds);
    Built { data, at, blobs }
}

/// Nikon NEF (big-endian): IFD0 a small JPEG and two SubIFDs: the preview
/// (0x201) and the sensor data (compression 7, lossless, longer).
fn nef_like() -> Built {
    let blobs = vec![jpeg("jpeg_420.jpg"), jpeg("dfv_big.jpg"), lossless(3_000_000, 6000, 4000)];
    let mut ifd0 = interchange(0);
    ifd0.extend([(0x103, V::Short(1)), (0x112, V::Short(6)), (0x14A, V::Ifds(vec![1, 2]))]);
    let mut s1 = strip(2, 7);
    s1.push((0xFE, V::Long(0)));
    let ifds = [
        Ifd { entries: ifd0, next: None },
        Ifd { entries: [interchange(1), vec![(0x103, V::Short(6)), (0xFE, V::Long(1))]].concat(), next: None },
        Ifd { entries: s1, next: None },
    ];
    let (data, at) = tiff(false, &blobs, &ifds);
    Built { data, at, blobs }
}

/// DNG: IFD0 an uncompressed thumbnail, SubIFD 0 the sensor data as a
/// 12-bit JPEG, SubIFD 1 the preview (compression 7, a baseline JPEG).
fn dng_like() -> Built {
    let blobs = vec![vec![7u8; 256 * 3 * 4], jpeg("jpeg_12bit.jpg"), jpeg("jpeg_444.jpg")];
    let mut ifd0 = strip(0, 1);
    ifd0.push((0x14A, V::Ifds(vec![1, 2])));
    let ifds = [
        Ifd { entries: ifd0, next: None },
        Ifd { entries: strip(1, 7), next: None },
        Ifd { entries: strip(2, 7), next: None },
    ];
    let (data, at) = tiff(true, &blobs, &ifds);
    Built { data, at, blobs }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv_raw_preview_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn want(p: Option<RawPreview>, offset: u64, len: usize, size: (u32, u32), orientation: u8, ifd: u8) {
    let p = p.expect("a preview");
    assert_eq!(
        (p.offset, p.len, (p.width, p.height), p.orientation, p.ifd),
        (offset, len as u64, size, orientation, ifd)
    );
}

#[test]
fn cr2_like_gives_ifd0s_jpeg_and_the_orientation() {
    for orientation in [1u16, 6, 8, 0, 9] {
        let b = cr2_like(orientation);
        let o = if (1..=8).contains(&orientation) { orientation as u8 } else { 1 };
        want(find_in(&b.data), b.at[0], b.blobs[0].len(), (1450, 550), o, 0);
    }
}

/// Pentax' PEF and Sony's newer ARW: the JPEG of full size in the third directory. Up
/// to the fifth is looked at, and a circle ends.
#[test]
fn the_large_one_after_the_small_one() {
    let blobs = vec![lossless(2_000_000, 6000, 4000), jpeg("jpeg_420.jpg"), jpeg("dfv_big.jpg")];
    for at_ifd in 1..=5 {
        for circle in [None, Some(0), Some(at_ifd)] {
            let mut ifds = vec![Ifd { entries: [strip(0, 7), vec![(0x112, V::Short(3))]].concat(), next: Some(1) }];
            ifds.extend((1..at_ifd).map(|k| Ifd { entries: interchange(1), next: Some(k + 1) }));
            ifds.push(Ifd { entries: interchange(2), next: circle });
            let (data, at) = tiff(true, &blobs, &ifds);
            if at_ifd < 5 {
                want(find_in(&data), at[2], blobs[2].len(), (1500, 1200), 3, at_ifd as u8);
            } else {
                assert_eq!(find_in(&data).unwrap().offset, at[1], "the sixth");
            }
        }
    }
}

#[test]
fn nef_like_gives_the_subifd_preview_not_the_sensor_data() {
    let b = nef_like();
    want(find_in(&b.data), b.at[1], b.blobs[1].len(), (1500, 1200), 6, 10);
}

#[test]
fn dng_like_passes_over_a_12_bit_jpeg() {
    let b = dng_like();
    want(find_in(&b.data), b.at[2], b.blobs[2].len(), (419, 301), 1, 11);
}

#[test]
fn nothing_to_find() {
    // Not a TIFF; a TIFF with no JPEG; a JPEG whose bytes run past the end.
    assert_eq!(find_in(&jpeg("jpeg_420.jpg")), None);
    assert_eq!(find_in(b""), None);
    let blobs = vec![vec![1u8; 300]];
    let (data, _) = tiff(true, &blobs, &[Ifd { entries: strip(0, 1), next: None }]);
    assert_eq!(find_in(&data), None);
    let b = cr2_like(1);
    let cut = &b.data[..b.at[0] as usize + b.blobs[0].len() - 10];
    // IFD0's JPEG is cut: no IFD can be read past it either (the IFDs are at the end).
    assert_eq!(find_in(cut), None);
    // Only the sensor data: nothing.
    let blobs = vec![lossless(10_000, 100, 100)];
    let (data, _) = tiff(true, &blobs, &[Ifd { entries: strip(0, 7), next: None }]);
    assert_eq!(find_in(&data), None);
}

#[test]
fn find_reads_the_file() {
    let b = nef_like();
    let path = scratch("photo.nef");
    fs::write(&path, &b.data).unwrap();
    want(find(&path, fixture::PLENTY.ram).unwrap(), b.at[1], b.blobs[1].len(), (1500, 1200), 6, 10);
    assert!(find(&scratch("never_there.nef"), fixture::PLENTY.ram).is_err());
}

#[test]
fn open_how_takes_the_cameras_jpeg() {
    let b = nef_like();
    let path = scratch("asked.nef");
    fs::write(&path, &b.data).unwrap();
    let how = How { camera_preview: true, ..How::default() };
    let store = Store::open_how(&path, fixture::PLENTY, how).unwrap();
    let h = store.header();
    assert_eq!((h.kind, h.asked, h.stored_size()), (Kind::Jpeg, how, (1500, 1200)));
}

/// `open_range` on `raw` at the blob gives what the blob opened as a file does.
fn same_as_file(raw: &Path, offset: u64, blob: &[u8], name: &str) {
    let alone = scratch(name);
    fs::write(&alone, blob).unwrap();
    let a = Store::open_range(raw, offset, blob.len() as u64, fixture::PLENTY).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    let b = Store::open(&alone, fixture::PLENTY).unwrap();
    let (ha, hb) = (a.header().clone(), b.header().clone());
    assert_eq!(ha.kind, Kind::Jpeg, "{name}");
    assert_eq!(ha.path.file_name(), raw.file_name(), "{name}: the header names the RAW file");
    assert_eq!(
        (ha.width, ha.height, ha.turn, &ha.icc, ha.ppi, ha.grey, &ha.how, ha.band_h),
        (hb.width, hb.height, hb.turn, &hb.icc, hb.ppi, hb.grey, &hb.how, hb.band_h),
        "{name}"
    );
    let (mut fa, oa) = a.load_frame().unwrap();
    let (mut fb, ob) = b.load_frame().unwrap();
    assert_eq!((oa.warning, oa.rows), (ob.warning, ob.rows), "{name}");
    assert!(fa.rows() == fb.rows(), "{name}: the pixels differ");
}

#[test]
fn open_range_pixels_equal_the_jpeg_opened_as_a_file() {
    let b = cr2_like(1);
    let raw = scratch("photo.cr2");
    fs::write(&raw, &b.data).unwrap();
    // Restart markers (the parallel path) and none (the whole-file reader).
    same_as_file(&raw, b.at[0], &b.blobs[0], "dri_420_r5.jpg");
    same_as_file(&raw, b.at[1], &b.blobs[1], "jpeg_420.jpg");
    let n = nef_like();
    fs::write(scratch("photo2.nef"), &n.data).unwrap();
    same_as_file(&scratch("photo2.nef"), n.at[1], &n.blobs[1], "dfv_big.jpg");
    // A JPEG with its own EXIF turn keeps it.
    let turned = jpeg("dri_turn6.jpg");
    let blobs = vec![turned.clone()];
    let (data, at) = tiff(true, &blobs, &[Ifd { entries: strip(0, 6), next: None }]);
    let raw6 = scratch("turned.cr2");
    fs::write(&raw6, &data).unwrap();
    same_as_file(&raw6, at[0], &turned, "dri_turn6.jpg");
    assert_eq!(Store::open_range(&raw6, at[0], turned.len() as u64, fixture::PLENTY).unwrap().header().turn, 6);
}

#[test]
fn open_range_outside_the_file_or_not_a_jpeg() {
    let b = cr2_like(1);
    let raw = scratch("range.cr2");
    fs::write(&raw, &b.data).unwrap();
    let size = b.data.len() as u64;
    for (off, len) in [(size - 10, 20), (size + 1, 1), (0, 0), (u64::MAX - 1, 4)] {
        let e = Store::open_range(&raw, off, len, fixture::PLENTY).err().unwrap_or_else(|| panic!("{off}+{len} opened"));
        assert_eq!(e.kind, dfv_engine::ErrorKind::Damaged, "{off}+{len}: {e:?}");
    }
    // The lossless sensor data is not a picture the JPEG readers take.
    let e = Store::open_range(&raw, b.at[3], b.blobs[3].len() as u64, fixture::PLENTY).err().expect("SOF3 opened");
    assert_eq!(e.kind, dfv_engine::ErrorKind::Unreadable, "{e:?}");
    assert!(Store::open_range(&scratch("never_there.cr2"), 8, 100, fixture::PLENTY).is_err());
}

fn corpus_cr2() -> Option<PathBuf> {
    let data = std::env::var_os("DFV_BENCH_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"));
    let p = data.join("corpus").join("photo.CR2");
    p.is_file().then_some(p)
}

#[cfg(windows)]
fn loaded(dll: &str) -> bool {
    let name: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated name; the handle is not kept.
    unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(windows::core::PCWSTR(name.as_ptr())) }.is_ok()
}

#[test]
fn corpus_cr2_preview_is_ifd0s_5184_x_3456_jpeg_without_com() {
    let Some(path) = corpus_cr2() else {
        eprintln!("photo.CR2 not in the corpus: skipped");
        return;
    };
    let p = find(&path, fixture::PLENTY.ram).unwrap().expect("photo.CR2's preview");
    assert_eq!((p.width, p.height, p.ifd, p.orientation), (5184, 3456, 0, 1));
    let data = fs::read(&path).unwrap();
    let blob = &data[p.offset as usize..(p.offset + p.len) as usize];
    same_as_file(&path, p.offset, blob, "photo_cr2_preview.jpg");
    if option_env!("CARGO_PROFILE_RELEASE_LTO") == Some("off") {
        eprintln!("built without link-time optimization, which is what leaves these DLLs out: skipped");
        return;
    }
    #[cfg(windows)]
    for dll in ["ole32.dll", "combase.dll", "windowscodecs.dll", "oleaut32.dll"] {
        assert!(!loaded(dll), "{dll} loaded by the preview");
    }
}
