//! The general decoder against the definition: PNGs of every kind are made
//! here from known samples, and what comes back must be those samples turned
//! to RGB by the book, on one thread and on many, at every CPU level.
//! Damage gives an error or a warning and a truthful row count, never a crash.

use super::*;
use crate::png::zl;
use crate::ERR_ARGS;
use std::sync::atomic::AtomicI32;

// ---------------------------------------------------------------------------
// Making PNGs
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 24) as u32
    }
    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

#[derive(Clone)]
struct Spec {
    w: usize,
    h: usize,
    ct: u8,
    bd: u8,
    interlace: bool,
    /// 0..=4: that filter on every row; 5: a different one each row.
    filter: u8,
    /// zlib level, strategy and memory level (1 makes blocks of 128 symbols).
    deflate: (i32, i32, i32),
    /// Bytes of compressed data in one IDAT chunk.
    idat: usize,
    palette: Vec<u8>,
    trns: Option<Vec<u8>>,
    /// Chunks to put before the pixel data, as (name, payload).
    extra: Vec<([u8; 4], Vec<u8>)>,
}

impl Spec {
    fn new(w: usize, h: usize, ct: u8, bd: u8) -> Spec {
        Spec { w, h, ct, bd, interlace: false, filter: 5, deflate: (6, 0, 8), idat: 8192, palette: Vec::new(), trns: None, extra: Vec::new() }
    }
    fn channels(&self) -> usize {
        [1, 0, 3, 1, 2, 0, 4][self.ct as usize]
    }
    /// Bytes one pixel takes in `samples`: whole bytes, or one byte holding the value.
    fn spp(&self) -> usize {
        self.channels() * if self.bd == 16 { 2 } else { 1 }
    }
}

/// Samples for a picture: noise, flat areas, ramps and repeats, so that every
/// filter and every kind of deflate block has something to do. Alpha comes
/// out fully clear, fully opaque and in between.
fn samples(s: &Spec, seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let spp = s.spp();
    let max = if s.bd < 8 { (1u32 << s.bd) - 1 } else { 255 };
    let mut out = vec![0u8; s.w * s.h * spp];
    for y in 0..s.h {
        for x in 0..s.w {
            let zone = (x * 4 / s.w + y * 4 / s.h + seed as usize) % 4;
            for c in 0..spp {
                let v = match zone {
                    0 => rng.next(),
                    1 => 200 + c as u32 * 17,
                    2 => (x * 3 + y + c * 60) as u32,
                    _ => ((x % 5) * 50 + (y % 3) * 20) as u32 + rng.next() % 2,
                };
                out[(y * s.w + x) * spp + c] = (v & max) as u8;
            }
            // alpha, where there is one: mostly the extremes
            if s.ct == 4 || s.ct == 6 {
                let a = match rng.below(4) {
                    0 => 0,
                    1 => 255,
                    _ => rng.next() as u8,
                };
                let at = (y * s.w + x) * spp + spp - if s.bd == 16 { 2 } else { 1 };
                out[at] = a;
            }
        }
    }
    out
}

