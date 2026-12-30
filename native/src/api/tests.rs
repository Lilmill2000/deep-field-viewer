//! The Rust API against the C exports it wraps: same bytes, same bands, same
//! codes; and the two pieces of new code (the inflate wrappers) against zlib.

use super::*;
use crate::ERR_IO;
use crate::png::zl;
use std::sync::atomic::Ordering;

// ---------------------------------------------------------------------------
// A PNG to decode
// ---------------------------------------------------------------------------

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    out.extend_from_slice(&zl::crc32(zl::crc32(0, name), data).to_be_bytes());
}

/// An 8-bit RGBA PNG (so the page colour matters) with rows that use every
/// filter type in turn, and its IDAT cut into chunks of `idat` bytes.
fn make_png(w: usize, h: usize, idat: usize) -> Vec<u8> {
    let mut seed = 0x2545F4914F6CDD1Du64;
    let mut raw = Vec::with_capacity(h * (1 + w * 4));
    let mut prev = vec![0u8; w * 4];
    for y in 0..h {
        let mut row = vec![0u8; w * 4];
        for x in 0..w {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let n = (seed >> 24) as u8;
            let p = &mut row[x * 4..x * 4 + 4];
            p[0] = if (x / 16 + y / 16) % 2 == 0 { n } else { (x + y) as u8 };
            p[1] = (x * 3) as u8 ^ (y as u8);
            p[2] = if y % 7 == 0 { 200 } else { n / 2 };
            p[3] = [0u8, 255, 128, n][(x + y) % 4];
        }
        // Filter 0 (None) or 2 (Up) only: both are easy to make by hand.
        let ft = (y % 2) as u8 * 2;
        raw.push(ft);
        if ft == 2 {
            raw.extend(row.iter().zip(&prev).map(|(a, b)| a.wrapping_sub(*b)));
        } else {
            raw.extend_from_slice(&row);
        }
        prev = row;
    }
    let z = zl::zlib_compress(&raw);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    for part in z.chunks(idat) {
        chunk(&mut out, b"IDAT", part);
    }
    chunk(&mut out, b"IEND", &[]);
    out
}

struct Seen {
    bands: Vec<(u32, u32)>,
}

unsafe extern "C" fn record(user: *mut c_void, y0: i32, y1: i32) -> i32 {
    let seen = &mut *(user as *mut Seen);
    if y0 != y1 {
        seen.bands.push((y0 as u32, y1 as u32));
    }
    0
}

/// Decode through the C export: (code, rows, pixels, bands, last error).
fn by_export(file: &[u8], w: u32, h: u32, stride: usize, page: u32, threads: i32, band_rows: i32) -> (i32, u32, Vec<u8>, Vec<(u32, u32)>, String) {
    let mut px = vec![0xC3u8; stride * h as usize];
    let mut rows = 77u32;
    let mut seen = Seen { bands: Vec::new() };
    let code = unsafe {
        dfv_png_decode_mem(
            file.as_ptr(),
            file.len(),
            px.as_mut_ptr(),
            stride as isize,
            w as i32,
            h as i32,
            page,
            threads,
            band_rows,
            std::ptr::null(),
            Some(record),
            &mut seen as *mut Seen as *mut c_void,
            &mut rows,
        )
    };
    (code, rows, px, seen.bands, last_error())
}

#[test]
fn api_png_decode_matches_c_export() {
    let (w, h) = (333u32, 517u32);
    let file = make_png(w as usize, h as usize, 4096);
    let probe = png_probe(&file).expect("the probe reads the header");
    assert_eq!((probe.width, probe.height, probe.bit_depth, probe.color_type), (w, h, 8, 6));

    let stride = w as usize * 3 + 5;
    let page = [0x12u8, 0x80, 0xFE];
    let cancel = AtomicI32::new(0);
    for threads in [1, 0, 4] {
        for band_rows in [0, 1, 16, 128] {
            let (code, rows, want, want_bands, _) = by_export(&file, w, h, stride, 0x1280FE, threads, band_rows);
            assert_eq!((code, rows), (OK, h));

            let mut got = vec![0xC3u8; stride * h as usize];
            let mut bands = Vec::new();
            let thread = std::thread::current().id();
            let done = png_decode(&file, &mut got, stride, w, h, page, threads, band_rows, &cancel, &mut |y0, y1| {
                assert_eq!(std::thread::current().id(), thread, "a band was reported on another thread");
                if y0 != y1 {
                    bands.push((y0, y1));
                }
                false
            });
            assert_eq!(done.map_err(|(e, r)| (e.code, r)), Ok(PngDone::Clean), "threads {threads}, bands {band_rows}");
            assert!(got == want, "the pixels differ (threads {threads}, bands {band_rows})");
            assert_eq!(bands, want_bands, "threads {threads}, bands {band_rows}");
            assert_eq!(bands.last().map(|b| b.1), Some(h));
        }
    }

    // A chunk that fails its checksum: WARNED from the export, Warned from the API, same words.
    let mut bad = file.clone();
    let idat_crc = 8 + 25 + 8 + 4096; // signature, IHDR, the first IDAT's head and body
    bad[idat_crc] ^= 0x55;
    let (code, rows, want, _, words) = by_export(&bad, w, h, stride, 0x1280FE, 0, 64);
    assert_eq!((code, rows), (WARNED, h));
    let mut got = vec![0xC3u8; stride * h as usize];
    let done = png_decode(&bad, &mut got, stride, w, h, page, 0, 64, &cancel, &mut |_, _| false);
    assert_eq!(done.map_err(|(e, r)| (e.code, r)), Ok(PngDone::Warned(words)));
    assert!(got == want);

    // A cut file: the same error and the same row count.
    let cut = &file[..file.len() / 2];
    let (code, rows, _, _, words) = by_export(cut, w, h, stride, 0x1280FE, 0, 64);
    assert!(code < 0);
    let mut got = vec![0u8; stride * h as usize];
    let err = png_decode(cut, &mut got, stride, w, h, page, 0, 64, &cancel, &mut |_, _| false).unwrap_err();
    assert_eq!((err.0, err.1), (CoreError { code, message: words }, rows));

    // Not a PNG; an output buffer too small (refused before anything is read).
    assert_eq!(png_probe(b"not a png at all, no").unwrap_err().code, ERR_DATA);
    let mut small = vec![0u8; (h as usize - 1) * stride + w as usize * 3 - 1];
    let err = png_decode(&file, &mut small, stride, w, h, page, 0, 0, &cancel, &mut |_, _| false).unwrap_err();
    assert_eq!((err.0.code, err.1), (ERR_ARGS, 0));
}

