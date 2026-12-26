//! P6-F20a (PHASE6_DESIGN 6.3): the kinds whose readers fill one whole frame,
//! where that doesn't fit in the memory: held reduced, looked into, and saved,
//! with the pixels and the files of the whole picture; a cancel is quick; damaged
//! files end in what there is or in words. (`src/big/tests.rs` holds every
//! fixture's rows against the ordinary readers.)

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, extra, formats, Lost, Progress, Refusal, Request};
use dfv_engine::rich::{Picture, Samples};
use dfv_engine::{Budget, ErrorKind, Frame, How, RowSink, Store};

#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;
#[path = "common/tries.rs"]
mod tries;

const W: usize = 1501;
const H: usize = 4103;
const PLENTY: Budget = Budget { ram: 8 << 30, workers: 4 };
/// 18.5 MB of pixels don't fit in 60% of this.
const SHORT: Budget = Budget { ram: 20 << 20, workers: 3 };

/// `SHORT`, or just less than the pixels need: a few rows of a JPEG 2000 of a single
/// tile are made of the 500 around them, and a JPEG XR comes by 256.
fn short(name: &str) -> Budget {
    let ram = match name {
        // (Rows of four components.)
        "see_through.jp2" => 40 << 20,
        // (It keeps 1.4 bytes a pixel, and some rows of groups.)
        _ if name.ends_with(".jxl") => 38 << 20,
        _ if name.ends_with(".jp2") || name.ends_with(".jxr") => 32 << 20,
        _ => SHORT.ram,
    };
    Budget { ram, ..SHORT }
}

static NEVER: AtomicI32 = AtomicI32::new(0);
/// (Scratch files are counted, and cancels timed.)
static ONE: Mutex<()> = Mutex::new(());

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("dfv-big-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Folder(d)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Slopes, flat parts and noise.
fn picture() -> Vec<u8> {
    let mut v = Vec::with_capacity(W * H * 3);
    let mut x = 0x9E37_79B9u32;
    for y in 0..H {
        for c in 0..W {
            x = x.wrapping_mul(0x915F_77F5).wrapping_add(0x2C1B_3C6D);
            let n = if (c / 211 + y / 97) % 3 == 0 { x >> 27 } else { 0 };
            v.extend([(c * 200 / W) as u8 + n as u8, (y * 220 / H) as u8, ((c / 40 + y / 7) % 200) as u8 + (n / 2) as u8]);
        }
    }
    v
}

/// One value a pixel: the picture's green, of so many steps.
fn indices(px: &[u8], steps: usize) -> Vec<u8> {
    px.chunks_exact(3).enumerate().map(|(i, p)| ((p[1] as usize + (i % W) / 90 + p[2] as usize) % steps) as u8).collect()
}

fn le(values: &[u32], size: usize) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()[..size].to_vec()).collect()
}

fn be16(v: usize) -> [u8; 2] {
    (v as u16).to_be_bytes()
}

/// A BMP of `bits` bits with a palette; `rows`: what follows it, as `packed` says.
fn bmp(bits: usize, colours: usize, packed: u32, rows: &[u8]) -> Vec<u8> {
    bmp_of((W, H), bits, colours, packed, rows)
}

fn bmp_of((w, h): (usize, usize), bits: usize, colours: usize, packed: u32, rows: &[u8]) -> Vec<u8> {
    let start = 54 + colours * 4;
    let mut f = b"BM".to_vec();
    f.extend(le(&[(start + rows.len()) as u32, 0, start as u32, 40, w as u32, h as u32], 4));
    f.extend(le(&[1, bits as u32], 2));
    f.extend(le(&[packed, rows.len() as u32, 2835, 2835, colours as u32, 0], 4));
    f.extend((0..colours).flat_map(|i| [(i * 37) as u8, 255 - (i * 5) as u8, i as u8, 0]));
    f.extend(rows);
    f
}

/// Rows of indices of `bits` bits, the lowest first, each filled up to 4 bytes.
fn packed_rows(px: &[u8], bits: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for row in px.chunks_exact(W).rev() {
        let mut line = vec![0u8; (W * bits).div_ceil(32) * 4];
        for (x, &v) in row.iter().enumerate() {
            line[x * bits / 8] |= v << (8 - bits - x * bits % 8);
        }
        out.extend(line);
    }
    out
}

/// Runs of at most `most` equal values in `row`: (the value, how many).
fn runs(row: &[u8], most: usize) -> Vec<(u8, usize)> {
    let mut out: Vec<(u8, usize)> = Vec::new();
    for &v in row {
        match out.last_mut() {
            Some((was, n)) if *was == v && *n < most => *n += 1,
            _ => out.push((v, 1)),
        }
    }
    out
}

fn plane(px: &[u8], y: usize, c: usize) -> Vec<u8> {
    plane_of(px, W, y, c)
}

fn plane_of(px: &[u8], w: usize, y: usize, c: usize) -> Vec<u8> {
    px[y * w * 3..(y + 1) * w * 3].iter().skip(c).step_by(3).copied().collect()
}

/// PackBits, runs only.
fn packbits(row: &[u8]) -> Vec<u8> {
    runs(row, 128).into_iter().flat_map(|(v, n)| [(257 - n) as u8, v]).collect()
}

fn psd(px: &[u8], pack: bool) -> Vec<u8> {
    let mut f = b"8BPS\0\x01\0\0\0\0\0\0\0\x03".to_vec();
    f.extend((H as u32).to_be_bytes());
    f.extend((W as u32).to_be_bytes());
    f.extend([0, 8, 0, 3]);
    f.extend([0; 12]);
    f.extend(be16(pack as usize));
    let rows: Vec<Vec<u8>> = (0..3).flat_map(|c| (0..H).map(move |y| (y, c))).map(|(y, c)| plane(px, y, c)).collect();
    if pack {
        let rows: Vec<Vec<u8>> = rows.iter().map(|r| packbits(r)).collect();
        rows.iter().for_each(|r| f.extend(be16(r.len())));
        rows.iter().for_each(|r| f.extend(r));
    } else {
        rows.iter().for_each(|r| f.extend(r));
    }
    f
}

fn pcx_head(w: usize, h: usize, line: usize) -> Vec<u8> {
    let mut f = vec![10, 5, 1, 8];
    f.extend(le(&[0, 0, w as u32 - 1, h as u32 - 1, 72, 72], 2));
    f.resize(65, 0);
    f.push(3);
    f.extend(le(&[line as u32, 1], 2));
    f.resize(128, 0);
    f
}

