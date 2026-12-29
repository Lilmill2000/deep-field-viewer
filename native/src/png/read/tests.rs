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

/// Knobs that have one pool thread inflate even a tiny file, a little at a time.
fn helped() -> Knobs {
    Knobs { chunk: 1024, serial_seg: 128, road: 2, ..Knobs::default() }
}

/// Knobs that send even a tiny file down the many-thread path, in small pieces.
fn tiny_pieces() -> Knobs {
    Knobs { seg: 256, unit_out: 2048, cap: 8192, chunk: 1024, par_min: 1, serial_seg: 128, no_crc: false, inflate: 0, road: 0 }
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
        step: 3,
        width: w,
        height: h,
        page,
        more: None,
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
                            for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())] {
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
                    let knobs = Knobs { seg, unit_out, cap, chunk, par_min: 1, serial_seg: 0, no_crc: false, inflate: 0, road: 0 };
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

/// `samples`, seven rows of eight noise: a stream that inflates to less than
/// twice its size, as a photo's does. (What compresses better isn't inflated
/// in pieces where there are 3 or 4 CPUs: `road_for`.)
fn noisy(s: &Spec, seed: u64) -> Vec<u8> {
    let (mut px, mut rng) = (samples(s, seed), Rng(seed | 1));
    let row = px.len() / s.h;
    px.chunks_exact_mut(row).enumerate().filter(|(y, _)| y % 8 != 0).for_each(|(_, r)| r.fill_with(|| rng.next() as u8));
    px
}

/// Whether a 1500 x 1000 RGB file of `noisy` (4.5 MB inflated) goes to many
/// threads by itself. On 1 or 2 CPUs only much bigger ones do (`road_for`), though
/// the pool is padded to `MIN_POOL` threads there: its size doesn't tell.
fn goes_to_many_threads() -> bool {
    crate::pool::usable_cpus() >= 3
}

/// Through the exported function with nothing tuned: a picture big enough
/// for the many-thread path by itself, from memory and from a file.
#[test]
fn the_exports_decode_from_memory_and_from_a_file() {
    let mut s = spec(1500, 1000, 2, 8, false, 3);
    s.extra.push((*b"pHYs", [2945u32.to_be_bytes(), 2945u32.to_be_bytes()].concat().into_iter().chain([1]).collect()));
    let px = noisy(&s, 4);
    let file = make_png(&s, &px, 4);
    let want = expected(&s, &px, [1, 2, 3]);
    for threads in [0, 1, 3] {
        let many = threads != 1 && goes_to_many_threads();
        // (A busy machine may give no worker its turn before the picture is done: seldom, and not twenty times.)
        let ahead = (0..if many { 20 } else { 1 }).any(|_| {
            let (code, rows, got) = export(&file, 1500, 1000, 4500, 0x010203, threads, 128, std::ptr::null(), None, std::ptr::null_mut());
            assert_eq!((code, rows), (OK, 1000));
            assert!(got == want, "{threads} threads");
            dfv_png_decode_units() > 0
        });
        assert_eq!(ahead, many, "{threads} threads: pieces inflated ahead");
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
    // (Not opened for want of memory it isn't damaged: P6-N3g.)
    let refused = std::io::Error::from(std::io::ErrorKind::OutOfMemory);
    assert_eq!(crate::Fail::io(&refused, "").code, crate::ERR_MEMORY);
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
        crate::tries::tried("a flag, and no bands", 2, || {
            // (0 and 1: who sets it is there, the decode begins.)
            let [stop, at] = [0, -1].map(AtomicI32::new);
            let wait = |n| {
                while at.load(Ordering::Acquire) < n {
                    std::hint::spin_loop();
                }
            };
            let (code, rows) = std::thread::scope(|scope| {
                scope.spawn(|| {
                    at.store(0, Ordering::Release);
                    wait(1);
                    stop.store(1, Ordering::Relaxed);
                });
                wait(0);
                at.store(1, Ordering::Release);
                let (code, rows, _) = export(&file, 2000, 1500, 6000, 0, threads, 0, stop.as_ptr(), None, std::ptr::null_mut());
                (code, rows)
            });
            match (code, rows) {
                (CANCELLED, 0..1500) => Ok(()),
                // (Set after the last row, or after the end: its core was taken from it.)
                (CANCELLED | OK, 1500) => Err(crate::tries::raced("the flag came too late")),
                _ => panic!("code {code}, {rows} rows"),
            }
        });
    }
}

/// The same while a helper inflates, as it does by itself for a picture that
/// compresses well: told to stop from a band, by the flag and by the answer.
#[test]
fn a_helper_is_stopped_too() {
    unsafe extern "C" fn stop_at_96(user: *mut c_void, _y0: i32, y1: i32) -> i32 {
        if y1 >= 96 && !user.is_null() {
            (*(user as *const AtomicI32)).store(1, Ordering::Relaxed);
        }
        (y1 >= 96 && user.is_null()) as i32
    }
    let s = spec(2000, 1500, 2, 8, false, 9);
    let px = vec![200u8; 2000 * 1500 * 3];
    let file = make_png(&s, &px, 9);
    assert_eq!(road_for(4, 2, 9_001_500, file.len() as u64), Road::Helper);
    let (code, rows, got) = export(&file, 2000, 1500, 6000, 0, 0, 0, std::ptr::null(), None, std::ptr::null_mut());
    assert_eq!((code, rows, dfv_png_decode_units()), (OK, 1500, 0));
    assert!(got == px);
    for by_flag in [true, false] {
        let stop = AtomicI32::new(0);
        let user = if by_flag { stop.as_ptr() as *mut c_void } else { std::ptr::null_mut() };
        let (code, rows, _) = export(&file, 2000, 1500, 6000, 0, 0, 16, stop.as_ptr(), Some(stop_at_96), user);
        assert_eq!(code, CANCELLED);
        assert!((96..300).contains(&rows), "{rows} rows");
    }
}

/// Paeth rows are done in twos, and step over every row that a look at the
/// flag might be due at: it is looked at all the same.
#[test]
fn the_stop_flag_is_seen_between_pairs_of_rows() {
    /// Three rows at a time; the flag is set when the fifth three are asked for.
    struct Threes<'a>(Vec<u8>, usize, &'a AtomicI32);
    impl pipe::ChunkSource for Threes<'_> {
        fn next(&mut self) -> Result<Option<pipe::Parts>, inflate::Error> {
            self.1 += 1;
            if self.1 == 5 {
                self.2.store(1, Ordering::Relaxed);
            }
            self.0[0] = if self.1 == 1 { 0 } else { 4 };
            Ok(Some([(self.0.as_ptr(), self.0.len()), (std::ptr::null(), 0)]))
        }
        fn sum_bad(&self) -> bool {
            false
        }
    }
    let (w, h) = (100, 128);
    let more = rich::PngMore { alpha: true, sixteen: false };
    let head = Header { width: w as u32, height: h as u32, bit_depth: 8, color_type: 6, ..Header::default() };
    let conv = Conv::rich(&head, more).unwrap();
    let mut rows = vec![0u8; 3 * (4 * w + 1)];
    rows.iter_mut().step_by(4 * w + 1).for_each(|filter| *filter = 4);
    let stop = AtomicI32::new(0);
    let mut out = vec![0u8; 4 * w * h];
    let mut done = 0;
    let r = unsafe {
        let watch = Watch::new(&stop, None, std::ptr::null_mut());
        let t = Target { dst: out.as_mut_ptr(), stride: 4 * w as isize, step: 4, band: usize::MAX, watch: &watch };
        let scratch = rows::Scratch::new(&head, &conv, &t).unwrap();
        rows::decode_rows(&head, &conv, Unfilter::new(crate::cpu::level()), &mut Threes(rows, 0, &stop), &t, scratch, &mut done)
    };
    assert_eq!(r, Err(inflate::Error::Cancelled));
    assert!(done <= 66, "{done} rows");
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
            for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())] {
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
        for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())] {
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
    for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())] {
        let r = run(&long, 40, 30, [0, 0, 0], cpu::detected(), threads, knobs, 0);
        assert!(r.code == Ok(true) && r.rows == 30, "{:?}", r.code);
        assert!(r.px == expected(&taller, &samples(&taller, 2), [0, 0, 0])[..40 * 30 * 3]);
    }
    // fewer: the rows there are, and an error
    let mut short = make_png(&s, &px, 2);
    short[23] = 31;
    let crc = zl::crc32(0, &short[12..29]);
    short[29..33].copy_from_slice(&crc.to_be_bytes());
    for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())] {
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
    for (threads, knobs) in [(1, Knobs { no_crc: true, ..Knobs::default() }), (4, Knobs { no_crc: true, ..tiny_pieces() }), (2, Knobs { no_crc: true, ..helped() })] {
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
                    let knobs = Knobs { seg: 2048, unit_out: 8192, cap: 65536, chunk: 4096, par_min: 1, serial_seg: 0, no_crc: false, inflate: 0, road: 0 };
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

// ---------------------------------------------------------------------------
// What the reviews of version 0.2.0 found
// ---------------------------------------------------------------------------

/// The file's chunks as (name, payload).
fn chunks_of(file: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut list = Vec::new();
    let mut at = 8;
    while at + 12 <= file.len() {
        let n = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
        list.push((file[at + 4..at + 8].try_into().unwrap(), file[at + 8..at + 8 + n].to_vec()));
        at += 12 + n;
    }
    list
}

/// The same file with its zlib stream changed by `change` and cut into IDAT
/// chunks of `idat` bytes, every chunk with its right CRC.
fn restream(file: &[u8], idat: usize, change: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let list = chunks_of(file);
    let mut z: Vec<u8> = list.iter().filter(|c| &c.0 == b"IDAT").flat_map(|c| c.1.iter().copied()).collect();
    change(&mut z);
    let mut out = file[..8].to_vec();
    for (name, data) in list.iter().filter(|c| &c.0 != b"IDAT" && &c.0 != b"IEND") {
        chunk(&mut out, name, data);
    }
    for part in z.chunks(idat) {
        chunk(&mut out, b"IDAT", part);
    }
    chunk(&mut out, b"IEND", &[]);
    out
}

/// A zlib stream ends with the Adler-32 of what it inflates to. With every
/// chunk's CRC right, that sum is the only thing that tells a stream whose
/// bytes were changed before it was wrapped: a warning, and every row.
#[test]
fn the_streams_own_checksum_is_compared() {
    let mut s = spec(150, 110, 2, 8, false, 5);
    s.deflate = (6, 0, 1);
    let px = samples(&s, 5);
    let file = make_png(&s, &px, 5);
    let want = expected(&s, &px, [255, 255, 255]);
    let both = || [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())];
    for idat in [2048usize, 1, 100_000] {
        let whole = restream(&file, idat, |_| {});
        for (threads, knobs) in both() {
            let r = run(&whole, s.w, s.h, [255, 255, 255], cpu::detected(), threads, knobs, 0);
            assert!(r.code == Ok(true) && r.px == want, "untouched, IDAT of {idat}: {:?}", r.code);
        }
        type Change = fn(&mut Vec<u8>);
        let changes: [(&str, Change); 5] = [
            ("a wrong sum", |z| *z.last_mut().unwrap() ^= 1),
            ("a wrong sum (high byte)", |z| {
                let n = z.len();
                z[n - 4] ^= 0x80
            }),
            ("no sum", |z| z.truncate(z.len() - 4)),
            ("half a sum", |z| z.truncate(z.len() - 2)),
            ("one byte short", |z| z.truncate(z.len() - 1)),
        ];
        for (what, change) in changes {
            let bad = restream(&file, idat, change);
            for (threads, knobs) in both() {
                let r = run(&bad, s.w, s.h, [255, 255, 255], cpu::detected(), threads, knobs, 0);
                assert!(r.code == Ok(false), "{what}, IDAT of {idat}, {threads} threads: {:?}", r.code);
                assert!(r.rows as usize == s.h && r.px == want, "{what}: the picture is whole all the same");
                // the knob that skips the chunks' checksums skips this one too
                let r = run(&bad, s.w, s.h, [255, 255, 255], cpu::detected(), threads, Knobs { no_crc: true, ..knobs }, 0);
                assert!(r.code == Ok(true), "{what} without checks: {:?}", r.code);
            }
            let (code, rows, got) = export(&bad, 150, 110, 450, 0xFFFFFF, 0, 0, std::ptr::null(), None, std::ptr::null_mut());
            assert_eq!((code, rows), (WARNED, 110), "{what}");
            assert!(got == want);
        }
    }

    // Pixel bytes changed inside the stream, the chunks summed afresh: wrong
    // pixels cannot be helped, but they do not go unnoticed.
    let mut plain = s.clone();
    plain.deflate = (0, 0, 8); // stored: the bytes lie open
    plain.filter = 0;
    let file = make_png(&plain, &px, 5);
    for at in [2 + 5 + 1, 2 + 5 + 451 * 60 + 200, 2 + 5 + 451 * 110 - 1] {
        let bad = restream(&file, 4096, |z| z[at] ^= 0x10);
        for (threads, knobs) in both() {
            let r = run(&bad, s.w, s.h, [255, 255, 255], cpu::detected(), threads, knobs, 0);
            assert!(r.code == Ok(false) && r.rows as usize == s.h, "a changed byte at {at}: {:?}", r.code);
            assert!(r.px != want);
        }
    }
    // Long streams, pieces from many workers, every kind of block: the sums
    // of the pieces join to the stream's (the picture comes with no warning).
    let mut ahead = 0;
    for (n, deflate) in [(6, 0, 8), (1, 0, 1), (0, 0, 8), (6, 2, 8), (6, 3, 1)].into_iter().enumerate() {
        let mut s = spec(640, 480, 2, 8, false, n as u64);
        s.deflate = deflate;
        let px = samples(&s, n as u64 + 9);
        let file = make_png(&s, &px, n as u64);
        let bad = restream(&file, 8192, |z| {
            let n = z.len();
            z[n - 2] ^= 4
        });
        for (seg, unit_out, cap, chunk) in [(4096usize, 16384usize, 65536usize, 8192usize), (1024, 4096, 4096, 512), (700, 2000, 100_000, 100)] {
            for threads in [2, 5, 0] {
                let knobs = Knobs { seg, unit_out, cap, chunk, par_min: 1, serial_seg: 0, no_crc: false, inflate: 0, road: 0 };
                let r = run(&file, s.w, s.h, [0, 0, 0], cpu::detected(), threads, knobs, 0);
                assert!(r.code == Ok(true), "{deflate:?} seg {seg} threads {threads}: {:?}", r.code);
                ahead += LAST_UNITS.with(|u| u.get());
                let r = run(&bad, s.w, s.h, [0, 0, 0], cpu::detected(), threads, knobs, 0);
                assert!(r.code == Ok(false) && r.rows as usize == s.h, "{deflate:?} seg {seg} threads {threads}: {:?}", r.code);
            }
        }
    }
    let _ = ahead;
}

#[test]
fn the_sums_of_pieces_made_ahead_were_joined() {
    // (the test above would pass with every piece made at the front)
    if pool().current_num_threads() < 4 {
        return;
    }
    let mut s = spec(640, 480, 2, 8, false, 1);
    s.deflate = (6, 0, 1);
    let px = samples(&s, 10);
    let file = make_png(&s, &px, 1);
    let knobs = Knobs { seg: 4096, unit_out: 16384, cap: 65536, chunk: 8192, par_min: 1, serial_seg: 0, no_crc: false, inflate: 0, road: 0 };
    let mut ahead = 0;
    for _ in 0..20 {
        let r = run(&file, s.w, s.h, [0, 0, 0], cpu::detected(), 0, knobs, 0);
        assert!(r.code == Ok(true), "{:?}", r.code);
        ahead += LAST_UNITS.with(|u| u.get());
    }
    assert!(ahead > 100, "only {ahead} pieces were inflated ahead");
}

/// A copy that reaches back before the stream's start is damage. A piece
/// inflated ahead cannot tell (it does not know how much came before it), so
/// near the start no such piece may be taken: the answer is the same error
/// on one thread and on many.
#[test]
fn a_copy_from_before_the_start_is_an_error_on_any_number_of_threads() {
    let (w, rb) = (100usize, 301usize);
    let mut rng = Rng(41);
    let mut rows_of = |n: usize| -> Vec<u8> {
        let mut v = vec![0u8; n * rb];
        for (i, b) in v.iter_mut().enumerate() {
            if i % rb != 0 {
                *b = (rng.next() % 16) as u8; // packs to dynamic blocks; the filter byte stays 0
            }
        }
        v
    };
    let long = rows_of(66); // 19,866 bytes
    let short = rows_of(16); //  4,816 bytes
    let mut rest = long[..10 * rb].to_vec(); // copies from as far back as 19,866 bytes
    rest.extend_from_slice(&rows_of(30));
    // `tail`: the rest as packed after `long`. Small blocks, so that many
    // of them are neither the first nor the last.
    let mut d = zl::Deflater::new(9, 0, 1);
    let mut head_long = Vec::new();
    d.run(&long, false, &mut head_long, None);
    let mut tail = Vec::new();
    d.run_on(&rest, true, &mut tail);
    let mut head_short = Vec::new();
    zl::Deflater::new(9, 0, 1).run(&short, false, &mut head_short, None);
    let build = |head: &[u8], body: &[u8], empty_blocks: usize| {
        let mut z = vec![0x78, 0x9C];
        z.extend_from_slice(head);
        for _ in 0..empty_blocks {
            z.extend_from_slice(&[0, 0, 0, 0xFF, 0xFF]);
        }
        z.extend_from_slice(&tail);
        z.extend_from_slice(&zl::adler32(body).to_be_bytes());
        let h = body.len() / rb;
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(w as u32).to_be_bytes());
        ihdr.extend_from_slice(&(h as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(&mut out, b"IHDR", &ihdr);
        for part in z.chunks(700) {
            chunk(&mut out, b"IDAT", part);
        }
        chunk(&mut out, b"IEND", &[]);
        (out, h)
    };
    for empty_blocks in [0usize, 300, 2000] {
        // As it was packed: fine.
        let (file, h) = build(&head_long, &[&long[..], &rest[..]].concat(), empty_blocks);
        for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (0, tiny_pieces())] {
            let r = run(&file, w, h, [0, 0, 0], cpu::detected(), threads, knobs, 0);
            assert!(r.code == Ok(true) && r.rows as usize == h, "as packed, gap {empty_blocks}: {:?}", r.code);
        }
        // After less than the copies reach back: an error, 16 good rows.
        let (file, h) = build(&head_short, &[&short[..], &rest[..]].concat(), empty_blocks);
        let one = run(&file, w, h, [0, 0, 0], cpu::detected(), 1, Knobs::default(), 0);
        assert!(one.code == Err(ERR_DATA) && one.rows == 16, "one thread, gap {empty_blocks}: {:?} after {} rows", one.code, one.rows);
        for (threads, knobs) in [(2, helped()), (4, tiny_pieces()), (0, tiny_pieces()), (9, Knobs { seg: 128, unit_out: 512, cap: 2048, chunk: 256, ..tiny_pieces() })] {
            for _ in 0..3 {
                let r = run(&file, w, h, [0, 0, 0], cpu::detected(), threads, knobs, 0);
                assert!(r.code == Err(ERR_DATA) && r.rows == 16, "{threads} threads, gap {empty_blocks}: {:?} after {} rows", r.code, r.rows);
                assert!(r.px[..16 * 300] == one.px[..16 * 300]);
            }
        }
    }
}

thread_local! {
    static NESTED: Cell<(i32, u64, bool)> = const { Cell::new((77, 77, false)) };
}

struct Inner {
    file: Vec<u8>,
    want: Vec<u8>,
    calls: u32,
}

unsafe extern "C" fn decode_inside(user: *mut c_void, _y0: i32, _y1: i32) -> i32 {
    let inner = &mut *(user as *mut Inner);
    inner.calls += 1;
    if inner.calls <= 3 {
        assert!(crate::pool::in_callback());
        let (code, rows, got) = export(&inner.file, 1500, 1000, 4500, 0xFFFFFF, 0, 0, std::ptr::null(), None, std::ptr::null_mut());
        NESTED.with(|n| n.set((code, dfv_png_decode_units(), rows == 1000 && got == inner.want)));
    }
    0
}

/// A callback may call back into the library. The call it is inside of may
/// be holding pool threads that wait for the callback's thread, so the
/// inner call must not wait for the pool: it runs on the calling thread.
#[test]
fn a_decode_from_inside_a_band_callback_keeps_off_the_pool() {
    let s = spec(1500, 1000, 2, 8, false, 3);
    let px = noisy(&s, 4);
    let file = make_png(&s, &px, 4);
    let want = expected(&s, &px, [255, 255, 255]);
    let mut inner = Inner { file: file.clone(), want: want.clone(), calls: 0 };
    for threads in [0, 1] {
        inner.calls = 0;
        NESTED.with(|n| n.set((77, 77, false)));
        let (code, rows, got) = export(&file, 1500, 1000, 4500, 0xFFFFFF, threads, 100, std::ptr::null(), Some(decode_inside), &mut inner as *mut Inner as *mut c_void);
        assert_eq!((code, rows), (OK, 1000));
        assert!(got == want);
        assert!(inner.calls >= 10);
        assert_eq!(NESTED.with(|n| n.get()), (OK, 0, true), "the inner decode: code, pieces inflated ahead, right pixels");
        assert!(!crate::pool::in_callback());
    }
    // (outside a callback the same call does use the pool)
    let many = goes_to_many_threads();
    // (On a busy machine perhaps not the first time: see `the_exports_decode_from_memory_and_from_a_file`.)
    let ahead = (0..if many { 20 } else { 1 }).any(|_| {
        let (code, ..) = export(&file, 1500, 1000, 4500, 0xFFFFFF, 0, 0, std::ptr::null(), None, std::ptr::null_mut());
        assert_eq!(code, OK);
        dfv_png_decode_units() > 0
    });
    assert_eq!(ahead, many);
}

/// As many decodes at once as the pool has threads, each one's first task
/// started well before its others: every thread of the pool then runs some
/// decode's first task and no other task gets a thread. That first task has
/// to be one that can finish alone. (When it was the task that reads the
/// file, each waited for ever for a task that was never started.)
#[test]
fn decodes_that_fill_the_pool_with_their_first_tasks_all_finish() {
    use std::sync::mpsc;
    let n = pool().current_num_threads();
    if !(4..=64).contains(&n) {
        return;
    }
    let s = spec(800, 600, 2, 8, false, 12);
    let px = samples(&s, 12);
    let file = Arc::new(make_png(&s, &px, 12));
    let want = Arc::new(expected(&s, &px, [255, 255, 255]));
    // (the stream is much longer than what is read ahead of the decoder)
    assert!(file.len() > 40 * 2048);
    for round in 0..2 {
        let start = Arc::new(std::sync::Barrier::new(n));
        let (tx, rx) = mpsc::channel();
        for t in 0..n {
            let (file, want, start, tx) = (file.clone(), want.clone(), start.clone(), tx.clone());
            std::thread::spawn(move || {
                pipe::tests_hook::PAUSE_MS.with(|p| p.set(60));
                start.wait();
                let knobs = Knobs { seg: 2048, unit_out: 8192, cap: 65536, chunk: 4096, par_min: 1, serial_seg: 0, no_crc: false, inflate: 0, road: 0 };
                let r = run(&file, 800, 600, [255, 255, 255], cpu::detected(), [2, 0, 31][(t + round) % 3], knobs, 0);
                let _ = tx.send(r.code == Ok(true) && r.px == *want);
            });
        }
        for _ in 0..n {
            match rx.recv_timeout(std::time::Duration::from_secs(120)) {
                Ok(right) => assert!(right, "a decode gave the wrong picture"),
                Err(_) => panic!("decodes started together are stuck"),
            }
        }
    }
}

/// A chunk whose name is not one this reader uses is skipped, but not
/// unread: a damaged name of a chunk that matters (tRNS here) would
/// otherwise change the picture without a word.
#[test]
fn a_damaged_chunk_name_is_noticed() {
    let s = spec(60, 40, 2, 8, true, 3);
    let px = samples(&s, 3);
    let file = make_png(&s, &px, 3);
    let mut without = s.clone();
    without.trns = None;
    let (with_key, plain) = (expected(&s, &px, [9, 99, 199]), expected(&without, &px, [9, 99, 199]));
    assert!(with_key != plain, "the colour key must matter in this picture");
    let name = file.windows(4).position(|w| w == b"tRNS").unwrap();
    for bit in 0..32 {
        let mut bad = file.clone();
        bad[name + bit / 8] ^= 1 << (bit % 8);
        for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())] {
            let r = run(&bad, 60, 40, [9, 99, 199], cpu::detected(), threads, knobs, 0);
            assert!(r.code == Ok(false), "bit {bit} of the name: {:?}", r.code);
            assert!(r.rows == 40 && r.px == plain, "bit {bit}: every row, without the key");
        }
        let (code, rows, _) = export(&bad, 60, 40, 180, 0, 0, 0, std::ptr::null(), None, std::ptr::null_mut());
        assert_eq!((code, rows), (WARNED, 40), "bit {bit}");
    }
    let r = run(&file, 60, 40, [9, 99, 199], cpu::detected(), 1, Knobs::default(), 0);
    assert!(r.code == Ok(true) && r.px == with_key);

    // Chunks nobody here knows, rightly summed: no complaint, whatever their size.
    let mut odd = s.clone();
    odd.extra.push((*b"tEXt", b"Comment\0hello".to_vec()));
    odd.extra.push((*b"zzZz", Vec::new()));
    odd.extra.push((*b"prVt", (0..70_000u32).map(|i| (i * 7) as u8).collect()));
    odd.extra.push((*b"biGg", vec![5u8; (1 << 20) + 3]));
    let file = make_png(&odd, &px, 3);
    for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())] {
        let r = run(&file, 60, 40, [9, 99, 199], cpu::detected(), threads, knobs, 0);
        assert!(r.code == Ok(true) && r.px == with_key, "{:?}", r.code);
    }
    // One of them damaged (in its data, or in its sum): a warning.
    let text = file.windows(4).position(|w| w == b"tEXt").unwrap();
    let private = file.windows(4).position(|w| w == b"prVt").unwrap();
    for at in [text + 6, text + 4 + 13, private + 4 + 4096, private + 4 + 69_999, private + 4 + 70_003] {
        let mut bad = file.clone();
        bad[at] ^= 2;
        let r = run(&bad, 60, 40, [9, 99, 199], cpu::detected(), 1, Knobs::default(), 0);
        assert!(r.code == Ok(false) && r.rows == 40 && r.px == with_key, "byte {at}: {:?}", r.code);
        // (not with the knob that skips checksums)
        let r = run(&bad, 60, 40, [9, 99, 199], cpu::detected(), 1, Knobs { no_crc: true, ..Knobs::default() }, 0);
        assert!(r.rows == 40 && r.px == with_key);
    }
    // A chunk that a reader must know and this one does not: a warning too.
    let mut critical = s.clone();
    critical.extra.push((*b"NEWc", vec![1, 2, 3]));
    let file = make_png(&critical, &px, 3);
    let r = run(&file, 60, 40, [9, 99, 199], cpu::detected(), 1, Knobs::default(), 0);
    assert!(r.code == Ok(false) && r.rows == 40 && r.px == with_key, "{:?}", r.code);
}