#[test]
fn api_png_decode_cancel() {
    let (w, h) = (300u32, 400u32);
    let file = make_png(w as usize, h as usize, 8192);
    let stride = w as usize * 3;
    let cancel = AtomicI32::new(0);
    for threads in [1, 0] {
        // The closure says stop after the band that ends at row 100.
        let mut px = vec![0u8; stride * h as usize];
        let mut last = 0;
        let err = png_decode(&file, &mut px, stride, w, h, [0, 0, 0], threads, 20, &cancel, &mut |_, y1| {
            last = y1;
            y1 >= 100
        })
        .unwrap_err();
        assert_eq!(err.0.code, CANCELLED);
        assert_eq!(err.0.code, 1);
        assert_eq!(last, 100);
        assert!((100..h).contains(&err.1), "{} rows", err.1);
    }

    // The flag, set before the call: nothing is decoded.
    cancel.store(1, Ordering::Relaxed);
    let mut px = vec![0u8; stride * h as usize];
    let mut called = false;
    let err = png_decode(&file, &mut px, stride, w, h, [0, 0, 0], 0, 20, &cancel, &mut |_, _| {
        called = true;
        false
    })
    .unwrap_err();
    assert_eq!((err.0.code, err.1, called), (1, 0, false));
    cancel.store(0, Ordering::Relaxed);

    // A panic in the closure stops the decode and comes out after the export returned.
    let caught = catch_unwind(AssertUnwindSafe(|| {
        let mut px = vec![0u8; stride * h as usize];
        let _ = png_decode(&file, &mut px, stride, w, h, [0, 0, 0], 0, 20, &cancel, &mut |_, y1| {
            if y1 >= 60 {
                panic!("from the band closure");
            }
            false
        });
    }));
    let panic = caught.expect_err("the panic comes out");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"from the band closure"));
    // And the API still works on this thread afterwards.
    let mut px = vec![0u8; stride * h as usize];
    assert!(png_decode(&file, &mut px, stride, w, h, [0, 0, 0], 0, 20, &cancel, &mut |_, _| false).is_ok());
}

/// One decode's result, for comparing roads: (code or Clean/Warned words,
/// rows on error, pixels, bands).
type Decoded = (Result<PngDone, (CoreError, u32)>, Vec<u8>, Vec<(u32, u32)>);

fn decoded(
    h: u32,
    stride: usize,
    decode: impl FnOnce(&mut [u8], &mut dyn FnMut(u32, u32) -> bool) -> Result<PngDone, (CoreError, u32)>,
) -> Decoded {
    let mut px = vec![0xC3u8; stride * h as usize];
    let mut bands = Vec::new();
    let done = decode(&mut px, &mut |y0, y1| {
        if y0 != y1 {
            bands.push((y0, y1));
        }
        false
    });
    (done, px, bands)
}

#[test]
fn api_png_decode_file_matches_the_mapped_decode() {
    // A name that is not plain ASCII, so the path is taken as Windows takes it.
    let dir = std::env::temp_dir().join(format!("dfv_api_byname_{}_é ü", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let page = [0x12u8, 0x80, 0xFE];
    let cancel = AtomicI32::new(0);
    // Small (one thread) and big enough for the many-thread road (over 4 MiB inflated).
    for (w, h, idat) in [(333u32, 517u32, 4096usize), (1200, 1000, 65536)] {
        let file = make_png(w as usize, h as usize, idat);
        let mut bad = file.clone();
        bad[8 + 25 + 8 + idat] ^= 0x55; // the first IDAT's checksum
        let cut = file[..file.len() / 2].to_vec();
        for (tag, bytes) in [("good", &file), ("bad_crc", &bad), ("cut", &cut)] {
            let path = dir.join(format!("{w}x{h} {tag}.png"));
            std::fs::write(&path, bytes).unwrap();
            let stride = w as usize * 3 + 7;
            for threads in [1, 0, 4] {
                for band_rows in [0, 16] {
                    let want = decoded(h, stride, |px, f| png_decode(bytes, px, stride, w, h, page, threads, band_rows, &cancel, f));
                    let got = decoded(h, stride, |px, f| png_decode_file(&path, px, stride, w, h, page, threads, band_rows, &cancel, f));
                    assert_eq!(got.0, want.0, "{tag} {w}x{h}, threads {threads}, bands {band_rows}");
                    assert!(got.1 == want.1, "the pixels differ: {tag} {w}x{h}, threads {threads}, bands {band_rows}");
                    assert_eq!(got.2, want.2, "{tag} {w}x{h}, threads {threads}, bands {band_rows}");
                }
            }
            match tag {
                "good" => assert!(matches!(decoded(h, stride, |px, f| png_decode_file(&path, px, stride, w, h, page, 0, 0, &cancel, f)).0, Ok(PngDone::Clean))),
                "bad_crc" => assert!(matches!(decoded(h, stride, |px, f| png_decode_file(&path, px, stride, w, h, page, 0, 0, &cancel, f)).0, Ok(PngDone::Warned(_)))),
                _ => assert!(decoded(h, stride, |px, f| png_decode_file(&path, px, stride, w, h, page, 0, 0, &cancel, f)).0.is_err()),
            }
        }
    }

    // A file that is not there: ERR_IO, no rows, its name in the words.
    let (w, h) = (16u32, 16u32);
    let missing = dir.join("not there.png");
    let mut px = vec![0u8; 16 * 16 * 3];
    let err = png_decode_file(&missing, &mut px, 48, w, h, page, 0, 0, &cancel, &mut |_, _| false).unwrap_err();
    assert_eq!((err.0.code, err.1), (ERR_IO, 0));
    assert!(err.0.message.contains("not there.png"), "{}", err.0.message);

    // The size the caller asked for must still be the file's; a buffer too small is refused first.
    let file = make_png(40, 30, 4096);
    let path = dir.join("40x30.png");
    std::fs::write(&path, &file).unwrap();
    let mut px = vec![0u8; 41 * 30 * 3];
    let err = png_decode_file(&path, &mut px, 41 * 3, 41, 30, page, 0, 0, &cancel, &mut |_, _| false).unwrap_err();
    assert_eq!((err.0.code, err.1), (ERR_ARGS, 0));
    let mut small = vec![0u8; 40 * 30 * 3 - 1];
    let err = png_decode_file(&path, &mut small, 40 * 3, 40, 30, page, 0, 0, &cancel, &mut |_, _| false).unwrap_err();
    assert_eq!((err.0.code, err.1), (ERR_ARGS, 0));

    // Stopped by the flag before the call, and by the closure part-way, as the mapped call stops.
    cancel.store(1, Ordering::Relaxed);
    let mut px = vec![0u8; 40 * 30 * 3];
    assert_eq!(png_decode_file(&path, &mut px, 120, 40, 30, page, 0, 4, &cancel, &mut |_, _| false).unwrap_err().0.code, CANCELLED);
    cancel.store(0, Ordering::Relaxed);
    let err = png_decode_file(&path, &mut px, 120, 40, 30, page, 1, 4, &cancel, &mut |_, y1| y1 >= 8).unwrap_err();
    assert_eq!(err.0.code, CANCELLED);
    assert!((8..30).contains(&err.1), "{} rows", err.1);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// JPEG check
// ---------------------------------------------------------------------------

/// SOI .. SOS of a 16 x 16 grey baseline JPEG with DRI 2 and tiny tables:
/// DC "0" -> 0, "10" -> 1, "110" -> 9; AC "0" -> end of block.
fn jpeg_head() -> Vec<u8> {
    let mut h = vec![0xFF, 0xD8];
    let mut seg = |m: u8, p: &[u8]| {
        h.extend_from_slice(&[0xFF, m, ((p.len() + 2) >> 8) as u8, (p.len() + 2) as u8]);
        h.extend_from_slice(p);
    };
    let mut dht = vec![0x00, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 9];
    dht.extend_from_slice(&[0x10, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0x00, 0x01, 0xF0, 0x21]);
    seg(0xC4, &dht);
    seg(0xC0, &[8, 0, 16, 0, 16, 1, 1, 0x11, 0]);
    seg(0xDD, &[0, 2]);
    seg(0xDA, &[1, 1, 0x00, 0, 63, 0]);
    h
}

#[test]
fn api_jpeg_check_counts_bad_interval() {
    let head = jpeg_head();
    // Two flat blocks ("0 0" each) and one-bit padding: 0000_1111.
    let good = 0x0Fu8;
    // One flat block, then "111", which is no DC code: 00_111111.
    let short = 0x3Fu8;
    let joined = |intervals: &[u8]| {
        let mut out = Vec::new();
        for (i, b) in intervals.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(&[0xFF, 0xD0 + (i as u8 - 1) % 8]);
            }
            out.push(*b);
        }
        out
    };
    let data = joined(&[good, good, good]);
    assert_eq!(jpeg_check(&head, &data, 2, 6), Ok(0));
    assert_eq!(jpeg_check(&head, &joined(&[good, short, good]), 2, 6), Ok(1));
    assert_eq!(jpeg_check(&head, &joined(&[short, good, short]), 2, 6), Ok(2));
    // The same through the export.
    let mut bad = 99u32;
    let bytes = joined(&[good, short, good]);
    let code = unsafe { crate::jpeg::dfv_jpeg_check(head.as_ptr(), head.len(), bytes.as_ptr(), bytes.len(), 2, 6, &mut bad) };
    assert_eq!((code, bad), (OK, 1));
    // One interval of all the MCUs (no DRI): the data must stop before EOI.
    assert_eq!(jpeg_check(&head, &[good], 2, 2), Ok(0));
    assert_eq!(jpeg_check(&head, &[good, 0xFF, 0xD9], 2, 2), Ok(1));
    // Missing intervals count; a restart of 0 and a header that is no JPEG are errors.
    // (The interval that is there counts too: no restart marker follows it.)
    assert_eq!(jpeg_check(&head, &joined(&[good]), 2, 6), Ok(3));
    assert_eq!(jpeg_check(&head, &joined(&[good, good]), 2, 6), Ok(2));
    assert_eq!(jpeg_check(&head, &data, 0, 6).unwrap_err().code, ERR_ARGS);
    assert_eq!(jpeg_check(b"\xFF\xD8\xFF\xDA", &data, 2, 6).unwrap_err().code, ERR_DATA);
}

// ---------------------------------------------------------------------------
// Inflate
// ---------------------------------------------------------------------------

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| ((i * 7) ^ (i >> 9)) as u8).collect()
}