/// Rows of `w` pixels, filled up to `line` bytes a colour.
fn pcx(px: &[u8], w: usize, line: usize) -> Vec<u8> {
    let h = px.len() / 3 / w;
    let mut f = pcx_head(w, h, line);
    for y in 0..h {
        for c in 0..3 {
            let mut row = plane_of(px, w, y, c);
            row.resize(line, row[w - 1]);
            f.extend(runs(&row, 63).into_iter().flat_map(|(v, n)| if n == 1 && v < 0xC0 { vec![v] } else { vec![0xC0 | n as u8, v] }));
        }
    }
    f
}

fn rgbe(px: &[u8], turned: bool) -> Vec<u8> {
    let mut f = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n".to_vec();
    f.extend(format!("{}Y {H} {}X {W}\n", if turned { '+' } else { '-' }, if turned { '-' } else { '+' }).bytes());
    for y in 0..H {
        f.extend([2, 2]);
        f.extend(be16(W));
        for c in 0..4 {
            let row = if c < 3 { plane(px, y, c) } else { (0..W).map(|x| 126 + (x / 300 + y / 500) as u8 % 5).collect() };
            f.extend(runs(&row, 127).into_iter().flat_map(|(v, n)| if n == 1 { [1, v] } else { [128 + n as u8, v] }));
        }
    }
    f
}

/// A DDS of so many bits a pixel, or of BC1 blocks.
fn dds(px: &[u8], blocks: bool) -> Vec<u8> {
    let mut f = b"DDS ".to_vec();
    f.extend(le(&[124, 0x1007, H as u32, W as u32, 0, 0, 0], 4));
    f.resize(76, 0);
    f.extend(le(&if blocks { [32, 4, u32::from_le_bytes(*b"DXT1"), 0, 0, 0, 0, 0] } else { [32, 0x41, 0, 32, 0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000] }, 4));
    f.extend(le(&[0x1000, 0, 0, 0, 0], 4));
    if blocks {
        for i in 0..W.div_ceil(4) * H.div_ceil(4) {
            f.extend(&px[i * 8..i * 8 + 8]);
        }
    } else {
        f.extend(px.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 255 - p[0] / 2]));
    }
    f
}

fn gif(px: &[u8], laced: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let colours: Vec<u8> = (0..128u32 * 3).map(|i| (i * 83) as u8).collect();
    let rows: Vec<usize> = if laced { [(0, 8), (4, 8), (2, 4), (1, 2)].into_iter().flat_map(|(y, k)| (y..H).step_by(k)).collect() } else { (0..H).collect() };
    let px = indices(px, 128);
    let buffer: Vec<u8> = rows.into_iter().flat_map(|y| px[y * W..(y + 1) * W].to_vec()).collect();
    let mut e = gif::Encoder::new(&mut out, W as u16, H as u16, &colours).unwrap();
    e.write_frame(&gif::Frame { width: W as u16, height: H as u16, interlaced: laced, buffer: buffer.into(), transparent: Some(3), ..Default::default() }).unwrap();
    drop(e);
    out
}

fn exr(px: &[u8], path: &Path, compression: exr::prelude::Compression, tiles: bool) {
    exr_of(px, (W, H), path, compression, tiles.then_some((96, 48)));
}

fn exr_of(px: &[u8], (w, h): (usize, usize), path: &Path, compression: exr::prelude::Compression, tiles: Option<(usize, usize)>) {
    use exr::prelude::*;
    let light = |v: u8| f16::from_f32((v as f32 / 200.0).powf(2.2));
    let layer = Layer::new(
        (w, h),
        LayerAttributes::named("light"),
        Encoding { compression, blocks: tiles.map_or(Blocks::ScanLines, |(w, h)| Blocks::Tiles(Vec2(w, h))), line_order: LineOrder::Increasing },
        SpecificChannels::rgb(|p: Vec2<usize>| {
            let at = (p.y() * w + p.x()) * 3;
            (light(px[at]), light(px[at + 1]), light(px[at + 2]))
        }),
    );
    Image::from_layer(layer).write().non_parallel().to_file(path).unwrap();
}

/// A JPEG of four inks, as libjpeg-turbo writes it.
fn inks(px: &[u8], w: usize, halved: bool, restart: bool) -> Vec<u8> {
    use std::ffi::{c_int, c_void};
    use turbojpeg_sys as tj;
    extern "C" {
        fn tj3Compress8(handle: *mut c_void, from: *const u8, w: c_int, pitch: c_int, h: c_int, format: c_int, to: *mut *mut u8, size: *mut usize) -> c_int;
    }
    let four: Vec<u8> = px.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255 - p[2] / 2]).collect();
    // SAFETY: a compressor of its own, rows of `w` pixels, and the buffer TurboJPEG makes, copied and freed.
    unsafe {
        let handle = tj::tj3Init(tj::TJINIT_TJINIT_COMPRESS as c_int);
        let samp = if halved { tj::TJSAMP_TJSAMP_420 } else { tj::TJSAMP_TJSAMP_444 };
        for (name, value) in [(tj::TJPARAM_TJPARAM_QUALITY, 88), (tj::TJPARAM_TJPARAM_SUBSAMP, samp as c_int), (tj::TJPARAM_TJPARAM_RESTARTBLOCKS, if restart { 50 } else { 0 })] {
            assert_eq!(tj::tj3Set(handle, name as c_int, value), 0);
        }
        let (mut out, mut size) = (std::ptr::null_mut(), 0usize);
        assert_eq!(tj3Compress8(handle, four.as_ptr(), w as c_int, 0, (px.len() / 3 / w) as c_int, tj::TJPF_TJPF_CMYK as c_int, &mut out, &mut size), 0);
        let file = std::slice::from_raw_parts(out, size).to_vec();
        tj::tj3Free(out.cast());
        tj::tj3Destroy(handle);
        file
    }
}

/// `file`, a JPEG, saying that it is stored turned.
fn turned(file: &[u8], turn: u8) -> Vec<u8> {
    let mut f = file[..2].to_vec();
    f.extend(b"\xFF\xE1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0");
    f.extend([turn, 0, 0, 0, 0, 0, 0, 0]);
    f.extend(&file[2..]);
    f
}

/// How a TIFF of ours is laid out.
#[derive(Clone, Copy)]
struct Tiff {
    /// Four inks, or red, green and blue.
    inks: bool,
    /// Another channel, whose meaning isn't told.
    more: bool,
    /// Every channel by itself.
    planes: bool,
    /// 1 none, 8 deflate (not packed any smaller), 32773 PackBits.
    packing: u32,
    /// The size of a strip or, less wide than the picture, of a tile.
    piece: (usize, usize),
    turn: u32,
}

/// `bytes` as a zlib stream that packs nothing.
fn zlib(bytes: &[u8]) -> Vec<u8> {
    let mut f = vec![0x78, 1];
    let n = bytes.chunks(65535).len();
    for (i, part) in bytes.chunks(65535).enumerate() {
        f.push((i + 1 == n) as u8);
        f.extend(le(&[part.len() as u32, !(part.len() as u32) & 0xFFFF], 2));
        f.extend(part);
    }
    let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), &v| ((a + v as u32) % 65521, (b + a + v as u32) % 65521));
    f.extend((b << 16 | a).to_be_bytes());
    f
}