fn has_trns(file: &[u8]) -> u32 {
    let mut info = PngProbe::default();
    assert_eq!(unsafe { dfv_png_probe_mem(file.as_ptr(), file.len(), &mut info) }, OK);
    info.has_trns
}

/// A tRNS chunk of a size its colour type does not allow is not a colour
/// key (libpng and the PNG standard: ignore it); of two, the first one that
/// fits counts.
#[test]
fn a_colour_key_of_the_wrong_size_is_not_one() {
    let page = [250u8, 5, 120];
    for (ct, good, other, wrong) in [
        (0u8, vec![0u8, 200], vec![0u8, 60], vec![1usize, 3, 4, 256, 0]),
        (2, vec![0, 200, 0, 217, 0, 234], vec![0, 1, 0, 2, 0, 3], vec![2, 5, 7, 8, 0]),
    ] {
        let mut s = spec(64, 48, ct, 8, false, 7);
        let px = samples(&s, 7);
        let plain = expected(&s, &px, page);
        s.trns = Some(good.clone());
        let keyed = expected(&s, &px, page);
        assert!(keyed != plain);
        let file = make_png(&s, &px, 7);
        assert_eq!(has_trns(&file), 1);
        let decode = |file: &[u8]| {
            let a = run(file, 64, 48, page, cpu::detected(), 1, Knobs::default(), 0);
            let b = run(file, 64, 48, page, cpu::detected(), 4, tiny_pieces(), 0);
            assert!(a.code == Ok(true) && b.code == Ok(true), "{:?} {:?}", a.code, b.code);
            assert!(a.px == b.px);
            a.px
        };
        assert!(decode(&file) == keyed);
        s.trns = None;
        for n in wrong {
            let junk: Vec<u8> = (0..n).map(|i| if i % 2 == 1 { 200 } else { 0 }).collect();
            // alone: no key
            s.extra = vec![(*b"tRNS", junk.clone())];
            let file = make_png(&s, &px, 7);
            assert_eq!(has_trns(&file), 0, "type {ct}, {n} bytes");
            assert!(decode(&file) == plain, "type {ct}: a tRNS of {n} bytes was taken for a colour key");
            // before a good one: the good one counts
            s.extra = vec![(*b"tRNS", junk.clone()), (*b"tRNS", good.clone())];
            let file = make_png(&s, &px, 7);
            assert_eq!(has_trns(&file), 1);
            assert!(decode(&file) == keyed, "type {ct}: the good tRNS after one of {n} bytes");
            // after a good one: changes nothing
            s.extra = vec![(*b"tRNS", good.clone()), (*b"tRNS", junk)];
            assert!(decode(&make_png(&s, &px, 7)) == keyed);
        }
        // two that fit: the first
        s.extra = vec![(*b"tRNS", good.clone()), (*b"tRNS", other.clone())];
        assert!(decode(&make_png(&s, &px, 7)) == keyed, "type {ct}: the second tRNS won");
        s.extra = vec![(*b"tRNS", other), (*b"tRNS", good)];
        assert!(decode(&make_png(&s, &px, 7)) != keyed);
    }
    // A palette picture: one byte for each colour at most; with an alpha
    // channel in the pixels there is no tRNS at all.
    let s = spec(40, 30, 3, 8, true, 2);
    let px = samples(&s, 2);
    let keyed = expected(&s, &px, page);
    assert_eq!(has_trns(&make_png(&s, &px, 2)), 1);
    for n in [0usize, 257, 300] {
        let mut t = s.clone();
        t.trns = Some(vec![7u8; n]);
        let file = make_png(&t, &px, 2);
        assert_eq!(has_trns(&file), 0, "{n} bytes for a palette");
        let mut none = s.clone();
        none.trns = None;
        let r = run(&file, 40, 30, page, cpu::detected(), 1, Knobs::default(), 0);
        assert!(r.code == Ok(true) && r.px == expected(&none, &px, page) && r.px != keyed, "{n} bytes for a palette");
    }
    for ct in [4u8, 6] {
        let mut s = spec(40, 30, ct, 8, false, 2);
        let px = samples(&s, 2);
        let want = expected(&s, &px, page);
        s.extra = vec![(*b"tRNS", vec![0, 200, 0, 217, 0, 234][..if ct == 4 { 2 } else { 6 }].to_vec())];
        let file = make_png(&s, &px, 2);
        assert_eq!(has_trns(&file), 0);
        let r = run(&file, 40, 30, page, cpu::detected(), 1, Knobs::default(), 0);
        assert!(r.code == Ok(true) && r.px == want);
    }
}