#[test]
fn api_inflate_zlib_caps_output() {
    let plain = pattern(300_000);
    let z = zl::zlib_compress(&plain);
    assert_eq!(inflate_zlib(&z, plain.len()).as_deref(), Ok(&plain[..]));
    assert_eq!(inflate_zlib(&z, 16 << 20).as_deref(), Ok(&plain[..]));
    let over = inflate_zlib(&z, plain.len() - 1).unwrap_err();
    assert_eq!(over.code, NO_ROOM);
    assert!(over.message.contains("299,999") || over.message.contains("299999"), "{}", over.message);

    // A stream that unpacks to a gigabyte is stopped at the cap, cheaply.
    let zeros = vec![0u8; 64 << 20];
    let bomb = zl::zlib_compress(&zeros);
    assert!(bomb.len() < 200_000);
    assert_eq!(inflate_zlib(&bomb, 1 << 20).unwrap_err().code, NO_ROOM);

    // Bytes after the stream are ignored; a cut stream, a bad header and a
    // stream whose checksum is wrong are damaged.
    let mut more = z.clone();
    more.extend_from_slice(b"trailing bytes");
    assert_eq!(inflate_zlib(&more, plain.len()).as_deref(), Ok(&plain[..]));
    assert_eq!(inflate_zlib(&z[..z.len() / 2], 1 << 24).unwrap_err().code, ERR_DATA);
    assert_eq!(inflate_zlib(&z[..z.len() - 2], 1 << 24).unwrap_err().code, ERR_DATA);
    assert_eq!(inflate_zlib(&[0x78, 0x9D, 1, 2, 3], 1 << 24).unwrap_err().code, ERR_DATA);
    let mut sum = z.clone();
    *sum.last_mut().unwrap() ^= 1;
    assert_eq!(inflate_zlib(&sum, 1 << 24).unwrap_err().code, ERR_DATA);
    assert_eq!(inflate_zlib(&[], 10).unwrap_err().code, ERR_DATA);
    // Empty content, and a cap of 0 for it.
    assert_eq!(inflate_zlib(&zl::zlib_compress(&[]), 0).as_deref(), Ok(&[][..]));
}

#[test]
fn api_inflate_raw_into_stops_where_it_should() {
    let plain = pattern(100_000);
    let z = zl::zlib_compress(&plain);
    let raw = &z[2..]; // the deflate data, the Adler-32 still after it
    let mut out = vec![0u8; plain.len()];
    assert_eq!(inflate_raw_into(raw, &mut out), Ok(plain.len()));
    assert!(out == plain);
    // Without the Adler-32 too.
    let mut out = vec![0u8; plain.len()];
    assert_eq!(inflate_raw_into(&raw[..raw.len() - 4], &mut out), Ok(plain.len()));
    assert!(out == plain);
    // A buffer smaller than the data: filled, no more.
    let mut out = vec![0u8; 1000];
    assert_eq!(inflate_raw_into(raw, &mut out), Ok(1000));
    assert!(out[..] == plain[..1000]);
    // A bigger one: what there is (the bytes past it are not promised to be left alone).
    let mut out = vec![0xAAu8; plain.len() + 50];
    assert_eq!(inflate_raw_into(raw, &mut out), Ok(plain.len()));
    assert!(out[..plain.len()] == plain[..]);
    // A cut stream: fewer bytes, all of them right.
    let mut out = vec![0u8; plain.len()];
    let n = inflate_raw_into(&raw[..raw.len() / 3], &mut out).expect("a cut stream is not an error here");
    assert!(n > 0 && n < plain.len(), "{n}");
    assert!(out[..n] == plain[..n]);
    // Not deflate (block type 3 does not exist).
    let mut out = vec![0u8; 100];
    assert_eq!(inflate_raw_into(&[0xFF; 16], &mut out).unwrap_err().code, ERR_DATA);
    assert_eq!(inflate_raw_into(&[], &mut out), Ok(0));
}