fn tiff(px: &[u8], t: Tiff) -> Vec<u8> {
    let n = 3 + t.inks as usize + t.more as usize;
    let samples: Vec<[u8; 5]> = px.chunks_exact(3).map(|p| [p[0], p[1], p[2], p[2] / 2, p[0] ^ p[1]]).collect();
    let tiled = t.piece.0 < W;
    let mut f = b"II*\0\0\0\0\0".to_vec();
    let (mut at, mut len) = (Vec::new(), Vec::new());
    let of = |c: usize| if t.planes { c..c + 1 } else { 0..n };
    for c in 0..if t.planes { n } else { 1 } {
        for y in (0..H).step_by(t.piece.1) {
            for x in (0..W).step_by(t.piece.0) {
                let rows = if tiled { t.piece.1 } else { t.piece.1.min(H - y) };
                let row = |r: usize| {
                    let pixel = |i: usize| if i < W && r < H { &samples[r * W + i][of(c)] } else { &[0; 5][of(c)] };
                    (x..x + t.piece.0).flat_map(pixel).copied().collect::<Vec<u8>>()
                };
                let lines = (y..y + rows).map(row);
                let packed = match t.packing {
                    1 => lines.flatten().collect(),
                    8 => zlib(&lines.flatten().collect::<Vec<u8>>()),
                    _ => lines.flat_map(|row| packbits(&row)).collect::<Vec<u8>>(),
                };
                at.push(f.len() as u32);
                len.push(packed.len() as u32);
                f.extend(packed);
            }
        }
    }
    f.resize(f.len().next_multiple_of(4), 0);
    let mut tags: Vec<(u32, u32, Vec<u32>)> = vec![
        (256, 4, vec![W as u32]),
        (257, 4, vec![H as u32]),
        (258, 3, vec![8; n]),
        (259, 3, vec![t.packing]),
        (262, 3, vec![if t.inks { 5 } else { 2 }]),
        (274, 3, vec![t.turn]),
        (277, 3, vec![n as u32]),
        (284, 3, vec![1 + t.planes as u32]),
    ];
    if t.more {
        tags.push((338, 3, vec![0]));
    }
    if tiled {
        tags.extend([(322, 4, vec![t.piece.0 as u32]), (323, 4, vec![t.piece.1 as u32]), (324, 4, at), (325, 4, len)]);
    } else {
        tags.extend([(273, 4, at), (278, 4, vec![t.piece.1 as u32]), (279, 4, len)]);
    }
    tags.sort();
    let mut list = le(&[tags.len() as u32], 2);
    for (tag, kind, values) in &tags {
        let size = if *kind == 3 { 2 } else { 4 };
        let mut bytes = le(values, size);
        if bytes.len() > 4 {
            let far = f.len() as u32;
            bytes.resize(bytes.len().next_multiple_of(4), 0);
            f.extend(&bytes);
            bytes = far.to_le_bytes().to_vec();
        }
        bytes.resize(4, 0);
        list.extend(le(&[*tag, *kind], 2));
        list.extend(le(&[values.len() as u32], 4));
        list.extend(bytes);
    }
    let first = f.len() as u32;
    f[4..8].copy_from_slice(&first.to_le_bytes());
    f.extend(list);
    f.extend([0; 4]);
    f
}