/// The rows of the sub-image that starts at (xs, ys) and takes every dx-th
/// column and dy-th row, packed as PNG packs them.
fn pack(s: &Spec, px: &[u8], xs: usize, dx: usize, ys: usize, dy: usize) -> Vec<Vec<u8>> {
    let spp = s.spp();
    let mut rows = Vec::new();
    let mut y = ys;
    while y < s.h {
        let cols: Vec<usize> = (xs..s.w).step_by(dx).collect();
        if cols.is_empty() {
            break;
        }
        let mut row = Vec::new();
        if s.bd >= 8 {
            for &x in &cols {
                row.extend_from_slice(&px[(y * s.w + x) * spp..(y * s.w + x + 1) * spp]);
            }
        } else {
            let bits = s.bd as usize;
            row.resize((cols.len() * bits).div_ceil(8), 0);
            for (i, &x) in cols.iter().enumerate() {
                let bit = i * bits;
                row[bit >> 3] |= px[y * s.w + x] << (8 - bits - (bit & 7));
            }
        }
        rows.push(row);
        y += dy;
    }
    rows
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (a as i32, b as i32, c as i32);
    let p = ia + ib - ic;
    let (pa, pb, pc) = ((p - ia).abs(), (p - ib).abs(), (p - ic).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Filter the rows of one (sub-)image and append them to the stream.
fn filter_rows(s: &Spec, rows: &[Vec<u8>], rng: &mut Rng, stream: &mut Vec<u8>) {
    let bpp = (s.channels() * s.bd as usize).div_ceil(8);
    let mut prev = vec![0u8; rows.first().map_or(0, |r| r.len())];
    for row in rows {
        let ft = if s.filter == 5 { rng.below(5) as u8 } else { s.filter };
        stream.push(ft);
        for i in 0..row.len() {
            let a = if i >= bpp { row[i - bpp] } else { 0 };
            let b = prev[i];
            let c = if i >= bpp { prev[i - bpp] } else { 0 };
            let pred = match ft {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((a as u16 + b as u16) / 2) as u8,
                _ => paeth(a, b, c),
            };
            stream.push(row[i].wrapping_sub(pred));
        }
        prev.clone_from(row);
    }
}

fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    out.extend_from_slice(&zl::crc32(zl::crc32(0, name), data).to_be_bytes());
}

const A7: [(usize, usize, usize, usize); 7] = [(0, 8, 0, 8), (4, 8, 0, 8), (0, 4, 4, 8), (2, 4, 0, 4), (0, 2, 2, 4), (1, 2, 0, 2), (0, 1, 1, 2)];

fn make_png(s: &Spec, px: &[u8], seed: u64) -> Vec<u8> {
    let mut rng = Rng(seed | 1);
    let mut stream = Vec::new();
    if s.interlace {
        for (xs, dx, ys, dy) in A7 {
            filter_rows(s, &pack(s, px, xs, dx, ys, dy), &mut rng, &mut stream);
        }
    } else {
        filter_rows(s, &pack(s, px, 0, 1, 0, 1), &mut rng, &mut stream);
    }
    let mut z = vec![0x78, 0x9C];
    zl::Deflater::new(s.deflate.0, s.deflate.1, s.deflate.2).run(&stream, true, &mut z, None);
    z.extend_from_slice(&zl::adler32(&stream).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(s.w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(s.h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[s.bd, s.ct, 0, 0, s.interlace as u8]);
    chunk(&mut out, b"IHDR", &ihdr);
    for (name, data) in &s.extra {
        chunk(&mut out, name, data);
    }
    if !s.palette.is_empty() {
        chunk(&mut out, b"PLTE", &s.palette);
    }
    if let Some(t) = &s.trns {
        chunk(&mut out, b"tRNS", t);
    }
    for part in z.chunks(s.idat.max(1)) {
        chunk(&mut out, b"IDAT", part);
    }
    chunk(&mut out, b"IEND", &[]);
    out
}

/// By the book: the samples as 8-bit RGB over the page colour.
fn expected(s: &Spec, px: &[u8], page: [u8; 3]) -> Vec<u8> {
    let over = |c: u8, a: u8, p: u8| ((c as u32 * a as u32 + p as u32 * (255 - a as u32) + 127) / 255) as u8;
    let spp = s.spp();
    let wide = s.bd == 16;
    let step = if wide { 2 } else { 1 };
    let mut out = Vec::with_capacity(s.w * s.h * 3);
    for p in px.chunks_exact(spp) {
        let rgb = match s.ct {
            0 => {
                let key = s.trns.as_ref().map(|t| if wide { (t[0], t[1]) } else { (0, t[1]) });
                let me = if wide { (p[0], p[1]) } else { (0, p[0]) };
                if key == Some(me) {
                    page
                } else {
                    let g = if s.bd < 8 { (p[0] as u32 * 255 / ((1 << s.bd) - 1)) as u8 } else { p[0] };
                    [g, g, g]
                }
            }
            2 => {
                let hit = s.trns.as_ref().is_some_and(|t| {
                    if wide {
                        t[..6] == p[..6]
                    } else {
                        [t[1], t[3], t[5]] == p[..3]
                    }
                });
                if hit {
                    page
                } else {
                    [p[0], p[step], p[2 * step]]
                }
            }
            3 => {
                let i = p[0] as usize;
                let c = if i * 3 + 2 < s.palette.len() { [s.palette[i * 3], s.palette[i * 3 + 1], s.palette[i * 3 + 2]] } else { [0, 0, 0] };
                let a = s.trns.as_ref().and_then(|t| t.get(i).copied()).unwrap_or(255);
                [over(c[0], a, page[0]), over(c[1], a, page[1]), over(c[2], a, page[2])]
            }
            4 => {
                let (g, a) = (p[0], p[step]);
                [over(g, a, page[0]), over(g, a, page[1]), over(g, a, page[2])]
            }
            _ => {
                let a = p[3 * step];
                [over(p[0], a, page[0]), over(p[step], a, page[1]), over(p[2 * step], a, page[2])]
            }
        };
        out.extend_from_slice(&rgb);
    }
    out
}

/// A spec with the palette and transparency its colour type takes.
fn spec(w: usize, h: usize, ct: u8, bd: u8, trns: bool, seed: u64) -> Spec {
    let mut s = Spec::new(w, h, ct, bd);
    let mut rng = Rng(seed * 77 + 5);
    if ct == 3 {
        s.palette = (0..3 << bd).map(|_| rng.next() as u8).collect();
    }
    if trns {
        s.trns = match ct {
            0 if bd == 16 => Some(vec![200, 217]), // zone 1 holds this value
            0 => Some(vec![0, (200u32 & ((1 << bd) - 1)) as u8]),
            2 if bd == 16 => Some(vec![200, 217, 234, 251, 12, 29]),
            2 => Some(vec![0, 200, 0, 217, 0, 234]),
            3 => Some((0..(1usize << bd).min(5)).map(|i| [0u8, 255, 100, 1, 254][i]).collect()),
            _ => None,
        };
    }
    s
}

const FORMATS: [(u8, u8); 15] =
    [(0, 1), (0, 2), (0, 4), (0, 8), (0, 16), (2, 8), (2, 16), (3, 1), (3, 2), (3, 4), (3, 8), (4, 8), (4, 16), (6, 8), (6, 16)];

// ---------------------------------------------------------------------------
// Decoding them
// ---------------------------------------------------------------------------

/// Knobs that send even a tiny file down the many-thread path, in small pieces.
fn tiny_pieces() -> Knobs {
    Knobs { seg: 256, unit_out: 2048, cap: 8192, chunk: 1024, par_min: 1, serial_seg: 128, no_crc: false }
}

struct Run {
    code: Result<bool, i32>,
    rows: u32,
    px: Vec<u8>,
    pitch: usize,
}

/// Decode through the inner function, with the level and sizes given.
fn run(file: &[u8], w: usize, h: usize, page: [u8; 3], level: cpu::Level, threads: i32, knobs: Knobs, pad: usize) -> Run {
    let pitch = w * 3 + pad;
    let mut px = vec![0xC3u8; pitch * h];
    let job = Job {
        out: px.as_mut_ptr(),
        stride: pitch as isize,
        width: w,
        height: h,
        page,
        threads,
        band_rows: 0,
        watch: unsafe { Watch::new(std::ptr::null(), None, std::ptr::null_mut()) },
        level,
        knobs,
    };
    let mut rows = 0u32;
    let code = unsafe { decode(&Source::Mem(file.as_ptr(), file.len()), &job, &mut rows) }.map_err(|f| guard(|| Err(f)));
    Run { code, rows, px, pitch }
}

/// The rows of a decode without the junk between them.
fn tight(r: &Run, w: usize, rows: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(rows * w * 3);
    for y in 0..rows {
        out.extend_from_slice(&r.px[y * r.pitch..y * r.pitch + w * 3]);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn export(file: &[u8], w: i32, h: i32, pitch: usize, page: u32, threads: i32, band_rows: i32, cancel: *const i32, band: Option<Band>, user: *mut c_void) -> (i32, u32, Vec<u8>) {
    let mut px = vec![0xC3u8; pitch * h.max(1) as usize];
    let mut rows = 77u32;
    let code = unsafe {
        dfv_png_decode_mem(file.as_ptr(), file.len(), px.as_mut_ptr(), pitch as isize, w, h, page, threads, band_rows, cancel, band, user, &mut rows)
    };
    (code, rows, px)
}

#[test]
fn every_format_decodes_to_the_definition() {
    let levels = cpu::available();
    let mut n = 0u64;
    for (ct, bd) in FORMATS {
        for (w, h) in [(1usize, 1usize), (3, 2), (8, 8), (33, 17), (70, 41)] {
            for interlace in [false, true] {
                for trns in [false, true] {
                    if trns && (ct == 4 || ct == 6) {
                        continue;
                    }
                    n += 1;
                    let mut s = spec(w, h, ct, bd, trns, n);
                    s.interlace = interlace;
                    s.filter = (n % 6) as u8;
                    s.deflate = [(6, 0, 8), (1, 0, 1), (9, 0, 1), (0, 0, 8), (6, 4, 8), (6, 2, 1), (3, 3, 8)][(n % 7) as usize];
                    s.idat = [1usize, 7, 100, 8192][(n % 4) as usize];
                    let px = samples(&s, n);
                    let file = make_png(&s, &px, n);
                    let what = format!("type {ct} depth {bd}, {w} x {h}, interlace {interlace}, tRNS {trns}");
                    for page in [[255u8, 255, 255], [0, 0, 0], [10, 200, 90]] {
                        let want = expected(&s, &px, page);
                        for &level in &levels {
                            for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces())] {
                                let r = run(&file, w, h, page, level, threads, knobs, 5);
                                assert!(r.code == Ok(true), "{what}: {:?} at {level:?}, {threads} threads", r.code);
                                assert_eq!(r.rows as usize, h, "{what}");
                                assert!(tight(&r, w, h) == want, "{what}: wrong pixels at {level:?}, {threads} threads, page {page:?}");
                                // nothing between the rows was touched
                                assert!((0..h).all(|y| r.px[y * r.pitch + w * 3..(y + 1) * r.pitch].iter().all(|&b| b == 0xC3)), "{what}");
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Wide rows (the vector code's main loops, and the Paeth row pairs), each
/// format, every filter, at every level.
#[test]
fn wide_rows_decode_to_the_definition() {
    let levels = cpu::available();
    for (n, (ct, bd)) in FORMATS.into_iter().enumerate() {
        for filter in 0..=5u8 {
            let mut s = spec(301, 23, ct, bd, n % 2 == 1 && ct < 4, n as u64 + 100);
            s.filter = filter;
            let px = samples(&s, n as u64 + filter as u64);
            let file = make_png(&s, &px, n as u64);
            for page in [[255u8, 255, 255], [7, 77, 177]] {
                let want = expected(&s, &px, page);
                for &level in &levels {
                    let r = run(&file, s.w, s.h, page, level, 1, Knobs::default(), 0);
                    assert!(r.code == Ok(true) && r.px == want, "type {ct} depth {bd} filter {filter} at {level:?}");
                }
            }
        }
    }
}

/// A stream long enough to be cut into many pieces, of every kind of block:
/// the pieces the pool's workers inflate ahead are really used, whatever the
/// sizes, and the picture is the same as on one thread.
#[test]
fn a_long_stream_is_inflated_in_pieces() {
    if pool().current_num_threads() < 4 {
        return; // this PC decodes on the calling thread alone
    }
    let mut used = 0u64;
    for (n, deflate) in [(6, 0, 8), (1, 0, 1), (9, 0, 8), (0, 0, 8), (6, 4, 8), (6, 2, 8), (6, 3, 1)].into_iter().enumerate() {
        for interlace in [false, true] {
            let mut s = spec(640, 480, [2u8, 6, 0, 3][n % 4], 8, false, n as u64);
            s.deflate = deflate;
            s.interlace = interlace;
            s.idat = [8192usize, 100_000, 333][n % 3];
            let px = samples(&s, n as u64 + 9);
            let file = make_png(&s, &px, n as u64);
            let want = expected(&s, &px, [255, 255, 255]);
            for (seg, unit_out, cap, chunk) in [(4096usize, 16384usize, 65536usize, 8192usize), (1024, 4096, 4096, 512), (32768, 1 << 20, 1 << 22, 1 << 18), (700, 2000, 100_000, 100)] {
                for threads in [2, 5, 0] {
                    let knobs = Knobs { seg, unit_out, cap, chunk, par_min: 1, serial_seg: 0, no_crc: false };
                    let r = run(&file, s.w, s.h, [255, 255, 255], cpu::detected(), threads, knobs, 0);
                    assert!(r.code == Ok(true), "{deflate:?} seg {seg}: {:?}", r.code);
                    assert!(r.px == want, "{deflate:?} interlace {interlace} seg {seg} threads {threads}: wrong pixels");
                    used += LAST_UNITS.with(|u| u.get());
                }
            }
        }
    }
    assert!(used > 500, "the workers contributed only {used} pieces");
}

/// Through the exported function with nothing tuned: a picture big enough
/// for the many-thread path by itself, from memory and from a file.
#[test]
fn the_exports_decode_from_memory_and_from_a_file() {
    let mut s = spec(1500, 1000, 2, 8, false, 3);
    s.extra.push((*b"pHYs", [2945u32.to_be_bytes(), 2945u32.to_be_bytes()].concat().into_iter().chain([1]).collect()));
    let px = samples(&s, 4);
    let file = make_png(&s, &px, 4);
    let want = expected(&s, &px, [1, 2, 3]);
    for threads in [0, 1, 3] {
        let (code, rows, got) = export(&file, 1500, 1000, 4500, 0x010203, threads, 128, std::ptr::null(), None, std::ptr::null_mut());
        assert_eq!((code, rows), (OK, 1000));
        assert!(got == want, "{threads} threads");
        if threads != 1 && pool().current_num_threads() >= 4 {
            assert!(dfv_png_decode_units() > 0, "{threads} threads: nothing was inflated ahead");
        } else if threads == 1 {
            assert_eq!(dfv_png_decode_units(), 0);
        }
    }
    let path = std::env::temp_dir().join(format!("dfv_core_read_test_{}.png", std::process::id()));
    std::fs::write(&path, &file).unwrap();
    let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    let mut got = vec![0u8; 4500 * 1000];
    let mut rows = 0u32;
    let mut info = PngProbe::default();
    let (code, probed) = unsafe {
        (
            dfv_png_decode(name.as_ptr(), got.as_mut_ptr(), 4500, 1500, 1000, 0x010203, 0, 0, std::ptr::null(), None, std::ptr::null_mut(), &mut rows),
            dfv_png_probe(name.as_ptr(), &mut info),
        )
    };
    let _ = std::fs::remove_file(&path);
    assert_eq!((code, rows, probed), (OK, 1000, OK));
    assert!(got == want);
    assert_eq!((info.width, info.height, info.bit_depth, info.color_type), (1500, 1000, 8, 2));
    assert_eq!((info.has_phys, info.phys_x, info.phys_y, info.phys_unit), (1, 2945, 2945, 1));
    // a file that is not there
    let missing = std::ffi::CString::new("Z:/no/such/dir/x.png").unwrap();
    let code = unsafe { dfv_png_decode(missing.as_ptr(), got.as_mut_ptr(), 4500, 1500, 1000, 0, 0, 0, std::ptr::null(), None, std::ptr::null_mut(), &mut rows) };
    assert_eq!((code, rows), (ERR_IO, 0));
    assert_eq!(unsafe { dfv_png_probe(missing.as_ptr(), &mut info) }, ERR_IO);
}

#[test]
fn the_probe_reads_the_header() {
    let mut s = spec(21, 9, 3, 4, true, 1);
    s.interlace = true;
    let profile = zl::zlib_compress(b"not really a colour profile, but bytes all the same");
    let mut iccp = b"a name\0\0".to_vec();
    iccp.extend_from_slice(&profile);
    s.extra.push((*b"gAMA", 45455u32.to_be_bytes().to_vec()));
    s.extra.push((*b"sRGB", vec![2]));
    s.extra.push((*b"iCCP", iccp));
    s.extra.push((*b"pHYs", [3780u32.to_be_bytes(), 3779u32.to_be_bytes()].concat().into_iter().chain([1]).collect()));
    s.extra.push((*b"tEXt", b"Comment\0hello".to_vec()));
    let px = samples(&s, 2);
    let file = make_png(&s, &px, 2);
    let mut info = PngProbe::default();
    assert_eq!(unsafe { dfv_png_probe_mem(file.as_ptr(), file.len(), &mut info) }, OK);
    assert_eq!((info.width, info.height, info.bit_depth, info.color_type, info.interlace, info.has_trns), (21, 9, 4, 3, 1, 1));
    assert_eq!((info.has_phys, info.phys_x, info.phys_y, info.phys_unit), (1, 3780, 3779, 1));
    assert_eq!((info.srgb, info.gamma), (3, 45455));
    let (a, n) = (info.icc_offset as usize, info.icc_len as usize);
    assert_eq!(&file[a..a + n], &profile[..]);
    // a plain file has none of that
    let plain = make_png(&spec(4, 4, 2, 8, false, 1), &[9u8; 48], 1);
    assert_eq!(unsafe { dfv_png_probe_mem(plain.as_ptr(), plain.len(), &mut info) }, OK);
    assert_eq!((info.has_trns, info.has_phys, info.srgb, info.gamma, info.icc_len, info.interlace), (0, 0, 0, 0, 0, 0));
    // not PNGs, and PNGs with a header that makes no sense
    for junk in [&b""[..], b"\x89PNG", b"GIF89a.................", &[0u8; 64][..], &file[..20]] {
        assert_eq!(unsafe { dfv_png_probe_mem(junk.as_ptr(), junk.len(), &mut info) }, ERR_DATA);
    }
    for (at, v) in [(16usize, 0u8), (19, 0), (20, 0), (23, 0), (24, 3), (24, 16), (25, 5), (26, 1), (27, 1), (28, 2)] {
        let mut bad = file.clone();
        if at < 24 {
            bad[at - 3..=at].fill(v); // a width or height of zero
        } else {
            bad[at] = v;
        }
        assert_eq!(unsafe { dfv_png_probe_mem(bad.as_ptr(), bad.len(), &mut info) }, ERR_DATA, "byte {at} = {v}");
    }
    assert_eq!(unsafe { dfv_png_probe_mem(std::ptr::null(), 10, &mut info) }, ERR_ARGS);
    assert_eq!(unsafe { dfv_png_probe_mem(file.as_ptr(), file.len(), std::ptr::null_mut()) }, ERR_ARGS);
    assert_eq!(unsafe { dfv_png_probe(std::ptr::null(), &mut info) }, ERR_ARGS);
}

#[test]
fn bad_arguments_are_refused() {
    let s = spec(10, 6, 2, 8, false, 1);
    let px = samples(&s, 1);
    let file = make_png(&s, &px, 1);
    let none = std::ptr::null_mut();
    let mut out = vec![0u8; 30 * 6];
    let mut rows = 9u32;
    let o = out.as_mut_ptr();
    unsafe {
        let f = |out: *mut u8, stride: isize, w: i32, h: i32, rows: &mut u32| {
            dfv_png_decode_mem(file.as_ptr(), file.len(), out, stride, w, h, 0xFFFFFF, 0, 0, std::ptr::null(), None, none, rows)
        };
        assert_eq!((f(o, 30, 10, 6, &mut rows), rows), (OK, 6));
        assert_eq!((f(none as *mut u8, 30, 10, 6, &mut rows), rows), (ERR_ARGS, 0));
        assert_eq!(f(o, 29, 10, 6, &mut rows), ERR_ARGS);
        assert_eq!(f(o, -30, 10, 6, &mut rows), ERR_ARGS);
        assert_eq!(f(o, 30, 0, 6, &mut rows), ERR_ARGS);
        // not the file's size: refused before a byte is written
        out.fill(0x11);
        assert_eq!(f(o, 30, 9, 6, &mut rows), ERR_ARGS);
        assert_eq!(f(o, 30, 10, 5, &mut rows), ERR_ARGS);
        assert_eq!(f(o, 30, 5, 3, &mut rows), ERR_ARGS);
        assert!(out.iter().all(|&b| b == 0x11));
        assert_eq!(dfv_png_decode_mem(std::ptr::null(), 5, o, 30, 10, 6, 0, 0, 0, std::ptr::null(), None, none, &mut rows), ERR_ARGS);
        assert_eq!(dfv_png_decode(std::ptr::null(), o, 30, 10, 6, 0, 0, 0, std::ptr::null(), None, none, &mut rows), ERR_ARGS);
        // no row counter wanted
        assert_eq!(dfv_png_decode_mem(file.as_ptr(), file.len(), o, 30, 10, 6, 0, 0, 0, std::ptr::null(), None, none, std::ptr::null_mut()), OK);
    }
}

struct Seen {
    bands: Vec<(i32, i32)>,
    empty: u32,
    stop_at: i32,
    thread: std::thread::ThreadId,
}

unsafe extern "C" fn on_band(user: *mut c_void, y0: i32, y1: i32) -> i32 {
    let seen = &mut *(user as *mut Seen);
    assert_eq!(std::thread::current().id(), seen.thread, "a band was reported on another thread");
    if y0 == y1 {
        seen.empty += 1; // nothing new: only asking whether to go on
        return 0;
    }
    seen.bands.push((y0, y1));
    (y1 >= seen.stop_at) as i32
}

#[test]
fn bands_come_in_order_on_the_calling_thread_and_can_stop_the_decode() {
    for interlace in [false, true] {
        let mut s = spec(900, 700, 2, 8, false, 6);
        s.interlace = interlace;
        s.filter = 4; // Paeth all the way: rows are done in pairs
        let px = samples(&s, 6);
        let file = make_png(&s, &px, 6);
        let want = expected(&s, &px, [255, 255, 255]);
        for threads in [1, 0] {
            for band_rows in [1, 7, 128, 700, 5000, 0] {
                let mut seen = Seen { bands: Vec::new(), empty: 0, stop_at: i32::MAX, thread: std::thread::current().id() };
                let (code, rows, got) = export(&file, 900, 700, 2700, 0xFFFFFF, threads, band_rows, std::ptr::null(), Some(on_band), &mut seen as *mut Seen as *mut c_void);
                assert_eq!((code, rows), (OK, 700));
                assert!(got == want);
                // every row once, top to bottom, in bands of the size asked for
                let step = if band_rows == 0 { 700 } else { band_rows.min(700) };
                let mut y = 0;
                for &(y0, y1) in &seen.bands {
                    assert_eq!(y0, y);
                    assert!(y1 - y0 == step || y1 == 700, "band {y0}-{y1} of {band_rows}");
                    y = y1;
                }
                assert_eq!(y, 700);
            }
            // The callback says stop: the rows it was told of are there.
            let mut seen = Seen { bands: Vec::new(), empty: 0, stop_at: 300, thread: std::thread::current().id() };
            let (code, rows, got) = export(&file, 900, 700, 2700, 0xFFFFFF, threads, 50, std::ptr::null(), Some(on_band), &mut seen as *mut Seen as *mut c_void);
            assert_eq!(code, CANCELLED);
            assert_eq!(seen.bands.last(), Some(&(250, 300)));
            assert!((300..=302).contains(&rows), "{rows} rows");
            assert!(got[..300 * 2700] == want[..300 * 2700]);
        }
    }
}

#[test]
fn the_stop_flag_stops_it() {
    let s = spec(600, 500, 6, 8, false, 8);
    let px = samples(&s, 8);
    let file = make_png(&s, &px, 8);
    // set before the call: nothing happens
    let stop = AtomicI32::new(1);
    let (code, rows, got) = export(&file, 600, 500, 1800, 0, 0, 16, stop.as_ptr(), None, std::ptr::null_mut());
    assert_eq!((code, rows), (CANCELLED, 0));
    assert!(got.iter().all(|&b| b == 0xC3));
    // set from the band callback through the flag (as another thread would)
    unsafe extern "C" fn set_flag(user: *mut c_void, _y0: i32, y1: i32) -> i32 {
        if y1 >= 96 {
            (*(user as *const AtomicI32)).store(1, Ordering::Relaxed);
        }
        0
    }
    for threads in [1, 0] {
        let stop = AtomicI32::new(0);
        let (code, rows, _) = export(&file, 600, 500, 1800, 0, threads, 16, stop.as_ptr(), Some(set_flag), stop.as_ptr() as *mut c_void);
        assert_eq!(code, CANCELLED);
        assert!((96..500).contains(&rows), "{rows} rows");
    }
    // ... and with no bands at all the flag is still looked at
    let big = spec(2000, 1500, 2, 8, false, 9);
    let px = samples(&big, 9);
    let file = make_png(&big, &px, 9);
    for threads in [1, 0] {
        let stop = AtomicI32::new(0);
        let flag = &stop;
        let (code, rows) = std::thread::scope(|scope| {
            scope.spawn(move || flag.store(1, Ordering::Relaxed));
            let (code, rows, _) = export(&file, 2000, 1500, 6000, 0, threads, 0, stop.as_ptr(), None, std::ptr::null_mut());
            (code, rows)
        });
        // (a decode that got through before the flag was set is fine too)
        assert!(code == CANCELLED && rows < 1500 || code == OK && rows == 1500, "code {code}, {rows} rows");
    }
}

/// Cut the file anywhere: an error (or, past the last row, a warning), the
/// rows said to be done are right, and nothing crashes or hangs.
#[test]
fn a_cut_file_gives_its_rows_and_an_error() {
    for (n, (ct, bd, interlace)) in [(2u8, 8u8, false), (6, 16, false), (3, 2, true), (0, 8, false)].into_iter().enumerate() {
        let mut s = spec(120, 90, ct, bd, false, n as u64);
        s.interlace = interlace;
        s.deflate = (6, 0, 1);
        s.idat = 1000;
        let px = samples(&s, n as u64);
        let file = make_png(&s, &px, n as u64);
        let want = expected(&s, &px, [255, 255, 255]);
        let mut rng = Rng(n as u64 + 3);
        let mut cuts: Vec<usize> = (0..60).map(|_| rng.below(file.len())).collect();
        cuts.extend([0, 7, 8, 20, 33, 40, file.len() - 1, file.len() - 4, file.len() - 12, file.len() - 13, file.len() - 17]);
        for cut in cuts {
            for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces())] {
                let r = run(&file[..cut], s.w, s.h, [255, 255, 255], cpu::detected(), threads, knobs, 0);
                let rows = r.rows as usize;
                assert!(rows <= s.h);
                assert!(r.px[..rows * s.w * 3] == want[..rows * s.w * 3], "cut at {cut} of {}: wrong rows", file.len());
                match r.code {
                    // all rows, the end missing: only when the cut is in the file's last bytes
                    Ok(false) => assert!(rows == s.h),
                    // (only the IEND chunk is missing: nothing looks for it)
                    Ok(true) => assert!(rows == s.h && cut >= file.len() - 12, "cut at {cut} went unnoticed"),
                    Err(code) => assert!(code == ERR_DATA, "cut at {cut}: code {code}"),
                }
            }
        }
    }
}

/// Flip bits anywhere: never a crash; damage to the pixel data never goes
/// unnoticed (the chunk checksums see to that), and rows said to be done
/// before the damage are right.
#[test]
fn damage_is_noticed() {
    let mut s = spec(150, 110, 2, 8, false, 5);
    s.deflate = (6, 0, 1);
    s.idat = 2048;
    let px = samples(&s, 5);
    let file = make_png(&s, &px, 5);
    let want = expected(&s, &px, [255, 255, 255]);
    let first_idat = file.windows(4).position(|w| w == b"IDAT").unwrap() + 4;
    let mut rng = Rng(99);
    for round in 0..400 {
        let mut bad = file.clone();
        let at = if round % 4 == 0 { rng.below(first_idat) } else { first_idat + rng.below(file.len() - first_idat - 12) };
        bad[at] ^= 1 << rng.below(8);
        for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces())] {
            let r = run(&bad, s.w, s.h, [255, 255, 255], cpu::detected(), threads, knobs, 0);
            assert!(r.rows as usize <= s.h);
            if at >= first_idat {
                assert!(r.code != Ok(true), "a flipped bit at {at} went unnoticed");
            }
            if r.code == Ok(true) {
                assert!(r.px == want, "byte {at}");
            }
        }
        // through the export, the warning has its own code and all the rows
        let (code, rows, _) = export(&bad, 150, 110, 450, 0xFFFFFF, 0, 0, std::ptr::null(), None, std::ptr::null_mut());
        assert!([OK, WARNED, ERR_DATA, ERR_ARGS].contains(&code), "code {code}");
        if code == OK || code == WARNED {
            assert_eq!(rows, 110);
        }
    }
    // A wrong checksum alone (the data is whole): a warning, and the picture.
    let mut bad = file.clone();
    let n = bad.len();
    bad[n - 16] ^= 0x40; // the last IDAT chunk's checksum
    let (code, rows, got) = export(&bad, 150, 110, 450, 0xFFFFFF, 0, 0, std::ptr::null(), None, std::ptr::null_mut());
    assert_eq!((code, rows), (WARNED, 110));
    assert!(got == want);
    let mut text = [0 as c_char; 200];
    unsafe { crate::dfv_last_error(text.as_mut_ptr(), text.len()) };
    let text = unsafe { CStr::from_ptr(text.as_ptr()) }.to_str().unwrap();
    assert!(text.contains("damaged"), "{text}");
}

/// Streams that are not what the header promises.
#[test]
fn streams_of_the_wrong_length_or_kind() {
    let s = spec(40, 30, 2, 8, false, 2);
    let px = samples(&s, 2);
    // more rows of data than the header says: the picture, no complaint
    let mut taller = s.clone();
    taller.h = 40;
    let mut long = make_png(&taller, &samples(&taller, 2), 2);
    long[23] = 30;
    let crc = zl::crc32(0, &long[12..29]);
    long[29..33].copy_from_slice(&crc.to_be_bytes());
    for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces())] {
        let r = run(&long, 40, 30, [0, 0, 0], cpu::detected(), threads, knobs, 0);
        assert!(r.code == Ok(true) && r.rows == 30, "{:?}", r.code);
        assert!(r.px == expected(&taller, &samples(&taller, 2), [0, 0, 0])[..40 * 30 * 3]);
    }
    // fewer: the rows there are, and an error
    let mut short = make_png(&s, &px, 2);
    short[23] = 31;
    let crc = zl::crc32(0, &short[12..29]);
    short[29..33].copy_from_slice(&crc.to_be_bytes());
    for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces())] {
        let r = run(&short, 40, 31, [0, 0, 0], cpu::detected(), threads, knobs, 0);
        assert!(r.code == Err(ERR_DATA) && r.rows == 30, "{:?} {}", r.code, r.rows);
        assert!(r.px[..40 * 30 * 3] == expected(&s, &px, [0, 0, 0])[..]);
    }
    // a filter type that does not exist
    let mut odd = s.clone();
    odd.deflate = (0, 0, 8); // stored: the filter bytes lie open in the file
    let mut file = make_png(&odd, &px, 2);
    let idat = file.windows(4).position(|w| w == b"IDAT").unwrap() + 4;
    let at = idat + 2 + 5 + 3 * 121; // zlib header, stored-block header, three rows on
    assert!(file[at] <= 4);
    file[at] = 9;
    for (threads, knobs) in [(1, Knobs { no_crc: true, ..Knobs::default() }), (4, Knobs { no_crc: true, ..tiny_pieces() })] {
        let r = run(&file, 40, 30, [0, 0, 0], cpu::detected(), threads, knobs, 0);
        assert!(r.code == Err(ERR_DATA) && r.rows == 3, "{:?} {}", r.code, r.rows);
    }
    // no pixel data at all; a palette picture without its palette
    let mut none = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    chunk(&mut none, b"IHDR", &file[16..29]);
    chunk(&mut none, b"IEND", &[]);
    assert!(run(&none, 40, 30, [0, 0, 0], cpu::detected(), 1, Knobs::default(), 0).code == Err(ERR_DATA));
    let mut pal = spec(8, 8, 3, 8, false, 1);
    pal.palette.clear();
    let file = make_png(&pal, &samples(&pal, 1), 1);
    assert!(run(&file, 8, 8, [0, 0, 0], cpu::detected(), 1, Knobs::default(), 0).code == Err(ERR_DATA));
    // a palette shorter than the indexes used: those pixels are black, as everywhere
    let mut pal = spec(8, 8, 3, 8, false, 1);
    pal.palette.truncate(30);
    let px = samples(&pal, 1);
    let file = make_png(&pal, &px, 1);
    let r = run(&file, 8, 8, [9, 9, 9], cpu::detected(), 1, Knobs::default(), 0);
    assert!(r.code == Ok(true) && r.px == expected(&pal, &px, [9, 9, 9]));
}

/// Many decodes at once share the pool: all finish, all are right.
#[test]
fn decodes_side_by_side_share_the_pool() {
    let s = spec(800, 600, 2, 8, false, 12);
    let px = samples(&s, 12);
    let file = make_png(&s, &px, 12);
    let want = expected(&s, &px, [255, 255, 255]);
    std::thread::scope(|scope| {
        for t in 0..12 {
            let (file, want) = (&file, &want);
            scope.spawn(move || {
                for round in 0..4 {
                    let knobs = Knobs { seg: 2048, unit_out: 8192, cap: 65536, chunk: 4096, par_min: 1, serial_seg: 0, no_crc: false };
                    let r = run(file, 800, 600, [255, 255, 255], cpu::detected(), [0, 2, 16, 31][(t + round) % 4], knobs, 0);
                    assert!(r.code == Ok(true) && r.px == *want);
                }
            });
        }
    });
}

/// An interlaced picture has no finished rows until its last pass: the
/// callback is still asked, with an empty band, and can stop the decode.
#[test]
fn a_quiet_stretch_still_asks_the_callback() {
    unsafe extern "C" fn stop_when_asked(user: *mut c_void, y0: i32, y1: i32) -> i32 {
        let seen = &mut *(user as *mut Seen);
        if y0 == y1 {
            assert_eq!(y0, seen.bands.last().map_or(0, |b| b.1));
            seen.empty += 1;
            return (seen.stop_at == 0) as i32;
        }
        seen.bands.push((y0, y1));
        0
    }
    // Big, and slow to undo: every row Paeth-filtered noise, stored without
    // compression (so that making it costs next to nothing).
    let (w, h) = (9000usize, 6000usize);
    let mut rng = Rng(21);
    let noise: Vec<u8> = (0..w * 3 + 1).map(|_| rng.next() as u8).collect();
    let mut stream = Vec::with_capacity(w * h * 3 + 2 * h);
    for (xs, dx, ys, dy) in A7 {
        let pw = (w - xs).div_ceil(dx);
        for _ in (ys..h).step_by(dy) {
            stream.push(4);
            stream.extend_from_slice(&noise[..pw * 3]);
        }
    }
    let mut z = vec![0x78, 0x01];
    zl::Deflater::new(0, 0, 8).run(&stream, true, &mut z, None);
    z.extend_from_slice(&zl::adler32(&stream).to_be_bytes());
    let mut file = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 1]);
    chunk(&mut file, b"IHDR", &ihdr);
    for part in z.chunks(1 << 20) {
        chunk(&mut file, b"IDAT", part);
    }
    chunk(&mut file, b"IEND", &[]);
    drop((stream, z));
    for threads in [1, 0] {
        // only listening
        let mut seen = Seen { bands: Vec::new(), empty: 0, stop_at: 1, thread: std::thread::current().id() };
        let (code, rows, _) = export(&file, 9000, 6000, 27000, 0, threads, 256, std::ptr::null(), Some(stop_when_asked), &mut seen as *mut Seen as *mut c_void);
        assert_eq!((code, rows), (OK, 6000));
        assert!(seen.empty >= 1, "{threads} threads: the callback was never asked");
        assert_eq!(seen.bands.len(), 24);
        // stopping at the first question, long before any row is final
        let mut seen = Seen { bands: Vec::new(), empty: 0, stop_at: 0, thread: std::thread::current().id() };
        let (code, rows, _) = export(&file, 9000, 6000, 27000, 0, threads, 256, std::ptr::null(), Some(stop_when_asked), &mut seen as *mut Seen as *mut c_void);
        assert_eq!((code, rows, seen.empty), (CANCELLED, 0, 1));
        assert!(seen.bands.is_empty());
    }
}