// ---------------------------------------------------------------------------
// The rest of the wrappers
// ---------------------------------------------------------------------------

#[test]
fn api_slabs_half_and_pool() {
    assert!(pool().current_num_threads() >= 1);
    assert!((1..=3).contains(&cpu_level()));

    // A slab file written by the parallel writer reads back through the API.
    let (w, h) = (200usize, 300usize);
    let px: Vec<u8> = (0..w * h * 3).map(|i| (i * 13 ^ i >> 7) as u8).collect();
    let path = std::env::temp_dir().join(format!("dfv_api_slabs_{}.png", std::process::id()));
    let cpath = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    let code = unsafe {
        crate::png::dfv_png_write(
            cpath.as_ptr(), px.as_ptr(), (w * 3) as isize, w as i32, h as i32,
            std::ptr::null(), 0, 0.0, 5, 0, 0, 128, 2, std::ptr::null(), None, std::ptr::null_mut(),
            std::ptr::null_mut(), std::ptr::null_mut(),
        )
    };
    assert_eq!(code, OK, "{}", last_error());
    let file = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    let Slabs::Found(info, slabs) = png_scan(&file) else { panic!("not found as a slab file") };
    assert_eq!((info.width, info.height, info.rows_per, slabs.len()), (w as u32, h as u32, 128, 3));
    let mut got = vec![0u8; w * h * 3];
    for (i, slab) in slabs.iter().enumerate() {
        let y0 = i * 128;
        let rows = 128.min(h - y0);
        png_read_slab(&file, *slab, i == 0, rows as u32, w as u32, &mut got[y0 * w * 3..], w * 3).unwrap();
    }
    assert!(got == px);
    png_release_scratch();
    assert!(matches!(png_scan(b"no png"), Slabs::NotOurs(_)));
    let mut tiny = vec![0u8; 10];
    assert_eq!(png_read_slab(&file, slabs[0], true, 128, w as u32, &mut tiny, w * 3).unwrap_err().code, ERR_ARGS);

    // half_rgb8 against the 2x2 mean, with an odd source size cropped.
    let (sw, sh) = (7usize, 5usize);
    let src: Vec<u8> = (0..sw * sh * 3).map(|i| (i * 37 % 251) as u8).collect();
    let (ow, oh) = (sw / 2, sh / 2);
    let mut dst = vec![0u8; ow * oh * 3];
    half_rgb8(&src, sw * 3, ow as u32, oh as u32, &mut dst, ow * 3).unwrap();
    for y in 0..oh {
        for x in 0..ow {
            for c in 0..3 {
                let at = |yy: usize, xx: usize| src[yy * sw * 3 + xx * 3 + c] as u32;
                let want = (at(2 * y, 2 * x) + at(2 * y, 2 * x + 1) + at(2 * y + 1, 2 * x) + at(2 * y + 1, 2 * x + 1) + 2) >> 2;
                assert_eq!(dst[(y * ow + x) * 3 + c] as u32, want);
            }
        }
    }
    assert_eq!(half_rgb8(&src[..10], sw * 3, ow as u32, oh as u32, &mut dst, ow * 3).unwrap_err().code, ERR_ARGS);
}

// ---------------------------------------------------------------------------
// Encoders and resamplers: each wrapper against its C export
// ---------------------------------------------------------------------------

/// `w` x `h` RGB pixels, `stride` bytes apart (padding bytes 0xEE): smooth
/// areas, edges and noise, with `noise` the share of noise (0..=256).
fn picture(w: usize, h: usize, stride: usize, noise: u32) -> Vec<u8> {
    let mut seed = 0x9E3779B97F4A7C15u64;
    let mut px = vec![0xEEu8; stride * (h - 1) + w * 3 + 7];
    for y in 0..h {
        for x in 0..w {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let n = (seed >> 32) as u32;
            for c in 0..3 {
                let smooth = ((x * (c + 1) * 255) / w.max(1) + (y * 128) / h.max(1)) as u32 & 0xFF;
                let edge = if (x / 9 + y / 7 + c) % 3 == 0 { 230 } else { 20 };
                let base = if (x + y) % 23 < 11 { smooth } else { edge };
                let r = (n >> (c * 8)) & 0xFF;
                px[y * stride + x * 3 + c] = ((base * (256 - noise) + r * noise) >> 8) as u8;
            }
        }
    }
    px
}

/// Quantisation tables: luma and chroma, every entry `q`.
fn flat_quant(q: u8) -> [u8; 128] {
    [q; 128]
}

/// The C export's counts for a strip.
#[allow(clippy::too_many_arguments)]
fn count_by_export(px: &[u8], stride: usize, w: u32, rows: u32, bands: u32, hs: u32, vs: u32, quant: &[u8; 128], restart: u32) -> [u64; 1024] {
    let mut freq = [0u64; 1024];
    let code = unsafe {
        crate::jpeg::dfv_jpeg_count(
            px.as_ptr(), stride as isize, w as i32, rows as i32, bands as i32, hs as i32, vs as i32,
            quant.as_ptr(), restart as i32, freq.as_mut_ptr(),
        )
    };
    assert_eq!(code, OK, "{}", last_error());
    freq
}

/// The four Huffman tables made from counts (through the C export).
fn tables_by_export(freq: &[u64; 1024], ensure: [i32; 4]) -> [u8; 4 * 272] {
    let mut all = [0u8; 4 * 272];
    for t in 0..4 {
        let mut used = 0i32;
        let code = unsafe {
            crate::jpeg::dfv_jpeg_optimal_table(freq[t * 256..].as_ptr(), ensure[t], all[t * 272..].as_mut_ptr(), &mut used)
        };
        assert_eq!(code, OK, "{}", last_error());
    }
    all
}

/// The C export's strip bytes, with `cap` bytes of room: (code, bytes).
#[allow(clippy::too_many_arguments)]
fn strip_by_export(
    px: &[u8], stride: usize, w: u32, rows: u32, bands: u32, hs: u32, vs: u32,
    quant: &[u8; 128], huff: &[u8; 4 * 272], restart: u32, marker: u32, cap: usize,
) -> (i32, Vec<u8>) {
    let mut out = vec![0u8; cap];
    let mut written = 0usize;
    let code = unsafe {
        crate::jpeg::dfv_jpeg_strip(
            px.as_ptr(), stride as isize, w as i32, rows as i32, bands as i32, hs as i32, vs as i32,
            quant.as_ptr(), huff.as_ptr(), restart as i32, marker as i32, out.as_mut_ptr(), cap, &mut written,
        )
    };
    out.truncate(written);
    (code, out)
}