/// One file of every kind, and of every way its rows are found.
fn sources(d: &Path) -> Vec<(String, PathBuf)> {
    let px = picture();
    let mut all = Vec::new();
    let mut put = |name: &str, bytes: &[u8]| {
        fs::write(d.join(name), bytes).unwrap();
        all.push((name.to_string(), d.join(name)));
    };
    let head = |magic: &str, most: &str| format!("{magic}\n{W} {H}\n{most}").into_bytes();
    put("rgb.ppm", &[head("P6", "255\n"), px.clone()].concat());
    put("bits.pbm", &[head("P4", ""), packed_rows(&indices(&px, 2), 1).chunks_exact(W.div_ceil(32) * 4).rev().flat_map(|r| r[..W.div_ceil(8)].to_vec()).collect()].concat());
    let text: Vec<String> = indices(&px, 200).chunks(W).map(|r| r.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ")).collect();
    put("text.pgm", &[head("P2", "255\n"), text.join("\n").into_bytes()].concat());
    put("deep.pgm", &[head("P5", "65535\n"), px.chunks_exact(3).flat_map(|p| [p[0], p[2]]).collect()].concat());
    put("index.bmp", &bmp(8, 256, 0, &packed_rows(&indices(&px, 256), 8)));
    put("sixteen.bmp", &bmp(4, 16, 0, &packed_rows(&indices(&px, 16), 4)));
    put("bits.bmp", &bmp(1, 2, 0, &packed_rows(&indices(&px, 2), 1)));
    let mut rle: Vec<u8> = Vec::new();
    for row in indices(&px, 250).chunks_exact(W).rev() {
        rle.extend(runs(row, 255).into_iter().flat_map(|(v, n)| [n as u8, v]));
        rle.extend([0, 0]);
    }
    rle.extend([0, 1]);
    put("runs.bmp", &bmp(8, 256, 1, &rle));
    put("planes.psd", &psd(&px, false));
    put("packed.psd", &psd(&px, true));
    // (All to the end; its length isn't told.)
    let mut no_size = bmp(8, 256, 1, &rle);
    no_size[34..38].fill(0);
    put("runs_unsized.bmp", &no_size);
    put("runs.pcx", &pcx(&px, W, W + 1));
    put("filled_up.pcx", &pcx(&px, W, W.next_multiple_of(16)));
    put("light.hdr", &rgbe(&px, false));
    put("light_turned.hdr", &rgbe(&px, true));
    put("pixels.dds", &dds(&px, false));
    put("blocks.dds", &dds(&px, true));
    put("rows.gif", &gif(&px, false));
    put("laced.gif", &gif(&px, true));
    put("inks.jpg", &inks(&px, W, false, true));
    put("inks_halved.jpg", &inks(&px, W, true, false));
    put("inks_turned.jpg", &turned(&inks(&px, W, true, true), 6));
    let strips = Tiff { inks: true, more: false, planes: false, packing: 1, piece: (W, 16), turn: 1 };
    let all_in_one = Tiff { piece: (W, H), ..strips };
    put("inks.tif", &tiff(&px, strips));
    put("inks_turned.tif", &tiff(&px, Tiff { turn: 6, ..strips }));
    put("inks_one_strip.tif", &tiff(&px, all_in_one));
    put("inks_tall.tif", &tiff(&px, Tiff { packing: 8, ..all_in_one }));
    put("inks_tiles.tif", &tiff(&px, Tiff { packing: 8, piece: (256, 64), ..strips }));
    put("inks_planes.tif", &tiff(&px, Tiff { planes: true, packing: 32773, piece: (W, 24), ..strips }));
    put("planes_one_strip.tif", &tiff(&px, Tiff { inks: false, planes: true, ..all_in_one }));
    put("planes_tall.tif", &tiff(&px, Tiff { inks: false, planes: true, packing: 32773, ..all_in_one }));
    // (Those that only `whole.rs` reads when they fit.)
    let tiles = Tiff { planes: true, packing: 8, piece: (256, 64), ..strips };
    put("rest_tiles.tif", &tiff(&px, Tiff { inks: false, ..tiles }));
    put("rest_tiles_inks.tif", &tiff(&px, tiles));
    put("rest_tiles_plain.tif", &tiff(&px, Tiff { inks: false, more: true, packing: 1, ..tiles }));
    put("rest_five.tif", &tiff(&px, Tiff { more: true, ..strips }));
    put("rest_five_tall.tif", &tiff(&px, Tiff { more: true, packing: 8, ..all_in_one }));
    put("rest_five_planes.tif", &tiff(&px, Tiff { more: true, planes: true, packing: 32773, piece: (W, 24), ..strips }));
    put("rest_four.tif", &tiff(&px, Tiff { inks: false, more: true, planes: true, ..strips }));
    put("rest_four_tall.tif", &tiff(&px, Tiff { inks: false, more: true, planes: true, packing: 8, ..all_in_one }));
    let page = extra::Page { threads: 4, ..extra::Page::new(extra::Pixels::Plain(View { data: &px, stride: W * 3, w: W as u32, h: H as u32 })) };
    for key in ["qoi", "tga", "pam", "pfm", "jls"] {
        let path = d.join(format!("own.{key}"));
        extra::save(&path, key, &page).unwrap();
        all.push((format!("own.{key}"), path));
    }
    // The same with an opacity of its own for every pixel.
    let samples = Samples::U8(px.chunks_exact(3).flat_map(|p| [p[0], p[1], p[2], 255 - p[0] / 2]).collect());
    let seen_through = Picture { width: W as u32, height: H as u32, alpha: true, samples };
    let page = extra::Page { threads: 4, ..extra::Page::new(extra::Pixels::Rich(&seen_through)) };
    for key in ["qoi", "tga", "pam"] {
        let path = d.join(format!("see_through.{key}"));
        extra::save(&path, key, &page).unwrap();
        all.push((format!("see_through.{key}"), path));
    }
    // A TGA packed from its foot up, its runs going on in the next row.
    let mut tga = vec![0, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    tga.extend(le(&[W as u32, H as u32], 2));
    tga.extend([24, 0]);
    let bgr: Vec<[u8; 3]> = px.chunks_exact(3).map(|p| [p[2] / 8, p[1] / 8, p[0] / 8]).collect();
    let mut i = 0;
    while i < bgr.len() {
        let same = bgr[i..].iter().take(128).take_while(|p| **p == bgr[i]).count();
        if same > 1 {
            tga.push(127 + same as u8);
            tga.extend(bgr[i]);
            i += same;
        } else {
            let n = 100.min(bgr.len() - i);
            tga.push(n as u8 - 1);
            tga.extend(bgr[i..i + n].iter().flatten());
            i += n;
        }
    }
    for (from, name, lossless) in [("rgb.ppm", "lossy", false), ("rgb.ppm", "lossless", true), ("see_through.tga", "see_through", false)] {
        for key in &["webp", "jxr", "jp2", "jxl"] {
            let path = d.join(format!("{name}.{key}"));
            save(&d.join(from), PLENTY, &Request { lossless, quality: Some(80), ..request(key) }, &path, &NEVER).unwrap();
            all.push((format!("{name}.{key}"), path));
        }
    }
    fs::write(d.join("runs.tga"), tga).unwrap();
    all.push(("runs.tga".into(), d.join("runs.tga")));
    for (name, compression, tiles) in [("zip.exr", exr::prelude::Compression::ZIP16, false), ("rle_tiles.exr", exr::prelude::Compression::RLE, true)] {
        exr(&px, &d.join(name), compression, tiles);
        all.push((name.into(), d.join(name)));
    }
    all
}

fn whole(path: &Path) -> (Store, Frame) {
    let store = Store::open(path, PLENTY).unwrap_or_else(|e| panic!("{}: {e:?}", path.display()));
    let (frame, outcome) = store.load_frame().unwrap();
    assert!(outcome.warning.is_none(), "{}: {:?}", path.display(), outcome.warning);
    (store, frame)
}

/// Rows of `frame` as the file stores them, where it is turned a quarter (6).
fn stored(frame: &mut Frame, turn: bool) -> (usize, usize, Vec<u8>) {
    let (w, h, px) = (frame.width() as usize, frame.height() as usize, frame.rows());
    if !turn {
        return (w, h, px.to_vec());
    }
    let mut out = Vec::with_capacity(px.len());
    for y in 0..w {
        for x in 0..h {
            let at = (x * w + w - 1 - y) * 3;
            out.extend(&px[at..at + 3]);
        }
    }
    (h, w, out)
}

#[test]
fn held_reduced_they_are_the_same_pictures() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("held");
    for (name, path) in sources(&d.0) {
        let (plain, mut frame) = whole(&path);
        let (w, h, px) = stored(&mut frame, name.starts_with("inks_turned"));
        assert_eq!((w, h), (W, H), "{name}");
        // (In 40 MB all of it fits, with its levels.)
        let budget = Budget { ram: short(&name).ram.min(38 << 20), ..SHORT };
        let store = Store::open_held(&path, budget).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let (now, was) = (store.header(), plain.header());
        assert_eq!((now.bits, now.grey, &now.icc, now.ppi), (was.bits, was.grey, &was.icc, was.ppi), "{name}");
        // (Another reader's word, or that it is read whole.)
        assert!(now.how == was.how || name.starts_with("rest_"), "{name}: {} and {}", now.how, was.how);
        assert_eq!(now.alpha, was.alpha, "{name}");
        assert!(now.alpha || !name.starts_with("see_through"), "{name}");
        let top = now.top as u32;
        assert!(top > 0, "{name}");
        let mut held = store.frame().unwrap();
        store.load(&held).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(store.status().error().is_none() && store.status().bands_left() == 0, "{name}");
        let mut full = Frame::new(W as u32, H as u32).unwrap();
        full.put(0, &px, W * 3).unwrap();
        let levels = full.build_levels(top).unwrap();
        assert!(held.rows() == &levels[top as usize - 1].data[..], "{name}: level {top}");
        // Level 0 again, a region at a time, the last rows first.
        let reader = store.region_reader().unwrap_or_else(|e| panic!("{name}: {e:?}"));
        for (x0, y0, x1, y1) in [(700, H - 300, W, H), (0, 0, 300, 200), (17, 1130, 1311, 1131), (3, 500, 900, 1500)] {
            let got = reader.read(x0 as u32, y0 as u32, x1 as u32, y1 as u32, &NEVER, 3).unwrap();
            let want: Vec<u8> = (y0..y1).flat_map(|y| px[(y * W + x0) * 3..(y * W + x1) * 3].to_vec()).collect();
            assert!(got == want, "{name}: region ({x0}, {y0}) to ({x1}, {y1})");
        }
        // Cancelled before it starts.
        assert!(reader.read(0, 0, 99, 99, &AtomicI32::new(1), 3).is_err(), "{name}");
    }
}

/// Between too little memory for the picture and enough for the picture and all that its
/// ordinary reader holds there was a gap, where a JPEG 2000 of 130 to 290 megapixels was
/// refused on a PC of 2 GB, and larger ones weren't.
#[test]
fn no_size_is_left_out_between_whole_and_by_rows() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("between");
    for (name, path) in sources(&d.0) {
        let (_, mut frame) = whole(&path);
        // (The picture with its levels fits from 41 MB on.)
        for mb in [32, 36, 42, 46, 54, 66, 90, 130].into_iter().filter(|mb| mb << 20 >= short(&name).ram) {
            let budget = Budget { ram: mb << 20, workers: 3 };
            let store = Store::open_held(&path, budget).unwrap_or_else(|e| panic!("{name} in {mb} MB: {e:?}"));
            assert_eq!(store.header().top == 0, mb > 40, "{name} in {mb} MB");
            if let Err(e) = Store::open_to_save(&path, budget, How::default()) {
                panic!("{name} in {mb} MB, to save: {e:?}");
            }
            if mb < 40 || mb > 66 {
                continue;
            }
            let mut held = store.frame().unwrap();
            store.load(&held).unwrap_or_else(|e| panic!("{name} in {mb} MB: {e:?}"));
            assert!(held.rows() == frame.rows(), "{name} in {mb} MB: other pixels");
        }
    }
    assert_eq!(scratch_files(), 0);
}