/// A header can promise rows far wider than the file could ever unpack to
/// (deflate makes at most 1032 bytes from one). Nothing is set aside for
/// such rows: the file is cut short, and says so before any memory is taken.
#[test]
fn rows_the_file_cannot_hold_are_refused_before_memory_is_taken() {
    let tiny = make_png(&spec(4, 4, 2, 8, false, 1), &[9u8; 48], 1);
    let list = chunks_of(&tiny);
    for (w, h, interlace) in [(600_000usize, 1usize, 0u8), (600_000, 1, 1), (40_000_000, 1, 0)] {
        let mut file = tiny[..8].to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(w as u32).to_be_bytes());
        ihdr.extend_from_slice(&(h as u32).to_be_bytes());
        ihdr.extend_from_slice(&[16, 6, 0, 0, interlace]);
        chunk(&mut file, b"IHDR", &ihdr);
        for (name, data) in &list[1..] {
            chunk(&mut file, name, data);
        }
        for (threads, knobs) in [(1, Knobs::default()), (4, tiny_pieces()), (2, helped())] {
            let r = run(&file, w, h, [0, 0, 0], cpu::detected(), threads, knobs, 0);
            assert!(r.code == Err(ERR_DATA) && r.rows == 0, "{w} wide: {:?}", r.code);
        }
    }
    // Rows that really are that flat still decode: the bound is deflate's own.
    for interlace in [false, true] {
        let mut s = Spec::new(90_000, 3, 6, 16);
        s.interlace = interlace;
        s.filter = 0;
        s.deflate = (9, 0, 9);
        let px = vec![0u8; s.w * s.h * 8];
        let file = make_png(&s, &px, 1);
        assert!(file.len() < 3000, "{} bytes", file.len());
        let r = run(&file, s.w, s.h, [1, 2, 3], cpu::detected(), 1, Knobs::default(), 0);
        assert!(r.code == Ok(true) && r.rows == 3, "{:?}", r.code);
        assert!(r.px.chunks(3).all(|p| p == [1, 2, 3]));
    }
}