#[test]
fn api_jpeg_count_table_and_strip_match_c_exports() {
    let go = AtomicI32::new(0);
    // (width, rows, bands, hs, vs, restart rows, first marker), odd sizes so
    // the strip has partial MCUs on the right and at the bottom.
    let cases = [(53u32, 37u32, 3u32, 1u32, 1u32, 1u32, 0u32), (53, 37, 3, 2, 1, 1, 5), (61, 33, 3, 2, 2, 2, 7), (40, 24, 1, 1, 1, 0, 0)];
    for &(w, rows, bands, hs, vs, restart, marker) in &cases {
        let stride = w as usize * 3 + 5;
        let px = picture(w as usize, rows as usize, stride, 40);
        let quant = {
            let mut q = [0u8; 128];
            for (i, v) in q.iter_mut().enumerate() {
                *v = 1 + (i % 64) as u8 / 3 + (i / 64) as u8 * 4;
            }
            q
        };
        // Counting: same counters, and added to what is there.
        let want = count_by_export(&px, stride, w, rows, bands, hs, vs, &quant, restart);
        let (mut freq, mut planes) = ([0u64; 1024], JpegPlanes::default());
        jpeg_count(&mut planes, &px, stride, w, rows, bands, hs, vs, &quant, restart, &mut freq, &go).unwrap();
        assert!(freq == want, "counts differ for {w}x{rows} {bands} bands {hs}x{vs}");
        jpeg_count(&mut planes, &px, stride, w, rows, bands, hs, vs, &quant, restart, &mut freq, &go).unwrap();
        assert!(freq.iter().zip(&want).all(|(a, b)| *a == 2 * *b));

        // Tables: same bytes and count for each `ensure`.
        for t in 0..4 {
            let part: &[u64; 256] = want[t * 256..(t + 1) * 256].try_into().unwrap();
            for ensure in 0..=2 {
                let mut table = [0u8; 272];
                let mut used = 0i32;
                let code = unsafe { crate::jpeg::dfv_jpeg_optimal_table(part.as_ptr(), ensure, table.as_mut_ptr(), &mut used) };
                assert_eq!(code, OK);
                let (got, got_used) = jpeg_optimal_table(part, ensure, &go).unwrap();
                assert!(got == table && got_used == used as usize, "table {t} ensure {ensure}");
            }
        }
        assert_eq!(jpeg_optimal_table(&[0; 256], 3, &go).unwrap_err().code, ERR_ARGS);

        // Strips: same bytes as the export with plenty of room.
        let huff = tables_by_export(&want, [0; 4]);
        let (code, bytes) = strip_by_export(&px, stride, w, rows, bands, hs, vs, &quant, &huff, restart, marker, 1 << 20);
        assert_eq!(code, OK, "{}", last_error());
        let mut out = vec![1, 2, 3]; // cleared by the call
        jpeg_strip(&px, stride, w, rows, bands, hs, vs, &quant, &huff, restart, marker, &mut out, &go).unwrap();
        assert!(!bytes.is_empty() && out == bytes, "strip bytes differ for {w}x{rows} {bands} bands {hs}x{vs}");
    }
}

#[test]
fn api_jpeg_strip_grows_on_no_room() {
    // Pure noise with every quantiser 1, coded with tables made for a flat
    // grey picture (every symbol has a code, but the ones noise needs are
    // long): the scan is bigger than the pixels + 64 KiB, the first room.
    let go = AtomicI32::new(0);
    let (w, rows) = (512u32, 128u32);
    let stride = w as usize * 3;
    let px = picture(w as usize, rows as usize, stride, 256);
    let quant = flat_quant(1);
    let flat = vec![128u8; px.len()];
    let freq = count_by_export(&flat, stride, w, rows, 3, 1, 1, &quant, 1);
    let huff = tables_by_export(&freq, [1, 2, 1, 2]);
    let first = w as usize * rows as usize * 3 + (64 << 10);
    let (code, want) = strip_by_export(&px, stride, w, rows, 3, 1, 1, &quant, &huff, 1, 0, 8 << 20);
    assert_eq!(code, OK);
    let (code, _) = strip_by_export(&px, stride, w, rows, 3, 1, 1, &quant, &huff, 1, 0, first);
    assert_eq!(code, NO_ROOM, "the test picture must not fit the first room");
    assert!(want.len() > first);
    let mut out = Vec::new();
    jpeg_strip(&px, stride, w, rows, 3, 1, 1, &quant, &huff, 1, 0, &mut out, &go).unwrap();
    assert!(out == want);
    // The grown Vec is used again as it is.
    let room = out.capacity();
    jpeg_strip(&px, stride, w, rows, 3, 1, 1, &quant, &huff, 1, 0, &mut out, &go).unwrap();
    assert!(out == want && out.capacity() == room);
}