fn request(key: &str) -> Request {
    Request { threads: 4, ..Request::new(formats::save(key).unwrap()) }
}

fn save(from: &Path, budget: Budget, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<export::Saved, Refusal> {
    let store = Arc::new(Store::open_to_save(from, budget, How::default()).unwrap_or_else(|e| panic!("{}: {e:?}", from.display())));
    export::save(&store, req, out, cancel)
}

fn scratch_files() -> usize {
    let ours = format!("dfv-reduced-{}-", std::process::id());
    fs::read_dir(std::env::temp_dir()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&ours)).count()
}

#[test]
fn saved_they_are_the_same_files() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("saved");
    let sources = sources(&d.0);
    let shapes: [(&str, Request); 4] = [
        ("whole", request("png")),
        ("cut out", Request { box_: Some([900.0, 2800.0, 801.0, 703.0]), ..request("png") }),
        ("a quarter turn", Request { box_: Some([750.0, 2050.0, 1401.0, 1303.0]), angle: 90.0, ..request("png") }),
        ("smaller", Request { out_size: Some((300, 820)), ..request("png") }),
    ];
    let (mut roads, mut richer) = (std::collections::BTreeMap::new(), Vec::new());
    for (i, (name, from)) in sources.iter().enumerate() {
        for (j, (shape, how)) in shapes.iter().enumerate() {
            // (Every writer has its turn; what comes before it is the same for all.)
            let more = ["jpeg", "tiff", "bmp", "ppm", "tga", "qoi"][(i + j) % 6];
            for key in &["png", more][(j > 0) as usize..] {
                let what = format!("{name}, {shape}, {key}");
                let (a, b) = (d.0.join("a.out"), d.0.join("b.out"));
                let req = Request { fmt: formats::save(key).unwrap(), ..how.clone() };
                // (The pixels wanted as well, as 8-bit RGB: so it goes the plain road.)
                let plain = Request { dump_pixels: Some(d.0.join("a.rgb")), ..req.clone() };
                let whole = save(from, PLENTY, &plain, &a, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                let saved = save(from, short(name), &req, &b, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                assert!(whole.lost.iter().all(|l| saved.lost.contains(l)), "{what}: {:?} {:?}", whole.lost, saved.lost);
                assert!(saved.lost.contains(&Lost::Transparency) || !name.starts_with("see_through"), "{what}: {:?}", saved.lost);
                // What a PNG would have had of it in more memory is lost for want of that, and it says so.
                if j == 0 && *key == "png" && Store::open_to_save(from, PLENTY, How::default()).unwrap().header().more.is_some() {
                    assert!(saved.lost.iter().any(|l| matches!(l, Lost::Memory(_))), "{what}: {:?}", saved.lost);
                    richer.push(name.rsplit('.').next().unwrap().to_owned());
                }
                assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{what}: another file");
                *roads.entry(format!("{:?}", saved.phases.road)).or_insert(0) += 1;
            }
        }
    }
    println!("by road: {roads:?}; richer: {richer:?}");
    assert!(["jp2", "jxr"].iter().all(|kind| richer.iter().any(|r| r == kind)), "{richer:?}");
    assert!(roads["Parts"] > 40 && roads["Scratch"] > 5, "{roads:?}");
    assert_eq!(scratch_files(), 0);
}

const SOON: Duration = Duration::from_millis(100);

#[test]
fn a_cancel_is_quick() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("cancel");
    let mut slowest = (Duration::ZERO, String::new());
    for (name, from) in sources(&d.0) {
        for share in [0.02, 0.5] {
            let out = d.0.join("out.bmp");
            let took = tries::within(&format!("{name} at {share}"), SOON, 3, || {
                let (cancel, when) = (Arc::new(AtomicI32::new(0)), Arc::new(Mutex::new(None)));
                let (c, w) = (Arc::clone(&cancel), Arc::clone(&when));
                let progress = Progress::telling(move |x| {
                    if x >= share {
                        w.lock().unwrap().get_or_insert_with(Instant::now);
                        c.store(1, Ordering::Release);
                    }
                });
                let req = Request { progress: Some(Arc::new(progress)), ..request("bmp") };
                match save(&from, short(&name), &req, &out, &cancel) {
                    Err(Refusal::Cancelled) => Some(when.lock().unwrap().unwrap().elapsed()),
                    Ok(_) => None,
                    Err(e) => panic!("{name} at {share}: {e:?}"),
                }
            });
            if let Some(t) = took {
                slowest = slowest.max((t, format!("{name} at {share}")));
            }
        }
    }
    println!("the slowest: {slowest:?}");
    assert!(slowest.0 > Duration::ZERO, "none came in time");
}