/// Who inflates (P4-14, P6-N3d): the calling thread alone what is small, a
/// helper what compresses well (and on 2 CPUs all but the very big), the
/// workers in pieces the rest.
#[test]
fn the_ratio_and_the_cpus_choose_the_road() {
    use Road::*;
    const M: u64 = 1 << 20;
    for (cpus, workers, total, len, want) in [
        (1, 1, 900 * M, 500 * M, Alone),
        (32, 1, 90 * M, 50 * M, Alone),
        (32, 14, 3 * M, 2 * M, Alone),
        (2, 2, 72 * M, 45 * M, Helper),
        (2, 2, 233 * M, 140 * M, Pieces),
        (2, 2, 233 * M, 20 * M, Helper),
        // (GitHub's Apple-chip Macs have 3 CPUs: a photo, a soft picture, a page of text)
        (3, 2, 72 * M, 45 * M, Pieces),
        (3, 2, 72 * M, 25 * M, Helper),
        (3, 2, 52 * M, M, Helper),
        (4, 2, 72 * M, 45 * M, Pieces),
        (4, 2, 72 * M, 9 * M, Helper),
        (6, 3, 72 * M, 25 * M, Pieces),
        (6, 3, 72 * M, 10 * M, Helper),
        (8, 4, 72 * M, 18 * M, Pieces),
        (32, 4, 108 * M, 20 * M, Pieces),
        (32, 14, 233 * M, 60 * M, Pieces),
        (32, 14, 233 * M, 30 * M, Helper),
        // (a length nobody could ask for)
        (32, 4, 72 * M, 0, Helper),
    ] {
        assert_eq!(road_for(cpus, workers, total, len), want, "{cpus} CPUs, {workers} workers, {total} bytes from {len}");
    }
}