#[test]
fn api_jpeg_errors_and_cancel() {
    let go = AtomicI32::new(0);
    let stop = AtomicI32::new(1);
    let (w, rows) = (48u32, 32u32);
    let stride = w as usize * 3;
    let px = picture(w as usize, rows as usize, stride, 128);
    let quant = flat_quant(2);

    // Tables counted on a flat grey picture lack codes this one needs: ERR_DATA, nothing kept.
    let flat = vec![128u8; px.len()];
    let huff = tables_by_export(&count_by_export(&flat, stride, w, rows, 3, 1, 1, &quant, 1), [0; 4]);
    let mut out = Vec::new();
    let e = jpeg_strip(&px, stride, w, rows, 3, 1, 1, &quant, &huff, 1, 0, &mut out, &go).unwrap_err();
    assert_eq!(e.code, ERR_DATA);
    assert!(e.message.contains("no code"), "{}", e.message);
    assert!(out.is_empty());

    // Sizes that do not fit the slice, and sampling the export refuses.
    let mut freq = [0u64; 1024];
    assert_eq!(jpeg_count(&mut JpegPlanes::default(), &px[..100], stride, w, rows, 3, 1, 1, &quant, 1, &mut freq, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(jpeg_count(&mut JpegPlanes::default(), &px, stride, w, rows, 3, 1, 2, &quant, 1, &mut freq, &go).unwrap_err().code, ERR_ARGS);
    assert!(freq.iter().all(|&f| f == 0));

    // A set flag stops each one before it starts.
    let freq0 = count_by_export(&px, stride, w, rows, 3, 1, 1, &quant, 1);
    let huff = tables_by_export(&freq0, [0; 4]);
    let mut freq = freq0;
    assert_eq!(jpeg_count(&mut JpegPlanes::default(), &px, stride, w, rows, 3, 1, 1, &quant, 1, &mut freq, &stop).unwrap_err().code, CANCELLED);
    assert!(freq == freq0);
    let part: &[u64; 256] = freq0[..256].try_into().unwrap();
    assert_eq!(jpeg_optimal_table(part, 0, &stop).unwrap_err().code, CANCELLED);
    let mut out = vec![9u8; 4];
    assert_eq!(jpeg_strip(&px, stride, w, rows, 3, 1, 1, &quant, &huff, 1, 0, &mut out, &stop).unwrap_err().code, CANCELLED);
    assert!(out.is_empty());
}

/// A PNG on every thread of the pool at once: none is left to help them, and none is waited
/// for. (An animation's frames are made so; with one CPU a single one hung: P6-W5b's review.)
#[test]
fn a_png_on_every_thread_of_the_pool() {
    let (w, h) = (300usize, 700usize);
    let px: Vec<u8> = (0..w * h * 3).map(|i| (i * 13 ^ i >> 7) as u8).collect();
    let made = || {
        let mut file = Vec::new();
        png_write(&mut file, &px, w * 3, w as u32, h as u32, None, 96.0, 5, 0, 5, 0, 2, &AtomicI32::new(0)).unwrap();
        file
    };
    pool_start_all();
    let want = made();
    let all = pool().broadcast(|_| made());
    assert!(all.len() == pool().current_num_threads() && all.iter().all(|file| *file == want));
}

/// dfv_png_write's file for these pixels and options.
#[allow(clippy::too_many_arguments)]
fn png_by_export(px: &[u8], pitch: usize, w: u32, h: u32, icc: Option<&[u8]>, ppi: f64, filter: i32, codec: i32, level: i32, rows_per: u32, threads: i32, tag: &str) -> Vec<u8> {
    let path = std::env::temp_dir().join(format!("dfv_api_pngw_{}_{tag}.png", std::process::id()));
    let cpath = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    let (ip, il) = icc.map_or((std::ptr::null(), 0), |p| (p.as_ptr(), p.len()));
    let mut bytes = 0u64;
    let code = unsafe {
        crate::png::dfv_png_write(
            cpath.as_ptr(), px.as_ptr(), pitch as isize, w as i32, h as i32, ip, il, ppi, filter, codec, level,
            rows_per as i32, threads, std::ptr::null(), None, std::ptr::null_mut(), &mut bytes, std::ptr::null_mut(),
        )
    };
    assert_eq!(code, OK, "{}", last_error());
    let file = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(file.len() as u64, bytes);
    file
}

#[test]
fn api_png_write_matches_c_export() {
    let go = AtomicI32::new(0);
    let (w, h) = (301u32, 517u32);
    let pitch = w as usize * 3 + 11;
    let px = picture(w as usize, h as usize, pitch, 30);
    let icc: Vec<u8> = (0..3000u32).map(|i| (i * 7 % 253) as u8).collect();
    // (icc, ppi, filter, codec, level, rows_per, threads): the export's own
    // settings first (5, auto, 5, the app's rule), then others.
    let cases: [(Option<&[u8]>, f64, i32, i32, i32, u32, i32); 7] = [
        (None, 300.0, 5, 0, 5, 0, 4),
        (Some(&icc), 72.0, 5, 0, 5, 0, 1),
        (None, 0.0, 5, 0, 5, 128, 3),
        (None, 101600.0, 5, 0, 5, 64, 8),
        (None, 1e300, 6, 1, 0, 100, 2),
        (Some(&icc), 0.01, 2, 2, -6, 200, 2),
        (None, f64::NAN, 0, 3, 9, 0, 1),
    ];
    for (i, &(icc, ppi, filter, codec, level, rows_per, threads)) in cases.iter().enumerate() {
        let want = png_by_export(&px, pitch, w, h, icc, ppi, filter, codec, level, rows_per, threads, &i.to_string());
        let mut got = Vec::new();
        let done = png_write(&mut got, &px, pitch, w, h, icc, ppi, filter, codec, level, rows_per, threads, &go).unwrap();
        assert!(got == want, "case {i}: the bytes differ");
        assert_eq!(done.bytes, got.len() as u64);
        // Some(empty) is no profile, as icc_len 0 is for the export.
        if icc.is_none() {
            let mut again = Vec::new();
            png_write(&mut again, &px, pitch, w, h, Some(&[]), ppi, filter, codec, level, rows_per, threads, &go).unwrap();
            assert!(again == want);
        }
    }
    // The export's settings give the same file whatever the thread count.
    let one = png_by_export(&px, pitch, w, h, None, 300.0, 5, 0, 5, 0, 1, "t1");
    let mut many = Vec::new();
    png_write(&mut many, &px, pitch, w, h, None, 300.0, 5, 0, 5, 0, 16, &go).unwrap();
    assert!(one == many);
}

/// A sink that sets the cancel flag at its first write.
struct StopAtFirstWrite<'a> {
    flag: &'a AtomicI32,
    got: Vec<u8>,
}

impl Write for StopAtFirstWrite<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.flag.store(1, Ordering::Relaxed);
        self.got.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A sink that fails.
struct Broken;

impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("disk on fire"))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn api_png_write_cancel_and_errors() {
    let (w, h) = (400u32, 1200u32);
    let pitch = w as usize * 3;
    let px = picture(w as usize, h as usize, pitch, 60);

    // Set before the start: nothing is written.
    let stop = AtomicI32::new(1);
    let mut got = Vec::new();
    let e = png_write(&mut got, &px, pitch, w, h, None, 300.0, 5, 0, 5, 64, 2, &stop).unwrap_err();
    assert_eq!((e.code, got.len()), (CANCELLED, 0));

    // Set during the write (at the first bytes): it stops, short of a whole file.
    let whole = {
        let mut v = Vec::new();
        png_write(&mut v, &px, pitch, w, h, None, 300.0, 5, 0, 5, 64, 2, &AtomicI32::new(0)).unwrap();
        v
    };
    let flag = AtomicI32::new(0);
    let mut sink = StopAtFirstWrite { flag: &flag, got: Vec::new() };
    let e = png_write(&mut sink, &px, pitch, w, h, None, 300.0, 5, 0, 5, 64, 2, &flag).unwrap_err();
    assert_eq!(e.code, CANCELLED);
    assert!(!sink.got.is_empty() && sink.got.len() < whole.len());

    // A sink that fails, and arguments the export refuses.
    let go = AtomicI32::new(0);
    let e = png_write(&mut Broken, &px, pitch, w, h, None, 300.0, 5, 0, 5, 0, 2, &go).unwrap_err();
    assert_eq!(e.code, ERR_IO);
    assert!(e.message.contains("disk on fire"), "{}", e.message);
    let mut v = Vec::new();
    assert_eq!(png_write(&mut v, &px, pitch, w, h, None, 300.0, 7, 0, 5, 0, 2, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(png_write(&mut v, &px, pitch, w, h, None, 300.0, 5, 4, 5, 0, 2, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(png_write(&mut v, &px, pitch, w, h, None, 300.0, 5, 0, -10, 0, 2, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(png_write(&mut v, &px[..1000], pitch, w, h, None, 300.0, 5, 0, 5, 0, 2, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(png_write(&mut v, &px, pitch, 0, h, None, 300.0, 5, 0, 5, 0, 2, &go).unwrap_err().code, ERR_ARGS);
    assert!(v.is_empty());
}

/// Transparency and 16 bits: the arguments are checked in samples, a crop of a
/// bigger picture is read in place, and stops and failures are as for RGB.
/// (What is in the files: png/tests.rs.)
#[test]
fn api_png_write_rich_checks_stops_and_fails() {
    let go = AtomicI32::new(0);
    let (w, h, pitch) = (201u32, 700u32, 270 * 3);
    let eight = picture(270, h as usize, pitch, 60);
    let sixteen: Vec<u16> = eight.iter().map(|&v| v as u16 * 251).collect();
    let write = |sink: &mut dyn Write, src: PngPixels, pitch: usize, w: u32, threads: i32, cancel: &AtomicI32| {
        png_write_rich(sink, src, pitch, w, h, None, 300.0, 5, 0, 5, 64, threads, cancel)
    };
    for (src, channels) in [(PngPixels::Rgba8(&eight), 4), (PngPixels::Rgb16(&sixteen), 3), (PngPixels::Rgba16(&sixteen), 4)] {
        let mut whole = Vec::new();
        let done = write(&mut whole, src, pitch, w, 4, &go).unwrap();
        assert_eq!(done.bytes, whole.len() as u64);
        // Packed rows give the same file.
        let tight = |n: usize| -> Vec<usize> { (0..n).flat_map(|y| (0..w as usize * channels).map(move |x| y * pitch + x)).collect() };
        let at = tight(h as usize);
        let (e, s): (Vec<u8>, Vec<u16>) = (at.iter().map(|&i| eight[i]).collect(), at.iter().map(|&i| sixteen[i]).collect());
        let packed = match src {
            PngPixels::Rgba8(_) => PngPixels::Rgba8(&e),
            PngPixels::Rgb16(_) => PngPixels::Rgb16(&s),
            PngPixels::Rgba16(_) => PngPixels::Rgba16(&s),
        };
        let mut again = Vec::new();
        write(&mut again, packed, w as usize * channels, w, 1, &go).unwrap();
        assert!(again == whole);

        let mut none = Vec::new();
        assert_eq!(write(&mut none, src, pitch, w, 2, &AtomicI32::new(1)).unwrap_err().code, CANCELLED);
        assert_eq!(write(&mut none, src, pitch + 1, w, 2, &go).unwrap_err().code, ERR_ARGS); // too few samples
        assert_eq!(write(&mut none, src, w as usize * channels - 1, w, 2, &go).unwrap_err().code, ERR_ARGS);
        assert_eq!(write(&mut none, src, usize::MAX / 2 + 1, w, 2, &go).unwrap_err().code, ERR_ARGS);
        assert_eq!(write(&mut none, src, pitch, 0, 2, &go).unwrap_err().code, ERR_ARGS);
        assert!(none.is_empty());
        let flag = AtomicI32::new(0);
        let mut sink = StopAtFirstWrite { flag: &flag, got: Vec::new() };
        assert_eq!(write(&mut sink, src, pitch, w, 2, &flag).unwrap_err().code, CANCELLED);
        assert!(!sink.got.is_empty() && sink.got.len() < whole.len());
        let e = write(&mut Broken, src, pitch, w, 2, &go).unwrap_err();
        assert_eq!(e.code, ERR_IO);
        assert!(e.message.contains("disk on fire"), "{}", e.message);
    }
}

#[test]
fn api_resize_and_affine_match_c_exports() {
    let go = AtomicI32::new(0);
    // A crop of a bigger frame, as the export passes it: pointer at (x, y),
    // the frame's stride.
    let (fw, fh) = (211usize, 157usize);
    let stride = fw * 3 + 9;
    let frame = picture(fw, fh, stride, 50);
    let (x, y, vw, vh) = (13usize, 21usize, 170u32, 120u32);
    let view = &frame[y * stride + x * 3..];

    for &(crop, dw, dh, filter, flags, threads) in &[
        ([0.0, 0.0, 170.0, 120.0], 97u32, 61u32, 0, 1u32, 4),
        ([0.0, 0.0, 170.0, 120.0], 97, 120, 0, 0, 1),
        ([3.25, 7.5, 150.5, 99.75], 64, 43, 2, 0, 3),
        ([10.0, 10.0, 40.0, 30.0], 120, 90, 1, 1, 8),
    ] {
        let dstride = dw as usize * 3 + 4;
        let mut want = vec![0x55u8; dstride * dh as usize];
        let code = unsafe {
            crate::resize::dfv_resize_rgb8(
                view.as_ptr(), stride as isize, vw as i32, vh as i32, crop[0], crop[1], crop[2], crop[3],
                want.as_mut_ptr(), dstride as isize, dw as i32, dh as i32, filter, flags, threads, 0, 0,
                std::ptr::null(), None, std::ptr::null_mut(),
            )
        };
        assert_eq!(code, OK, "{}", last_error());
        let mut got = vec![0x55u8; dstride * dh as usize];
        resize_rgb8(view, stride, vw, vh, crop, &mut got, dstride, dw, dh, filter, flags, threads, &go).unwrap();
        assert!(got == want, "resize {crop:?} to {dw}x{dh} differs");
    }

    // A turn as native_turned builds it, and an upscale with flag 0 and 2.
    let t = 17.5f64.to_radians();
    let (ow, oh) = (140u32, 110u32);
    let (a, b) = (t.cos() / 0.8, t.sin() / 0.8);
    let (ox, oy) = (ow as f64 / 2.0 - 0.5, oh as f64 / 2.0 - 0.5);
    let (mx, my) = (85.0 - 0.5, 60.0 - 0.5);
    let turn = [a, -b, mx - a * ox + b * oy, b, a, my - b * ox - a * oy];
    let (sx, sy) = (170.0 / 200.0, 120.0 / 150.0);
    let up = [sx, 0.0, (sx - 1.0) / 2.0, 0.0, sy, (sy - 1.0) / 2.0];
    for &(m, dw, dh, flags, threads) in &[(turn, ow, oh, 0u32, 4), (turn, ow, oh, 2, 1), (up, 200, 150, 0, 3)] {
        let dstride = dw as usize * 3;
        let mut want = vec![0u8; dstride * dh as usize];
        let code = unsafe {
            crate::affine::dfv_affine_rgb8(
                view.as_ptr(), stride as isize, vw as i32, vh as i32, want.as_mut_ptr(), dstride as isize,
                dw as i32, dh as i32, m.as_ptr(), flags, threads, std::ptr::null(), None, std::ptr::null_mut(),
            )
        };
        assert_eq!(code, OK, "{}", last_error());
        let mut got = vec![0u8; dstride * dh as usize];
        affine_rgb8(view, stride, vw, vh, &mut got, dstride, dw, dh, &m, flags, threads, &go).unwrap();
        assert!(got == want, "affine {m:?} differs");
    }
}

#[test]
fn api_resize_and_affine_cancel_and_errors() {
    let go = AtomicI32::new(0);
    let stop = AtomicI32::new(1);
    let (w, h) = (300u32, 200u32);
    let src = picture(w as usize, h as usize, w as usize * 3, 20);
    let (dw, dh) = (150u32, 100u32);
    let mut dst = vec![0x77u8; dw as usize * dh as usize * 3];
    let whole = [0.0, 0.0, w as f64, h as f64];

    let e = resize_rgb8(&src, w as usize * 3, w, h, whole, &mut dst, dw as usize * 3, dw, dh, 0, 0, 4, &stop).unwrap_err();
    assert_eq!(e.code, CANCELLED);
    let m = [2.0, 0.0, 0.5, 0.0, 2.0, 0.5];
    let e = affine_rgb8(&src, w as usize * 3, w, h, &mut dst, dw as usize * 3, dw, dh, &m, 0, 4, &stop).unwrap_err();
    assert_eq!(e.code, CANCELLED);

    // Buffers too small, a box outside the source, an unknown filter or flag.
    let ds = dw as usize * 3;
    assert_eq!(resize_rgb8(&src[..500], w as usize * 3, w, h, whole, &mut dst, ds, dw, dh, 0, 0, 4, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(resize_rgb8(&src, w as usize * 3, w, h, whole, &mut dst[..500], ds, dw, dh, 0, 0, 4, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(resize_rgb8(&src, w as usize * 3, w, h, [0.0, 0.0, 400.0, 10.0], &mut dst, ds, dw, dh, 0, 0, 4, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(resize_rgb8(&src, w as usize * 3, w, h, whole, &mut dst, ds, dw, dh, 9, 0, 4, &go).unwrap_err().code, ERR_ARGS);
    assert_eq!(affine_rgb8(&src, w as usize * 3, w, h, &mut dst, ds, dw, dh, &m, 4, 4, &go).unwrap_err().code, ERR_ARGS);
    let far = [f64::NAN, 0.0, 0.0, 0.0, 1.0, 0.0];
    assert_eq!(affine_rgb8(&src, w as usize * 3, w, h, &mut dst, ds, dw, dh, &far, 0, 4, &go).unwrap_err().code, ERR_ARGS);

    // The output may not overlap the source.
    let mut one = picture(w as usize, h as usize, w as usize * 3, 20);
    let (a, b) = one.split_at_mut(ds * dh as usize);
    // Disjoint halves work; the same buffer cannot be passed twice in safe Rust,
    // so only the check's arithmetic is tested here.
    assert!(!overlap(a, b));
    assert!(overlap(&src[10..20], &src[15..30]));
    assert!(!overlap(&src[10..20], &src[20..30]));
}

/// What the app's writer wrote comes back slab by slab and by the ordinary
/// road, upright or turned; damage, a stop, too little room and the wrong
/// size are errors.
#[test]
fn api_png_rich_reads_back_what_was_written() {
    let go = AtomicI32::new(0);
    let (w, h, rows) = (301usize, 200usize, 64usize);
    let sixteen: Vec<u16> = (0..w * h * 4).map(|i| (i as u16).wrapping_mul(40_503) ^ (i as u16 >> 7)).collect();
    let eight: Vec<u8> = sixteen.iter().map(|v| (v >> 5) as u8).collect();
    for (alpha, wide) in [(true, false), (false, true), (true, true)] {
        let more = PngMore { alpha, sixteen: wide };
        let c = 3 + alpha as usize;
        let n = w * h * c;
        let mut file = Vec::new();
        let src = match (alpha, wide) {
            (_, false) => PngPixels::Rgba8(&eight),
            (false, _) => PngPixels::Rgb16(&sixteen[..n]),
            _ => PngPixels::Rgba16(&sixteen),
        };
        png_write_rich(&mut file, src, w * c, w as u32, h as u32, None, 300.0, 5, 0, 5, rows as u32, 4, &go).unwrap();
        assert_eq!(png_more(&file).unwrap(), Some(more));
        // The slabs, found by hand: every IDAT but the last.
        let mut slabs = Vec::new();
        let mut at = 8;
        while at < file.len() {
            let len = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
            if &file[at + 4..at + 8] == b"IDAT" {
                slabs.push(((at + 8) as u64, len as u64));
            }
            at += len + 12;
        }
        slabs.pop();
        assert_eq!(slabs.len(), h.div_ceil(rows));
        let read = |file: &[u8], i: usize, room: usize, more: PngMore, cancel: &AtomicI32| {
            let y = i * rows;
            let rows = rows.min(h - y);
            let (mut a, mut b) = (vec![0u8; room], vec![0u16; room]);
            let out = if wide { PngInto::U16(&mut b) } else { PngInto::U8(&mut a) };
            png_read_slab_rich(file, slabs[i], i == 0, rows as u32, w as u32, more, out, cancel)?;
            let part = y * w * c..(y + rows) * w * c;
            assert!(if wide { b[..part.len()] == sixteen[part] } else { a[..part.len()] == eight[part] }, "slab {i}");
            Ok::<_, CoreError>(())
        };
        for i in 0..slabs.len() {
            read(&file, i, rows * w * c, more, &go).unwrap();
        }
        let code = |r: Result<(), CoreError>| r.unwrap_err().code;
        assert_eq!(code(read(&file, 0, rows * w * c - 1, more, &go)), ERR_ARGS);
        assert_eq!(code(read(&file, 0, rows * w * c, PngMore { sixteen: !wide, ..more }, &go)), ERR_ARGS);
        assert_eq!(code(read(&file, 0, rows * w * c, more, &AtomicI32::new(1))), CANCELLED);
        // The second slab passed for the first (its header is missing), and one changed byte.
        let mut bad = file.clone();
        bad[slabs[1].0 as usize + 100] ^= 4;
        assert_eq!(code(read(&bad, 1, rows * w * c, more, &go)), ERR_DATA);
        // The ordinary road, from memory, turned by half a turn.
        let (mut a, mut b) = (vec![0u8; n], vec![0u16; n]);
        for (at, threads) in [((0, 1, w as isize), 1), ((w * h - 1, -1, -(w as isize)), 4)] {
            let out = if wide { PngInto::U16(&mut b) } else { PngInto::U8(&mut a) };
            assert_eq!(png_decode_rich(None, &file, out, at, w as u32, h as u32, more, threads, &go), Ok(true));
            let there = |i: usize| if at.0 == 0 { i } else { (w * h - 1 - i / c) * c + i % c };
            assert!((0..n).all(|i| if wide { b[there(i)] == sixteen[i] } else { a[there(i)] == eight[i] }));
        }
        // Out of its room, by one pixel or by a wrong step.
        for at in [(1, 1, w as isize), (0, 1, w as isize + 1), (0, -1, w as isize), (w * h, -1, -(w as isize))] {
            let out = if wide { PngInto::U16(&mut b) } else { PngInto::U8(&mut a) };
            assert_eq!(png_decode_rich(None, &file, out, at, w as u32, h as u32, more, 1, &go).unwrap_err().code, ERR_ARGS);
        }
    }
}