/// Cut and changed files: an end, in what there is or in words, and no panic.
#[test]
fn damaged_files_end() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("damaged");
    let (mut shown, mut said, mut refused) = (0, 0, 0);
    let mut slowest = (Duration::ZERO, String::new());
    let mut x = 0x2545_F491u32;
    let mut next = |n: usize| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as usize % n
    };
    for (name, path) in sources(&d.0) {
        let file = fs::read(&path).unwrap();
        for i in 0..14 {
            let mut hurt = file.clone();
            match i {
                0..=3 => hurt.truncate([file.len() - 1, file.len() * 2 / 3, file.len() / 9, 90][i]),
                // The header, or (mostly) what follows.
                4..=7 => {
                    let at = next(128.min(file.len()));
                    hurt[at] = next(256) as u8;
                }
                _ => {
                    for _ in 0..1 << (i - 7) {
                        let at = next(file.len());
                        hurt[at] ^= 1 << next(8);
                    }
                }
            }
            let path = d.0.join(format!("hurt_{name}"));
            fs::write(&path, hurt).unwrap();
            let mut end = 0;
            let took = tries::within(&format!("{name} {i}"), Duration::from_secs(20), 3, || {
                let started = Instant::now();
                let opened = Store::open_held(&path, short(&name));
                let loaded = opened.as_ref().map(|store| store.load(&store.frame().unwrap()));
                let took = started.elapsed();
                let why = match &loaded {
                    Ok(Ok(_)) => return Some(took),
                    Ok(Err(e)) => e,
                    Err(e) => *e,
                };
                assert!(!why.reason.is_empty() && why.kind != ErrorKind::Internal, "{name} {i}: {why:?}");
                end = if loaded.is_ok() { 1 } else { 2 };
                Some(took)
            });
            *[&mut shown, &mut said, &mut refused][end] += 1;
            slowest = slowest.max((took.unwrap(), format!("{name} {i}")));
            fs::remove_file(&path).unwrap();
        }
    }
    println!("{shown} shown, {said} damaged, {refused} refused; the slowest: {slowest:?}");
    assert!(shown > 100);
}

/// A file of a few bytes that says it holds a picture of this size.
fn claims(kind: &str, w: usize, h: usize) -> Vec<u8> {
    let (side, sides) = (|v: usize| (v as u32).to_be_bytes(), le(&[w as u32, h as u32], 2));
    match kind {
        "qoi" => [&b"qoif"[..], &side(w), &side(h), b"\x03\0\xFE\x01\x02\x03", &[0; 7], &[1]].concat(),
        "gif" => [&b"GIF89a"[..], &sides, b"\x80\0\0\0\0\0\xFF\xFF\xFF,\0\0\0\0", &sides, b"\0\x02\x02\x44\x01\0;"].concat(),
        "bmp" => bmp_of((w, h), 8, 256, 1, &[5, 1, 0, 0, 0, 1]),
        // Down by 255 rows at a time.
        "bmp, skips" => bmp_of((w, h), 8, 256, 1, &[0, 2, 0, 255].repeat(h / 255 + 1)),
        "pcx" => [pcx_head(w, h, w.next_multiple_of(2)), vec![255; 18]].concat(),
        "tga" => [vec![0, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0], sides, vec![24, 0], [255, 1, 2, 3].repeat(w / 128 + 1)].concat(),
        "hdr" => [format!("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y {h} +X {w}\n").into_bytes(), vec![9; w * 4]].concat(),
        "jls" => {
            let mut f = b"\xFF\xD8\xFF\xF7\0\x0B\x08".to_vec();
            f.extend([be16(h), be16(w)].concat());
            f.extend(b"\x01\x01\x11\0\xFF\xDA\0\x08\x01\x01\0\0\0\0\xFF\x7F\xFF\x7F\xFF\xD9");
            f
        }
        "ppm, text" => [format!("P3\n{w} {h}\n9\n").into_bytes(), b"1 ".repeat(w * 3)].concat(),
        "jpeg, inks" => {
            let mut f = inks(&[7; 3 * 16 * 16], 16, true, false);
            let at = f.windows(2).position(|m| m == [0xFF, 0xC0]).unwrap() + 5;
            f[at..at + 4].copy_from_slice(&[be16(h), be16(w)].concat());
            f
        }
        _ => unreachable!(),
    }
}

/// A picture of billions of pixels in a file of next to nothing is refused at once,
/// not worked through. (65,000 x 65,000 in a QOI of 26 bytes took 80 s and 13 GB
/// of the disk.)
#[test]
fn a_few_bytes_are_no_huge_picture() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("claims");
    let budget = Budget { ram: 1100 << 20, workers: 3 };
    let kinds = ["qoi", "gif", "bmp", "bmp, skips", "pcx", "tga", "hdr", "jls", "ppm, text", "jpeg, inks"];
    for (kind, (w, h)) in kinds.map(|k| (k, (65000, 65000))).into_iter().chain([("bmp", (800_000, 600_000)), ("qoi", (3000, 4_000_000))]) {
        let path = d.0.join(format!("claims.{}", kind.split(',').next().unwrap()));
        fs::write(&path, claims(kind, w, h)).unwrap();
        tries::within(kind, Duration::from_secs(1), 1, || {
            let started = Instant::now();
            let opened = [Store::open_held(&path, budget), Store::open_to_save(&path, budget, How::default())];
            let took = started.elapsed();
            for opened in opened {
                let e = opened.err().unwrap_or_else(|| panic!("{kind}, {w} x {h}: opened"));
                assert!(e.reason.contains("far too small to hold that many pixels"), "{kind}, {w} x {h}: {e:?}");
            }
            Some(took)
        });
        assert_eq!(scratch_files(), 0, "{kind}");
    }
}