/// `Road::Helper`: pixels, rows and errors as on the calling thread alone,
/// for sound files, cut ones and changed ones, with nothing inflated ahead.
#[test]
fn a_helper_answers_as_the_calling_thread_alone() {
    let mut rng = Rng(77);
    for n in 0..24usize {
        let (ct, bd) = [(2u8, 8u8), (6, 16), (3, 4), (0, 1)][n % 4];
        let mut s = spec(300, 200, ct, bd, false, n as u64);
        s.deflate = [(6, 0, 8), (1, 0, 1), (0, 0, 8), (6, 2, 8), (6, 3, 1)][n % 5];
        s.interlace = n % 3 == 0;
        s.idat = [8192usize, 333, 100_000][n % 3];
        let good = make_png(&s, &samples(&s, n as u64), n as u64);
        for change in 0..12 {
            let mut file = good.clone();
            match change {
                0 => (),
                1..=4 => file.truncate(60 + rng.below(good.len() - 60)),
                _ => file[60 + rng.below(good.len() - 60)] ^= 1 << rng.below(8),
            }
            for (threads, knobs) in [(2, helped()), (0, Knobs { road: 2, ..Knobs::default() })] {
                let alone = run(&file, s.w, s.h, [1, 2, 3], cpu::detected(), 1, Knobs { road: 0, ..knobs }, 0);
                let r = run(&file, s.w, s.h, [1, 2, 3], cpu::detected(), threads, knobs, 0);
                assert!(r.code == alone.code && r.rows == alone.rows, "file {n}, change {change}: {:?} after {}, alone {:?} after {}", r.code, r.rows, alone.code, alone.rows);
                assert!(tight(&r, s.w, r.rows as usize) == tight(&alone, s.w, r.rows as usize), "file {n}, change {change}");
                assert_eq!(LAST_UNITS.with(|u| u.get()), 0);
            }
        }
    }
}