/// And one that is all there, as small as its packing makes it, isn't taken for one.
#[test]
fn one_colour_takes_few_bytes() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("flat");
    let (w, h) = (9000usize, 4000usize);
    let ends = |at: usize, most: usize| (0..at.div_ceil(most)).map(move |i| most.min(at - i * most));
    let mut qoi = [&b"qoif"[..], &(w as u32).to_be_bytes(), &(h as u32).to_be_bytes(), b"\x03\0\xFE\x07\x07\x07"].concat();
    qoi.extend(ends(w * h - 1, 62).map(|n| 0xC0 | (n - 1) as u8));
    qoi.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    let row: Vec<u8> = ends(w, 255).flat_map(|n| [n as u8, 7]).chain([0, 0]).collect();
    let mut grey = pcx_head(w, h, w);
    grey[65] = 1;
    grey.extend(ends(w, 63).flat_map(|n| [0xC0 | n as u8, 7]).collect::<Vec<u8>>().repeat(h));
    let mut hdr = format!("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y {h} +X {w}\n").into_bytes();
    let line: Vec<u8> = [2, 2].into_iter().chain(be16(w)).chain((0..4).flat_map(|_| ends(w, 127).flat_map(|n| [128 + n as u8, 7]))).collect();
    hdr.extend(line.repeat(h));
    let mut tga = vec![0, 0, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    tga.extend(le(&[w as u32, h as u32], 2));
    tga.extend([8, 0]);
    tga.extend(ends(w * h, 128).flat_map(|n| [127 + n as u8, 7]));
    let mut gif = Vec::new();
    let mut e = gif::Encoder::new(&mut gif, w as u16, h as u16, &[7; 6]).unwrap();
    e.write_frame(&gif::Frame { width: w as u16, height: h as u16, buffer: vec![1; w * h].into(), ..Default::default() }).unwrap();
    drop(e);
    let jls = d.0.join("flat.jls");
    let px = vec![7; w * h * 3];
    let page = extra::Page::new(extra::Pixels::Plain(View { data: &px, stride: w * 3, w: w as u32, h: h as u32 }));
    extra::save(&jls, "jls", &page).unwrap();
    let files = [
        ("flat.jls", fs::read(&jls).unwrap()),
        ("flat.qoi", qoi),
        ("flat.bmp", bmp_of((w, h), 8, 256, 1, &[row.repeat(h), vec![0, 1]].concat())),
        // (No colour at all, but the ends of the rows.)
        ("blank.bmp", bmp_of((w, h), 8, 256, 1, &[0, 0].repeat(h))),
        ("flat.pcx", grey),
        ("flat.hdr", hdr),
        ("flat.tga", tga),
        ("flat.gif", gif),
        ("flat.pbm", [format!("P1\n{w} {h}\n").into_bytes(), vec![b'1'; w * h]].concat()),
        ("flat.jpg", inks(&px, w, true, false)),
    ];
    for (name, bytes) in files {
        let path = d.0.join(name);
        fs::write(&path, &bytes).unwrap();
        let store = Store::open_held(&path, Budget { ram: 80 << 20, workers: 3 }).unwrap_or_else(|e| panic!("{name}, {} bytes: {e:?}", bytes.len()));
        assert!(store.header().top > 0, "{name}");
        let mut held = store.frame().unwrap();
        store.load(&held).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let px = held.rows();
        assert!(px.chunks_exact(3).all(|p| p == &px[..3]), "{name}");
    }
}

/// PCX with rows filled up to 4, 16 or more bytes: Pillow takes them for shorter.
#[test]
fn a_pcx_is_read_with_the_rows_it_says_it_has() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("pcx");
    let path = d.0.join("rows.pcx");
    let mut x = 1u32;
    // (In noise of 321 pixels in rows of 336 no run goes over the end of what Pillow
    // takes for a row: it says nothing.)
    for (w, line) in [(321, 322), (321, 324), (321, 336), (321, 400), (500, 512)] {
        let noise: Vec<u8> = (0..w * 3000 * 3)
            .map(|_| {
                x = x.wrapping_mul(0x915F_77F5).wrapping_add(0x2C1B_3C6D);
                (x >> 24) as u8
            })
            .collect();
        fs::write(&path, pcx(&noise, w, line)).unwrap();
        let (_, mut frame) = whole(&path);
        assert!(frame.rows() == noise, "{w} in {line}: with memory for it");
        let store = Store::open_held(&path, Budget { ram: 4 << 20, workers: 3 }).unwrap();
        assert!(store.header().top > 0);
        assert_eq!(store.header().how, if line == w + 1 { "PCX via Pillow" } else { "PCX via imagecodecs" });
        let got = store.region_reader().unwrap().read(0, 0, w as u32, 3000, &NEVER, 3).unwrap();
        assert!(got == noise, "{w} in {line}: a few rows at a time");
    }
    // Cut off: what there is, and that it was.
    let file = fs::read(&path).unwrap();
    fs::write(&path, &file[..file.len() / 2]).unwrap();
    let store = Store::open(&path, PLENTY).unwrap();
    assert_eq!(store.load_frame().unwrap().1.warning.as_deref(), Some(dfv_engine::messages::INCOMPLETE));
}

/// An OpenEXR of `w` x `h`, half RGB, in blocks or in tiles of this size, whose
/// blocks are nothing.
fn exr_claims(w: usize, h: usize, compression: u8, tile: Option<(usize, usize)>) -> Vec<u8> {
    let mut f = b"\x76\x2F\x31\x01\x02".to_vec();
    f.extend([if tile.is_some() { 2 } else { 0 }, 0, 0]);
    let mut put = |name: &str, kind: &str, value: &[u8]| {
        f.extend(format!("{name}\0{kind}\0").bytes());
        f.extend(le(&[value.len() as u32], 4));
        f.extend(value);
    };
    let window = le(&[0, 0, w as u32 - 1, h as u32 - 1], 4);
    let one = 1f32.to_le_bytes();
    put("channels", "chlist", &[b"B", b"G", b"R"].iter().flat_map(|c| [&c[..], &[0], &le(&[1, 0, 1, 1], 4)].concat()).chain([0]).collect::<Vec<u8>>());
    put("compression", "compression", &[compression]);
    put("dataWindow", "box2i", &window);
    put("displayWindow", "box2i", &window);
    put("lineOrder", "lineOrder", &[0]);
    put("pixelAspectRatio", "float", &one);
    put("screenWindowCenter", "v2f", &[0; 8]);
    put("screenWindowWidth", "float", &one);
    if let Some((w, h)) = tile {
        put("tiles", "tiledesc", &[le(&[w as u32, h as u32], 4), vec![0]].concat());
    }
    f.push(0);
    let first = f.len() as u32 + 8 * 8;
    (0..8).for_each(|_| f.extend(le(&[first, 0], 4)));
    f.extend(le(&[0; 5], 4));
    f.resize(f.len() + 64, 0);
    f
}

const CHILD: &str = "DFV_TEST_BIG_ROOM";
/// What the child is told it has, and what the system gives it.
const TOLD: Budget = Budget { ram: 120 << 20, workers: 3 };
const GIVEN: u64 = 180 << 20;

/// Run by `rows_too_many_to_be_read_at_once_are_refused` in a process of its own.
#[test]
#[ignore = "run in a child process (it limits its own process's memory)"]
fn a_folder_in_a_job() {
    let Some(folder) = std::env::var_os(CHILD) else { return };
    let job = job::Job::of_this_process();
    job.set(Some(GIVEN));
    for entry in fs::read_dir(folder).unwrap().flatten() {
        let (name, before) = (entry.file_name().to_string_lossy().into_owned(), job::peak());
        let said = |e: dfv_engine::Error| format!("{:?} {}", e.kind, e.reason);
        let how = match Store::open_held(&entry.path(), TOLD) {
            Err(e) => said(e),
            Ok(store) => match store.frame().and_then(|frame| store.load(&frame).map(|_| frame)) {
                Err(e) => said(e),
                Ok(mut frame) => format!("shown, {} black", frame.rows().iter().filter(|&&v| v == 0).count()),
            },
        };
        println!("RESULT {name}: {how} (peak {} MB, before {})", job::peak() >> 20, before >> 20);
    }
}

/// Rows that have to be decoded together, or a single row, may be more than there
/// is memory for: words, before anything is taken for them. An OpenEXR in one tile is
/// a sound file. (Before, the program ended: "memory allocation of N bytes failed".)
#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS holds no process to a limit")]
fn rows_too_many_to_be_read_at_once_are_refused() {
    let _one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    let d = Folder::new("room");
    let put = |name: &str, bytes: Vec<u8>| fs::write(d.0.join(name), bytes).unwrap();
    let px = vec![90; 6000 * 5000 * 3];
    exr_of(&px, (6000, 5000), &d.0.join("one_tile.exr"), exr::prelude::Compression::ZIP16, Some((6000, 5000)));
    // One that fits: 512 rows of 1,600 pixels at a time, 34 MB as they are counted.
    exr_of(&px[..1600 * 10000 * 3], (1600, 10000), &d.0.join("fits.exr"), exr::prelude::Compression::ZIP16, Some((1600, 512)));
    put("wide.bmp", bmp_of((2_000_000_000, 1), 8, 256, 1, &[5, 1, 0, 0, 0, 1]));
    put("four_wide.bmp", bmp_of((1_000_000_000, 4), 8, 256, 1, &[[0, 0].repeat(4), vec![0, 1]].concat()));
    put("wide.exr", exr_claims(1_000_000_000, 1, 3, None));
    put("sixteen_wide.exr", exr_claims(200_000_000, 16, 3, None));
    put("dwab_wide.exr", exr_claims(167_772_685, 100, 9, None));
    put("tile.exr", exr_claims(40_000, 40_000, 3, Some((40_000, 40_000))));
    put("tiles.exr", exr_claims(65_000, 65_000, 3, Some((65_000, 8192))));
    put("wide.pgm", [&b"P5\n300000000 1\n255\n"[..], &[7; 100]].concat());
    // A band of it is 115 MB.
    let mut qoi = [&b"qoif"[..], &300_000u32.to_be_bytes(), &900u32.to_be_bytes(), b"\x03\0"].concat();
    qoi.resize(6_000_000, 0xFD);
    qoi.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    put("wide.qoi", qoi);
    let mut run = std::process::Command::new(std::env::current_exe().unwrap());
    run.args(["a_folder_in_a_job", "--exact", "--ignored", "--nocapture", "--test-threads", "1"]);
    let out = job::felt(&mut run).env(CHILD, &d.0).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    println!("{text}");
    assert!(out.status.success(), "the child died ({:?}): {}", out.status, String::from_utf8_lossy(&out.stderr));
    let lines: Vec<&str> = text.lines().filter_map(|l| l.split_once("RESULT ")).map(|l| l.1).collect();
    assert_eq!(lines.len(), 11);
    for line in lines {
        let want = if line.starts_with("fits.exr") { ": shown, 0 black" } else { ": TooBig " };
        assert!(line.contains(want), "{line}");
    }
}

/// One sample far bigger than this PC, as the viewer opens it: how soon there is
/// something to see, all of it, and a part at full size, and how soon a cancel is
/// through. `DFV_BIG_SAMPLE` names it; to be run in `bench/smallpc.py small2`.
#[test]
#[ignore = "a measurement: DFV_BIG_SAMPLE names its file"]
fn a_sample_opens() {
    let Some(path) = std::env::var_os("DFV_BIG_SAMPLE").map(PathBuf::from) else { return };
    let budget = Budget::now();
    let ms = |since: Instant| since.elapsed().as_millis();
    let started = Instant::now();
    let store = Arc::new(Store::open_held(&path, budget).unwrap());
    let opened = ms(started);
    let top = store.header().top;
    let frame = Arc::new(store.frame().unwrap());
    let load = store.clone().start(frame.clone());
    while store.status().first_band_at().is_none() && !store.status().done() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let first = ms(started);
    store.status().wait();
    load.join().unwrap();
    assert!(store.status().error().is_none(), "{:?}", store.status().error());
    let all = ms(started);
    // (One that is held whole is not looked into.)
    let reader = (top > 0).then(|| store.region_reader().unwrap());
    let (w, h) = store.header().stored_size();
    let part = |y: u32| {
        let Some(reader) = &reader else { return 0 };
        let since = Instant::now();
        reader.read(w / 2, y, w / 2 + 1366, y + 768, &NEVER, budget.workers).unwrap();
        ms(since)
    };
    let (far, again, near) = (part(h - 800), part(h - 900), part(h / 3));
    // (An AVIF in one piece keeps its planes for as long as it is looked into; and the
    // next one is told of all the memory again.)
    drop((reader, frame));
    // Cancelled while it loads, and while a far part is looked for before the load
    // has come there. (On a busy PC any thread may wait for its turn: the best of
    // a few tries.)
    let (mut load_ends, mut part_ends) = (0, 0);
    for share in [1, 3, 5] {
        let tries = (0..4).map(|_| {
            let store = Arc::new(Store::open_held(&path, budget).unwrap());
            let load = store.clone().start(Arc::new(store.frame().unwrap()));
            std::thread::sleep(Duration::from_millis((all - opened) as u64 * share / 10));
            let since = Instant::now();
            store.status().cancel();
            load.join().unwrap();
            let loads = ms(since);
            if top == 0 {
                return (loads, 0);
            }
            let (cancel, reader) = (AtomicI32::new(0), store.region_reader().unwrap());
            let reads = std::thread::scope(|s| {
                let read = s.spawn(|| reader.read(0, h - 800, 1366, h - 32, &cancel, budget.workers).map(|_| ()));
                std::thread::sleep(Duration::from_millis(far as u64 * share / 10));
                let since = Instant::now();
                cancel.store(1, Ordering::Release);
                let _ = read.join().unwrap();
                ms(since)
            });
            (loads, reads)
        });
        let best = tries.reduce(|a, b| (a.0.min(b.0), a.1.min(b.1))).unwrap();
        (load_ends, part_ends) = (load_ends.max(best.0), part_ends.max(best.1));
    }
    println!(
        "{}: {w} x {h}, level {top}, {} MB told; opened {opened} ms, first rows {first}, all {all}; a far part {far}, again {again}, near {near}; cancelled in {load_ends} and {part_ends}; {:?}",
        path.file_name().unwrap().to_string_lossy(),
        budget.ram >> 20,
        store.status().warning(),
    );
}