/// Table entries that hold two literals (inflate.rs) change nothing: codes
/// of every length, blocks from tiny to long, stopped wherever the output is
/// full, as bytes and as symbols, and cut within the last bytes.
#[test]
fn literals_two_at_a_time_are_the_same_bytes() {
    use inflate::{Inflater, OutBuf, Stop, Sym, OUT_SLACK, WSIZE};
    /// All of the stream, at most `most` symbols a run; and how it ended.
    fn all<T: Sym + Into<u32> + Default>(z: &[u8], s: usize, most: usize, rng: &mut Rng) -> (Vec<u8>, Result<Stop, Error>) {
        let mut inf = Inflater::new(super::timed::segs(z, s), 16).unwrap();
        let mut o = OutBuf { buf: vec![T::default(); WSIZE + most + OUT_SLACK], pos: WSIZE, valid_start: WSIZE, marker_bound: 0 };
        let mut got = Vec::new();
        loop {
            let keep = WSIZE.min(o.pos - o.valid_start);
            o.buf.copy_within(o.pos - keep..o.pos, WSIZE - keep);
            (o.valid_start, o.pos) = (WSIZE - keep, WSIZE);
            let stop = inf.run(&mut o, u64::MAX, WSIZE + 1 + rng.below(most));
            got.extend(o.buf[WSIZE..o.pos].iter().map(|&v| v.into() as u8));
            if stop != Ok(Stop::OutFull) {
                return (got, stop);
            }
        }
    }
    let mut rng = Rng(4711);
    for alphabet in [2usize, 6, 17, 60, 256] {
        // (The smaller numbers more often: codes of many lengths.)
        let data: Vec<u8> = (0..90_000).map(|_| (rng.below(alphabet).min(rng.below(alphabet)).min(rng.below(alphabet)) * 255 / (alphabet - 1)) as u8).collect();
        // Strategy 2 is literals alone; 0 has matches between them.
        for (strategy, mem) in [(2, 9), (2, 5), (0, 8), (0, 1), (2, 1)] {
            let mut z = vec![0x78, 0x9C];
            zl::Deflater::new(6, strategy, mem).run(&data, true, &mut z, None);
            for (s, most) in [(128, 700), (1000, 5), (1 << 16, 1 << 17)] {
                assert!(all::<u8>(&z, s, most, &mut rng) == (data.clone(), Ok(Stop::Done)), "{alphabet} {strategy} {mem}: bytes, segments of {s}");
                assert!(all::<u16>(&z, s, most, &mut rng) == (data.clone(), Ok(Stop::Done)), "{alphabet} {strategy} {mem}: symbols, segments of {s}");
            }
            for cut in 1..24 {
                let (got, end) = all::<u8>(&z[..z.len() - cut], 128, 700, &mut rng);
                assert_eq!(end, Err(Error::Truncated), "{alphabet} {strategy} {mem}, cut by {cut}");
                assert!(data.starts_with(&got) && got.len() + 24 * 8 * 258 > data.len());
            }
        }
    }
}

/// The system's zlib (system.rs) and our own loop, on one thread: the same
/// pixels, rows, answers and words for sound files, and for files cut short,
/// changed anywhere, with a wrong sum or with none.
#[cfg(unix)]
#[test]
fn the_systems_zlib_answers_as_our_loop_does() {
    if system::version().is_none() {
        assert!(!cfg!(target_os = "macos"), "macOS always has one");
        return;
    }
    let mut rng = Rng(77);
    let mut errors = std::collections::BTreeSet::new();
    let mut both = |file: &[u8], s: &Spec, what: &str| {
        let by = |inflate, serial_seg, chunk| {
            let knobs = Knobs { inflate, serial_seg, chunk, ..Knobs::default() };
            let r = run(file, s.w, s.h, [1, 2, 3], cpu::level(), 1, knobs, 0);
            let words = match r.code {
                Err(_) => crate::LAST_ERROR.with(|e| e.borrow().clone()),
                _ => String::new(),
            };
            (r.code, r.rows, words, tight(&r, s.w, r.rows as usize))
        };
        for (seg, chunk) in [(0, 0), (128, 300)] {
            let (own, system) = (by(1, seg, chunk), by(2, seg, chunk));
            assert!(own == system, "{what}, segments of {seg}: {:?} {} {:?}, the system's {:?} {} {:?}", own.0, own.1, own.2, system.0, system.1, system.2);
            errors.insert(own.2);
        }
    };
    for (n, deflate) in [(6, 0, 8), (1, 0, 1), (0, 0, 8), (9, 0, 9), (6, 4, 8), (6, 2, 8)].into_iter().enumerate() {
        for (ct, bd, interlace) in [(2, 8, false), (6, 16, true), (0, 1, false)] {
            let seed = n as u64 * 10 + bd as u64;
            let mut s = spec(61, 83, ct, bd, false, seed);
            (s.deflate, s.interlace) = (deflate, interlace);
            let file = make_png(&s, &samples(&s, seed), seed);
            both(&file, &s, "sound");
            for _ in 0..12 {
                let at = 41 + rng.below(file.len() - 41);
                both(&file[..at], &s, &format!("cut at {at}"));
            }
            for _ in 0..60 {
                // (the chunks stay whole: only the stream is damaged)
                let bad = restream(&file, 500, |z| {
                    for _ in 0..1 + rng.below(3) {
                        let at = 2 + rng.below(z.len() - 2);
                        z[at] ^= 1 << rng.below(8);
                    }
                });
                both(&bad, &s, "changed");
            }
            for cut in 1..6 {
                both(&restream(&file, 500, |z| z.truncate(z.len() - cut)), &s, "without its sum");
            }
            both(&restream(&file, 500, |z| z.extend_from_slice(&[7; 40])), &s, "with more behind it");
        }
    }
    assert!(errors.len() >= 3, "too few kinds of damage: {errors:?}");
}

// ---------------------------------------------------------------------------
// The rich road: all that the file holds (rich.rs)
// ---------------------------------------------------------------------------

/// By the book: every sample of the picture, RGB or RGBA; None when 8-bit
/// RGB holds all of it.
fn expected_rich(s: &Spec, px: &[u8]) -> Option<(rich::PngMore, Vec<u16>)> {
    let wide = s.bd == 16;
    let more = rich::PngMore { alpha: s.trns.is_some() || s.ct >= 4, sixteen: wide };
    let most = if wide { 0xFFFF } else { 255 };
    let mut out = Vec::new();
    for p in px.chunks_exact(s.spp()) {
        let v = |i: usize| if wide { u16::from_be_bytes([p[2 * i], p[2 * i + 1]]) } else { p[i] as u16 };
        let key = |n: usize| s.trns.as_ref().is_some_and(|t| (0..n).all(|i| u16::from_be_bytes([t[2 * i], t[2 * i + 1]]) == v(i)));
        let grey = if s.bd < 8 { v(0) * 255 / ((1 << s.bd) - 1) } else { v(0) };
        let four = match s.ct {
            0 => [grey, grey, grey, if key(1) { 0 } else { most }],
            2 => [v(0), v(1), v(2), if key(3) { 0 } else { most }],
            3 => {
                let c = |c: usize| s.palette.get(3 * p[0] as usize + c).copied().unwrap_or(0) as u16;
                [c(0), c(1), c(2), s.trns.as_ref().and_then(|t| t.get(p[0] as usize).copied()).unwrap_or(255) as u16]
            }
            4 => [v(0), v(0), v(0), v(1)],
            _ => [v(0), v(1), v(2), v(3)],
        };
        out.extend_from_slice(&four[..3 + more.alpha as usize]);
    }
    (more.alpha || wide).then_some((more, out))
}

/// Pixel (x, y) as stored, of w x h, in a picture turned as `turn` says.
fn turned(turn: usize, w: usize, h: usize, x: usize, y: usize) -> usize {
    let (x, y) = if turn & 1 != 0 { (w - 1 - x, y) } else { (x, y) };
    let (x, y) = if turn & 2 != 0 { (x, h - 1 - y) } else { (x, y) };
    if turn & 4 != 0 { x * h + y } else { y * w + x }
}

#[test]
fn every_format_keeps_all_it_holds() {
    let mut files = 0;
    for (n, (ct, bd)) in FORMATS.into_iter().enumerate() {
        for (trns, interlace) in [(false, false), (false, true), (true, false), (true, true)] {
            for (w, h) in [(1, 1), (5, 3), (3, 40), (67, 35)] {
                let seed = (n * 100 + w) as u64;
                let mut s = spec(w, h, ct, bd, trns && ct < 4, seed);
                s.interlace = interlace;
                let px = samples(&s, seed);
                let file = make_png(&s, &px, seed);
                let src = Source::Mem(file.as_ptr(), file.len());
                let want = expected_rich(&s, &px);
                let more = unsafe { rich::of_file(&src) }.unwrap_or_else(|_| panic!("no header"));
                assert_eq!(more, want.as_ref().map(|w| w.0), "{ct} {bd} {trns}");
                let Some((more, want)) = want else { continue };
                files += 1;
                let c = 3 + more.alpha as usize;
                for (turn, threads) in (0..8).flat_map(|t| [(t, 1), (t, 4)]) {
                    // Room for a pixel more on each side: nothing is written there.
                    let mut out = vec![0xC3C3u16; (w * h + 2) * 4];
                    let place = |x, y| turned(turn, w, h, x, y) as isize;
                    let (first, size) = (place(0, 0), more.size() as isize);
                    let job = Job {
                        out: unsafe { (out.as_mut_ptr() as *mut u8).offset((first + 1) * size) },
                        step: if w > 1 { place(1, 0) - first } else { 1 } * size,
                        stride: if h > 1 { place(0, 1) - first } else { 1 } * size,
                        width: w,
                        height: h,
                        page: [9; 3],
                        more: Some(more),
                        threads,
                        band_rows: 0,
                        watch: unsafe { Watch::new(std::ptr::null(), None, std::ptr::null_mut()) },
                        level: cpu::level(),
                        knobs: tiny_pieces(),
                    };
                    let done = unsafe { decode(&src, &job, &mut 0) }.map_err(|f| guard(|| Err(f)));
                    assert_eq!(done, Ok(true), "{ct} {bd} {trns} {interlace} {w} x {h} turn {turn}");
                    let bytes = unsafe { std::slice::from_raw_parts(out.as_ptr() as *const u8, out.len() * 2) };
                    let got = |at: usize| if more.sixteen { out[at] } else { bytes[at] as u16 };
                    let blank = if more.sixteen { 0xC3C3 } else { 0xC3 };
                    for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
                        let at = (place(x, y) as usize + 1) * c;
                        for k in 0..c {
                            assert_eq!(got(at + k), want[(y * w + x) * c + k], "{ct} {bd} {trns} {interlace} {w} x {h} turn {turn}: {x}, {y}");
                        }
                    }
                    assert!((0..c).all(|k| got(k) == blank && got((w * h + 1) * c + k) == blank), "written outside");
                }
            }
        }
    }
    // Of 15 formats, 9 only with a tRNS chunk, 6 without one too; 4 sizes.
    assert_eq!(files, (9 * 2 + 6 * 4) * 4);
}
