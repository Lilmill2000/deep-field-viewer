//! HEIC files of every sort that PHASE6_DESIGN 5.1's rule 12 lists, one test for
//! each line, read by this engine alone (`small/heic_any.rs`), as where the system
//! has no codec for them; and the decoders behind it (`small/hevc_decoder.rs`).
//!
//! The coded pictures are in `heic_streams/` (`make.py` there says how they were
//! made): lossless, all of the same four flat quarters, so that a picture's size,
//! turn and colours are known here without another reader. The boxes around them are
//! written here. What Windows' codec makes of the same files is printed beside
//! (`--nocapture`), and noted in 5.1.
//!
//! Who decodes depends on the PC: Windows' decoder or macOS', the bundled one with the
//! feature `bundled-hevc`, libheif on Linux; for what none of them takes the test
//! asks for a refusal in words.

mod common;
#[cfg(windows)]
#[allow(dead_code)]
#[path = "common/tiles.rs"]
mod tiles;

use std::sync::{Mutex, MutexGuard};

use common::fixture;
use dfv_engine::small::heic_strips::heic_rows;
use dfv_engine::small::heif::heic_own;
use dfv_engine::small::hevc_decoder::{roads, Format, Road};
use dfv_engine::{messages, Budget, Store};

const QUARTERS: [[u8; 3]; 4] = [[200, 60, 40], [50, 170, 80], [60, 70, 190], [220, 210, 180]];

macro_rules! stream {
    ($name:literal) => {
        include_bytes!(concat!("heic_streams/", $name))
    };
}

const PLAIN: Coded = Coded(stream!("plain.hevc"), 1, 8, (128, 96));
const SILENT: Coded = Coded(stream!("silent.hevc"), 1, 8, (128, 96));
const SLICES: Coded = Coded(stream!("slices.hevc"), 1, 8, (128, 96));
const DEEP: Coded = Coded(stream!("deep.hevc"), 1, 10, (128, 96));
const GREY: Coded = Coded(stream!("grey.hevc"), 0, 8, (128, 96));
const HALF: Coded = Coded(stream!("half.hevc"), 2, 8, (128, 96));
const FULL: Coded = Coded(stream!("full.hevc"), 3, 8, (128, 96));
const DEEP_FULL: Coded = Coded(stream!("deep444.hevc"), 3, 10, (128, 96));
/// (Only the bundled decoder and some libheif take it.)
const ODD_FULL: Coded = Coded(stream!("odd444.hevc"), 3, 8, (63, 61));
const GBR: Coded = Coded(stream!("gbr.hevc"), 3, 8, (128, 96));
const ALPHA: Coded = Coded(stream!("alpha.hevc"), 0, 8, (128, 96));
const SMALL_ALPHA: Coded = Coded(stream!("alpha_small.hevc"), 0, 8, (64, 64));
const WINDOW: Coded = Coded(stream!("window.hevc"), 1, 8, (128, 96));
const CUT: Coded = Coded(stream!("cut.hevc"), 1, 8, (128, 96));
const DEEP_CUT: Coded = Coded(stream!("cut_deep.hevc"), 1, 10, (128, 96));
const DEEP_SILENT: Coded = Coded(stream!("deep_silent.hevc"), 1, 10, (128, 96));
const SILENT_ALPHA: Coded = Coded(stream!("alpha_silent.hevc"), 0, 8, (128, 96));
/// Large ones in one piece, of one grey.
const MP33: Coded = Coded(stream!("mp33_deep.hevc"), 1, 10, (7008, 4672));
const MP48: Coded = Coded(stream!("mp48.hevc"), 1, 8, (8064, 6048));
const TILES: [Coded; 4] = [
    Coded(stream!("tile0.hevc"), 1, 8, (64, 64)),
    Coded(stream!("tile1.hevc"), 1, 8, (64, 64)),
    Coded(stream!("tile2.hevc"), 1, 8, (64, 64)),
    Coded(stream!("tile3.hevc"), 1, 8, (64, 64)),
];

/// What only some decoders take waits for the test that makes one fail
/// (`hevc_decoder::windows_decoder_missing` is for the whole process).
static ONE: Mutex<()> = Mutex::new(());

/// (That Windows' decoder is missing, or macOS', only the first picture finds out, and says so in
/// other words than those after it; which one of the tests that is, is chance. So one
/// is asked for here.)
fn alone() -> MutexGuard<'static, ()> {
    let one = ONE.lock().unwrap_or_else(|p| p.into_inner());
    if cfg!(any(windows, target_os = "macos")) {
        let _ = [PLAIN, DEEP].map(|c| heic_own(&single(c, &[]), 1, true));
    }
    one
}

// ---------------------------------------------------------------------------
// Boxes
// ---------------------------------------------------------------------------

/// The NAL units of a stream.
fn nals(d: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = (0..d.len() - 3).filter(|&i| d[i..i + 3] == [0, 0, 1]).collect();
    let ends = starts.iter().skip(1).map(|&s| if d[s - 1] == 0 { s - 1 } else { s }).chain([d.len()]);
    starts.iter().zip(ends).map(|(&s, e)| &d[s + 3..e]).collect()
}

/// Its chroma, bits and size beside a stream.
#[derive(Clone, Copy)]
struct Coded(&'static [u8], u8, u8, (u32, u32));

impl Coded {
    fn nals(&self) -> Vec<&'static [u8]> {
        nals(self.0)
    }

    /// Its configuration record, its parameter sets `times` over.
    fn hvcc(&self, length_size: u8, times: usize) -> Vec<u8> {
        let bits = 0xF8 | (self.2 - 8);
        let mut v = vec![1, 1, 0x60, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 0x5d, 0xf0, 0, 0xfc, 0xfc | self.1, bits, bits, 0, 0, 0x0c | (length_size - 1), 3];
        for kind in 32..35u8 {
            let one: Vec<&[u8]> = self.nals().into_iter().filter(|n| n[0] >> 1 == kind).collect();
            v.extend([0x80 | kind, 0, (one.len() * times) as u8]);
            for n in one.iter().cycle().take(one.len() * times) {
                v.extend((n.len() as u16).to_be_bytes());
                v.extend_from_slice(n);
            }
        }
        bx(b"hvcC", &v)
    }

    fn data(&self, length_size: usize) -> Vec<u8> {
        let coded = self.nals().into_iter().filter(|n| n[0] >> 1 < 32);
        coded.flat_map(|n| [&(n.len() as u32).to_be_bytes()[4 - length_size..], n].concat()).collect()
    }

    /// The item of this picture and of `props` besides its record and size.
    fn item(&self, id: u8, props: &[Vec<u8>]) -> Item {
        let own = [self.hvcc(4, 1), ispe(self.3 .0, self.3 .1)];
        Item { id, kind: *b"hvc1", props: own.iter().chain(props).cloned().collect(), data: self.data(4) }
    }
}

struct Item {
    id: u8,
    kind: [u8; 4],
    /// (All but `ispe`, `colr`, `pixi` and `auxC` essential.)
    props: Vec<Vec<u8>>,
    data: Vec<u8>,
}

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&(8 + body.len() as u32).to_be_bytes()[..], kind, body].concat()
}

fn full(kind: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
    bx(kind, &[&[version, 0, 0, 0], body].concat())
}

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn ispe(w: u32, h: u32) -> Vec<u8> {
    full(b"ispe", 0, &u32s(&[w, h]))
}

fn irot(n: u8) -> Vec<u8> {
    bx(b"irot", &[n])
}

fn imir(axis: u8) -> Vec<u8> {
    bx(b"imir", &[axis])
}

/// A crop: its size in halves of a pixel, and how far its middle is off.
fn clap(w2: u32, h2: u32, right: i32, down: i32) -> Vec<u8> {
    bx(b"clap", &u32s(&[w2, 2, h2, 2, right as u32, 2, down as u32, 2]))
}

fn nclx(primaries: u8, transfer: u8, matrix: u8, full_range: bool) -> Vec<u8> {
    bx(b"colr", &[b"nclx".as_slice(), &[0, primaries, 0, transfer, 0, matrix, u8::from(full_range) << 7]].concat())
}

fn is_alpha() -> Vec<u8> {
    full(b"auxC", 0, b"urn:mpeg:hevc:2015:auxid:1\0")
}

/// The first item is the main one.
fn heif(items: &[Item], references: &[(&[u8; 4], u8, &[u8])]) -> Vec<u8> {
    let ftyp = bx(b"ftyp", b"heic\0\0\0\0mif1heic");
    let hdlr = full(b"hdlr", 0, &[&[0; 4][..], b"pict", &[0; 13]].concat());
    let pitm = full(b"pitm", 0, &[0, items[0].id]);
    let infe = |i: &Item| full(b"infe", 2, &[&[0, i.id, 0, 0][..], &i.kind, &[0]].concat());
    let iinf = full(b"iinf", 0, &[vec![0, items.len() as u8], items.iter().flat_map(infe).collect()].concat());
    let iref: Vec<u8> = references.iter().flat_map(|(kind, from, to)| {
        bx(kind, &[vec![0, *from, 0, to.len() as u8], to.iter().flat_map(|&t| [0, t]).collect()].concat())
    }).collect();
    let iref = full(b"iref", 0, &iref);
    let mut ipco = Vec::new();
    let mut ipma = u32s(&[items.len() as u32]);
    let mut n = 0;
    for i in items {
        ipma.extend([0, i.id, i.props.len() as u8]);
        for p in &i.props {
            n += 1;
            let plain = matches!(&p[4..8], b"ispe" | b"colr" | b"pixi" | b"auxC");
            ipma.push(if plain { n } else { 0x80 | n });
            ipco.extend_from_slice(p);
        }
    }
    let iprp = bx(b"iprp", &[bx(b"ipco", &ipco), full(b"ipma", 0, &ipma)].concat());
    let whole = |at: u32| {
        let mut iloc = vec![0x44, 0, 0, items.len() as u8];
        let mut at = at;
        for i in items {
            iloc.extend([0, i.id, 0, 0, 0, 1]);
            iloc.extend(u32s(&[at, i.data.len() as u32]));
            at += i.data.len() as u32;
        }
        full(b"meta", 0, &[&hdlr[..], &pitm, &full(b"iloc", 0, &iloc), &iinf, &iref, &iprp].concat())
    };
    let at = ftyp.len() + whole(0).len() + 8;
    [ftyp, whole(at as u32), bx(b"mdat", &items.iter().flat_map(|i| i.data.clone()).collect::<Vec<u8>>())].concat()
}

/// A file of one picture with `props` besides.
fn single(coded: Coded, props: &[Vec<u8>]) -> Vec<u8> {
    heif(&[coded.item(1, props)], &[])
}

/// 2 x 2 tiles that make `w` x `h`, the grid's item with `props`; `change` for the tiles.
fn grid(w: u16, h: u16, props: &[Vec<u8>], change: impl Fn(usize, &mut Item)) -> Vec<u8> {
    let layout = [&[0, 0, 1, 1][..], &w.to_be_bytes(), &h.to_be_bytes()].concat();
    let mut items = vec![Item { id: 1, kind: *b"grid", props: [&[ispe(w.into(), h.into())], props].concat(), data: layout }];
    for (i, t) in TILES.iter().enumerate() {
        let mut item = t.item(i as u8 + 2, &[]);
        change(i, &mut item);
        items.push(item);
    }
    heif(&items, &[(b"dimg", 1, &[2, 3, 4, 5])])
}

// ---------------------------------------------------------------------------
// Pictures
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
struct Image {
    w: usize,
    h: usize,
    px: Vec<u8>,
}

impl Image {
    fn new(w: usize, h: usize, at: impl Fn(usize, usize) -> [u8; 3]) -> Image {
        Image { w, h, px: (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| at(x, y)).collect() }
    }

    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        self.px[(y * self.w + x) * 3..][..3].try_into().unwrap()
    }

    fn crop(&self, left: usize, top: usize, w: usize, h: usize) -> Image {
        Image::new(w, h, |x, y| self.at(left + x, top + y))
    }

    /// Anticlockwise.
    fn quarter(&self) -> Image {
        Image::new(self.h, self.w, |x, y| self.at(self.w - 1 - y, x))
    }

    fn top_down(&self) -> Image {
        Image::new(self.w, self.h, |x, y| self.at(x, self.h - 1 - y))
    }

    fn left_right(&self) -> Image {
        Image::new(self.w, self.h, |x, y| self.at(self.w - 1 - x, y))
    }

    fn mapped(&self, f: impl Fn([u8; 3]) -> [u8; 3]) -> Image {
        Image::new(self.w, self.h, |x, y| f(self.at(x, y)))
    }

    /// The most a pixel differs from `want`'s, away from where that changes (chroma
    /// is blended there).
    fn off(&self, want: &Image) -> u8 {
        assert_eq!((self.w, self.h), (want.w, want.h));
        let mut most = 0;
        for y in 0..self.h {
            for x in 0..self.w {
                let v = want.at(x, y);
                let near = |n: usize, whole: usize| n.saturating_sub(3)..whole.min(n + 4);
                if near(y, self.h).all(|y| near(x, self.w).all(|x| want.at(x, y) == v)) {
                    most = self.at(x, y).iter().zip(v).map(|(a, b)| a.abs_diff(b)).fold(most, u8::max);
                }
            }
        }
        most
    }
}

/// The picture of all streams.
fn quarters() -> Image {
    Image::new(128, 96, |x, y| QUARTERS[y / 48 * 2 + x / 64])
}

fn own(file: &[u8]) -> Result<Image, String> {
    let one = heic_own(file, 1, true).unwrap().map(|(w, h, px)| Image { w, h, px });
    let many = heic_own(file, 7, true).unwrap().map(|(w, h, px)| Image { w, h, px });
    assert!(one == many, "on any number of threads the same");
    // And so are they a few rows at a time.
    if let Ok(whole) = &one {
        for (workers, step) in [(1, 64), (3, 7)] {
            let rows = heic_rows(file, workers, 1, step.max(whole.h / 40)).unwrap().map(|(w, h, px)| Image { w, h, px });
            assert!(rows.as_ref() == Ok(whole), "{step} rows at a time: {:?}", rows.err());
        }
    }
    one
}

/// Whether it is the system's libheif, whose samples aren't ours to test.
fn by_libheif(_road: Road) -> bool {
    #[cfg(target_os = "linux")]
    return _road == Road::Libheif;
    #[cfg(not(target_os = "linux"))]
    false
}

/// Whether somebody here decodes this; if not, the file must be refused so.
fn read_here(coded: &[Coded], file: &[u8]) -> bool {
    let formats: Vec<Format> = coded.iter().map(|c| Format { chroma: c.1, bits: c.2 }).collect();
    if roads(&formats).is_empty() {
        let why = own(file).err().expect("nobody decodes it");
        assert!(why.contains("nothing on this system decodes"), "{why}");
        return false;
    }
    true
}

/// `file`, whose coded pictures are `coded`, shows `want` within `by` levels.
fn shows(what: &str, coded: &[Coded], file: &[u8], want: &Image, by: u8) {
    if !read_here(coded, file) {
        eprintln!("{what}: nobody here decodes it: skipped");
        return;
    }
    let got = own(file).unwrap_or_else(|why| panic!("{what}: {why}"));
    beside(what, file, &got);
    assert_eq!((got.w, got.h), (want.w, want.h), "{what}");
    let off = got.off(want);
    assert!(off <= by, "{what}: off by {off}");
}

/// For the notes: Windows' codec's picture of the same file against ours.
#[cfg(windows)]
fn beside(what: &str, file: &[u8], got: &Image) {
    use dfv_engine::small::wic;
    match wic::decode(file, |_, _, _, _| Ok(())) {
        Ok(f) if (f.width, f.height) != (got.w, got.h) => eprintln!("{what}: Windows' codec gives {} x {}, not {} x {}", f.width, f.height, got.w, got.h),
        Ok(f) if f.bits == 8 && f.channels >= 3 => {
            let px = f.samples.chunks_exact(f.channels).flat_map(|p| [p[0], p[1], p[2]]).collect();
            eprintln!("{what}: Windows' codec ({}) off by {}", f.layout, got.off(&Image { w: got.w, h: got.h, px }));
        }
        Ok(f) => eprintln!("{what}: Windows' codec gives {}", f.layout),
        Err(f) => eprintln!("{what}: Windows' codec refuses: {f}"),
    }
}

#[cfg(not(windows))]
fn beside(_what: &str, _file: &[u8], _got: &Image) {}

fn refused(what: &str, file: &[u8], words: &str) {
    let why = own(file).err().unwrap_or_else(|| panic!("{what}: read"));
    assert!(why.contains(words), "{what}: {why}");
}

// ---------------------------------------------------------------------------
// Rule 12, line by line
// ---------------------------------------------------------------------------

#[test]
fn more_than_eight_bits_and_grey() {
    let _one = alone();
    let q = quarters();
    shows("10 bits", &[DEEP], &single(DEEP, &[]), &q, 1);
    shows("10 bits, and pixi says so", &[DEEP], &single(DEEP, &[full(b"pixi", 0, &[3, 10, 10, 10])]), &q, 1);
    let grey = q.mapped(|[r, g, b]| [(0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b)).round() as u8; 3]);
    shows("grey", &[GREY], &single(GREY, &[]), &grey, 1);
    // Opened as any picture is: at open nothing is decoded, and the header tells.
    if read_here(&[DEEP], &single(DEEP, &[])) {
        let (store, px) = opened("deep", &single(DEEP, &[irot(1)]));
        let h = store.header();
        assert_eq!((h.width, h.height, h.bits, h.grey, h.how.as_str()), (96, 128, 10, false, "HEIC"));
        assert!(Image { w: 96, h: 128, px }.off(&q.quarter()) <= 1);
    }
    if read_here(&[GREY], &single(GREY, &[])) {
        assert!(opened("grey", &single(GREY, &[])).0.header().grey);
    }
}

fn opened(name: &str, file: &[u8]) -> (Store, Vec<u8>) {
    let path = std::env::temp_dir().join(format!("dfv-heic-kinds-{}-{name}.heic", std::process::id()));
    std::fs::write(&path, file).unwrap();
    let got = fixture::load(&path, fixture::PLENTY);
    let _ = std::fs::remove_file(&path);
    let (store, px, _) = got.unwrap_or_else(|e| panic!("{name}: {e:?}"));
    (store, px)
}

#[test]
fn transparency_is_laid_on_the_page() {
    let _one = alone();
    let with = |alpha: Coded, extra: &[(&[u8; 4], u8, &[u8])]| {
        let links = [&[(b"auxl", 2, &[1u8][..])][..], extra].concat();
        heif(&[PLAIN.item(1, &[]), alpha.item(2, &[is_alpha()])], &links)
    };
    let on_page = |multiplied: bool| {
        let q = quarters();
        Image::new(128, 96, |x, y| {
            let a: u32 = if x < 64 { 0 } else if y < 48 { 255 } else { 128 };
            q.at(x, y).map(|v| (if multiplied { u32::from(v) } else { (u32::from(v) * a + 127) / 255 } + 255 - a).min(255) as u8)
        })
    };
    shows("alpha", &[PLAIN, ALPHA], &with(ALPHA, &[]), &on_page(false), 2);
    shows("alpha, multiplied before", &[PLAIN, ALPHA], &with(ALPHA, &[(b"prem", 1, &[2])]), &on_page(true), 2);
    // The range is all of it, 0, 17, 34 ... 255, though the stream says "limited", as ffmpeg
    // has x265 write it unasked.
    let q = quarters();
    let slope = Image::new(128, 96, |x, y| {
        let a = (x / 8 * 17) as u32;
        q.at(x, y).map(|v| ((u32::from(v) * a + 127) / 255 + 255 - a) as u8)
    });
    let file = with(SILENT_ALPHA, &[]);
    if read_here(&[PLAIN, SILENT_ALPHA], &file) {
        let got = own(&file).unwrap();
        for x in (0..16).map(|k| 8 * k + 4) {
            for y in [20, 70] {
                let (a, b) = (got.at(x, y), slope.at(x, y));
                assert!(a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 2), "alpha, limited, {x} {y}: {a:?} {b:?}");
            }
        }
    }
    refused("alpha of another size", &with(SMALL_ALPHA, &[]), "its transparency is 64 x 64 pixels, the picture 128 x 96");
}

#[test]
fn what_is_odd_behind_the_picture_is_told() {
    let _one = alone();
    let file = single(PLAIN, &[]);
    let second = [file.clone(), bx(b"meta", &[0; 4])].concat();
    let cut = [file.clone(), b"\0\0\x10\0free\0\0".to_vec()].concat();
    for (what, odd) in [("four bytes more", [file.clone(), vec![0; 4]].concat()), ("a last box cut short", cut)] {
        shows(what, &[PLAIN], &odd, &quarters(), 1);
    }
    // (A second `meta` box counts, as in libheif: this one is empty.)
    assert!(own(&second).is_err());
    if roads(&[Format::PLAIN]).is_empty() || cfg!(windows) {
        return; // (Windows' codec reads it, and says nothing.)
    }
    let (store, _) = opened("odd", &[file, vec![0; 4]].concat());
    assert_eq!(store.status().warning().as_deref(), Some(messages::HEIC_ODD_FILE));
}

#[test]
fn a_sequence_shows_its_first_picture() {
    let _one = alone();
    let track = stream!("two.heics");
    assert_eq!(&track[4..12], b"ftyphevc");
    shows("a sequence", &[PLAIN], track, &quarters(), 1);
}

/// A file with a still picture and a film shows the still, as if it were alone, and nothing
/// is said to be damaged (P6-L10): the film as tracks of the file, under each brand that
/// says so; in a box behind the picture, as Samsung's and Google's phones put it; and
/// a whole file at the end, with Samsung's trailer, which is no box, behind it.
#[test]
fn a_still_picture_and_a_film() {
    let _one = alone();
    let dir = std::env::temp_dir().join(format!("dfv-l10-{}-film", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let film: &[u8] = stream!("two.heics");
    let boxed = |kind: &[u8; 4], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes()[..], kind, body].concat();
    // (`ftyp` and `free`, 36 bytes, then `mdat` and `moov`.)
    let (data, moov) = film[36..].split_at(1892);
    assert_eq!((&data[4..8], &moov[4..8]), (&b"mdat"[..], &b"moov"[..]));
    let trailer = [&b"\0\0\x01\0MotionPhoto_DataSEFH"[..], &[106, 0, 0, 0, 1, 0, 0, 0], &[0; 12], &[28, 0, 0, 0], b"SEFT"].concat();
    let (mut wrong, mut files) = (Vec::new(), 0);
    for (name, still) in [("plain", &stream!("plain.heic")[..]), ("tiles", stream!("tiles.heic")), ("deep", stream!("deep.heic"))] {
        let load = |bytes: &[u8]| {
            let path = dir.join("a.heic");
            std::fs::write(&path, bytes).unwrap();
            let read = fixture::load(&path, Budget { ram: 1 << 30, workers: 2 });
            read.map(|(s, rgb, o)| (s.header().width, s.header().height, s.header().how.clone(), rgb, o.warning)).map_err(|e| e.to_string())
        };
        let want = load(still);
        // (On macOS ImageIO reads it, whoever decodes for us.)
        if !cfg!(target_os = "macos") && roads(&[Format { chroma: 1, bits: if name == "deep" { 10 } else { 8 } }]).is_empty() {
            assert!(want.is_err(), "{name}: read, though nobody decodes it");
            eprintln!("{name} with a film: nobody here decodes it: skipped");
            continue;
        }
        assert!(want.as_ref().is_ok_and(|w| w.4.is_none()), "{name}: {:?}", want.err());
        let mut tracks = [still, data, moov].concat();
        let at = tracks.windows(4).rposition(|w| w == b"stco").unwrap() + 12;
        tracks[at..at + 4].copy_from_slice(&(still.len() as u32 + 8).to_be_bytes());
        let of_brand = |brand: &[u8; 4]| [&tracks[..8], brand, &tracks[12..]].concat();
        let meta = boxed(b"meta", &[&[0; 4][..], &boxed(b"hdlr", &[&[0; 8][..], b"mdta", &[0; 13]].concat())].concat());
        for (how, file) in [
            ("tracks, heic", of_brand(b"heic")),
            ("tracks, msf1", of_brand(b"msf1")),
            ("tracks, hevc", of_brand(b"hevc")),
            ("tracks, mif1", of_brand(b"mif1")),
            ("mpvd", [still, &boxed(b"mpvd", film)].concat()),
            ("mpvd and sefd", [still, &boxed(b"mpvd", film), &boxed(b"sefd", &trailer)].concat()),
            ("behind it", [still, film].concat()),
            ("behind it, with a trailer", [still, film, &trailer].concat()),
            ("behind it, with details of its own", [still, film, &meta].concat()),
            ("no film, but the trailer", [still, &trailer].concat()),
            ("between the trailer's parts", [still, &b"\0\0\x30\x0a\x10\0\0\0MotionPhoto_Data"[..], film, &trailer].concat()),
        ] {
            files += 1;
            match (load(&file), &want) {
                (Ok(got), Ok(want)) if got == *want => {}
                (got, _) => wrong.push(format!("{name}, {how}: {:?}", got.map(|g| (g.0, g.1, g.2, g.4)))),
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(wrong.is_empty(), "{} of {files} wrong:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn an_item_that_shows_another() {
    let _one = alone();
    let iden = |id, props: &[Vec<u8>]| Item { id, kind: *b"iden", props: props.to_vec(), data: vec![] };
    let q = quarters();
    let file = heif(&[iden(1, &[ispe(96, 128), imir(1)]), PLAIN.item(2, &[irot(1)])], &[(b"dimg", 1, &[2])]);
    shows("iden", &[PLAIN], &file, &q.quarter().left_right(), 1);
    // (A crop of the turned picture.)
    let crop = clap(2 * 40, 2 * 60, 2 * 5, -2 * 7);
    let file = heif(&[iden(1, &[ispe(40, 60), crop, irot(1)]), PLAIN.item(2, &[irot(3)])], &[(b"dimg", 1, &[2])]);
    let turned = q.quarter().quarter().quarter();
    shows("iden, cropped", &[PLAIN], &file, &turned.crop(28 + 5, 34 - 7, 40, 60).quarter(), 1);
    refused("iden of nothing", &heif(&[iden(1, &[])], &[]), "which picture it shows (iden)");
    refused("iden of itself", &heif(&[iden(1, &[])], &[(b"dimg", 1, &[1])]), "which picture it shows (iden)");
}

#[test]
fn what_cannot_be_drawn_is_named() {
    let _one = alone();
    let of = |kind: &[u8; 4]| heif(&[Item { id: 1, kind: *kind, props: vec![ispe(128, 96)], data: vec![0; 20] }, PLAIN.item(2, &[])], &[(b"dimg", 1, &[2])]);
    refused("iovl", &of(b"iovl"), "(iovl)");
    refused("another codec", &of(b"vvc1"), "(vvc1)");
    refused("an essential property", &single(PLAIN, &[bx(b"abcd", &[0; 4])]), "(abcd)");
    let mut empty = PLAIN.item(1, &[]);
    empty.props[1] = ispe(0, 96);
    refused("no pixels", &heif(&[empty], &[]), "no pixels");
}

#[test]
fn grids_that_do_not_fit() {
    let _one = alone();
    refused("more than its tiles cover", &grid(129, 96, &[], |_, _| ()), "does not make one of 129 x 96");
    refused("a row of tiles outside", &grid(128, 64, &[], |_, _| ()), "does not make one of 128 x 64");
    refused("a tile of another size", &grid(128, 96, &[], |i, t| if i == 2 { *t = PLAIN.item(4, &[]) }), "differ in size or kind");
    refused("a tile of another depth", &grid(128, 96, &[], |i, t| if i == 2 { t.props[0] = DEEP.hvcc(4, 1) }), "pixels, not of 64 x 64");
    let layout = [&[0, 0, 1, 1][..], &[0, 128, 0, 96]].concat();
    let items = [Item { id: 1, kind: *b"grid", props: vec![], data: layout }, TILES[0].item(2, &[])];
    refused("tiles missing", &heif(&items, &[(b"dimg", 1, &[2])]), "with 1 pictures of 64 x 64");
    refused("none of its tiles", &heif(&items, &[(b"dimg", 1, &[7, 8, 9, 10])]), "is missing (item 7)");
}

#[test]
fn a_grid_is_as_large_as_it_says() {
    let _one = alone();
    let q = quarters();
    shows("a grid", &[TILES[0]], &grid(128, 96, &[], |_, _| ()), &q, 1);
    let mut file = grid(120, 90, &[], |_, _| ());
    let at = file.windows(8).position(|w| w == u32s(&[120, 90])).unwrap();
    file[at..at + 8].copy_from_slice(&u32s(&[128, 96]));
    shows("a grid, another ispe", &[TILES[0]], &file, &q.crop(0, 0, 120, 90), 1);
}

#[test]
fn crops_and_turns_as_they_can_be() {
    let _one = alone();
    let q = quarters();
    let part = |props: &[Vec<u8>], want: Image, what: &str| shows(what, &[PLAIN], &single(PLAIN, props), &want, 1);
    part(&[clap(2 * 41, 2 * 29, -1, 1)], q.crop(43, 34, 41, 29), "an odd crop from an odd column");
    part(&[clap(81, 2 * 29, 0, 0)], q.clone(), "half a pixel");
    part(&[clap(2 * 41, 2 * 29, 2 * 60, 0)], q.clone(), "not inside");
    part(&[clap(0, 0, 0, 0)], q.clone(), "a crop to nothing");
    part(&[clap(2 * 100, 2 * 80, 0, 0), clap(2 * 40, 2 * 40, 0, 0)], q.crop(14, 8, 100, 80), "two crops");
    part(&[irot(1), irot(1)], q.quarter(), "two turns");
    part(&[imir(0), imir(1)], q.top_down(), "two mirrors");
    part(&[imir(0), irot(1), clap(2 * 100, 2 * 80, 0, 0)], q.crop(14, 8, 100, 80).quarter().top_down(), "in another order");
}

/// Tiles of odd size, which only chroma that isn't halved can have, turned and cropped so
/// that some rows (`own` asks for 7) begin exactly at a tile's edge.
#[test]
fn rows_that_begin_at_the_edge_of_an_odd_tile() {
    let _one = alone();
    let layout = [0, 0, 1, 1, 0, 126, 0, 122];
    let file = |props: &[Vec<u8>]| {
        let mut items = vec![Item { id: 1, kind: *b"grid", props: [&[ispe(126, 122)], props].concat(), data: layout.to_vec() }];
        items.extend((2..6).map(|id| ODD_FULL.item(id, &[])));
        heif(&items, &[(b"dimg", 1, &[2, 3, 4, 5])])
    };
    if !read_here(&[ODD_FULL], &file(&[])) {
        eprintln!("nobody here decodes it: skipped");
        return;
    }
    let whole = own(&file(&[])).unwrap();
    let cropped = whole.crop(7, 11, 112, 100);
    for turns in 0..4 {
        let want = (0..turns).fold(cropped.clone(), |q, _| q.quarter());
        assert!(own(&file(&[clap(224, 200, 0, 0), irot(turns)])).as_ref() == Ok(&want), "{turns} quarters");
    }
}

#[test]
fn a_tile_with_a_turn_of_its_own() {
    let _one = alone();
    for p in [irot(2), imir(0), clap(2 * 60, 2 * 60, 0, 0)] {
        refused("a turned tile", &grid(128, 96, &[], |i, t| if i == 1 { t.props.push(p.clone()) }), "cropped or turned by itself");
    }
}

#[test]
fn tiles_with_parameters_of_their_own() {
    let _one = alone();
    assert!(TILES[3].hvcc(4, 1) != TILES[0].hvcc(4, 1), "the stream has others");
    let file = grid(128, 96, &[], |i, t| {
        if i == 1 {
            (t.props[0], t.data) = (TILES[1].hvcc(2, 1), TILES[1].data(2));
        }
    });
    shows("tiles of several kinds", &[TILES[0]], &file, &quarters(), 1);
}

#[test]
fn streams_that_the_tile_layer_does_not_know() {
    let _one = alone();
    let q = quarters();
    let mut twice = PLAIN.item(1, &[]);
    twice.props[0] = PLAIN.hvcc(4, 2);
    // (Windows' decoder is asked only where the window's place is known.)
    let own_way = roads(&[Format::PLAIN]).iter().any(|r| r.shows_windows());
    if own_way {
        shows("parameter sets twice", &[PLAIN], &heif(&[twice], &[]), &q, 1);
        shows("a window in the middle", &[WINDOW], &single(WINDOW, &[]), &q, 1);
    }
    // One that cuts off more than half of either side.
    for cut in [CUT, DEEP_CUT] {
        shows("a large window", &[cut], &single(cut, &[]), &q, 1);
    }
    shows("4:2:2", &[HALF], &single(HALF, &[]), &q, 1);
    shows("4:4:4", &[FULL], &single(FULL, &[]), &q, 1);
    shows("4:4:4, 10 bits", &[DEEP_FULL], &single(DEEP_FULL, &[]), &q, 1);
    shows("two slices", &[SLICES], &single(SLICES, &[]), &q, 1);
    assert_eq!(SLICES.nals().iter().filter(|n| n[0] >> 1 < 32).count(), 2);
    #[cfg(all(windows, feature = "bundled-hevc"))]
    {
        // (Windows' decoder comes first for 4:2:0: the bundled one alone, by both layers.)
        use dfv_engine::small::hevc_decoder::windows_decoder_missing;
        windows_decoder_missing(true);
        let got = [CUT, DEEP_CUT, WINDOW].map(|c| (own(&single(c, &[])), heic_own(&single(c, &[]), 2, false)));
        windows_decoder_missing(false);
        for (alone, tiles) in got {
            assert!(alone.unwrap().off(&q) <= 1);
            // (Only a window from the corner is the tile layer's.)
            assert!(tiles.is_none_or(|t| t.map(|(w, h, px)| Image { w, h, px }.off(&q)).unwrap() <= 1));
        }
    }
    let mut lies = PLAIN.item(1, &[]);
    lies.props[1] = ispe(128, 90);
    refused("another size than the stream's", &heif(&[lies], &[]), "makes a picture of 128 x 96 pixels, not of 128 x 90");
}

#[test]
fn data_that_is_not_in_the_file() {
    let _one = alone();
    let file = single(PLAIN, &[]);
    refused("cut short", &file[..file.len() - 40], "");
    let whole = grid(128, 96, &[], |_, _| ());
    assert!((0..whole.len()).step_by(37).all(|n| own(&whole[..n]).is_err()));
}

#[test]
fn colours_named_by_number_are_brought_to_srgb() {
    let _one = alone();
    // The same samples under other names, against the standards' formulas.
    let to_light = |t: u8, v: f64| match t {
        1 => if v < 0.081 { v / 4.5 } else { ((v + 0.099) / 1.099).powf(1.0 / 0.45) },
        8 => v,
        4 => v.powf(2.2),
        _ => if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) },
    };
    let to_srgb = |l: f64| (if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 } * 255.0).round().clamp(0.0, 255.0) as u8;
    // Display P3's light in sRGB's primaries (CSS Color 4 has the matrix).
    let p3 = [[1.224_940_18, -0.224_940_18, 0.0], [-0.042_056_95, 1.042_056_95, 0.0], [-0.019_637_55, -0.078_636_05, 1.098_273_6]];
    let plain = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for (coded, p, t, m) in [(PLAIN, 12, 13, p3), (DEEP, 12, 13, p3), (DEEP, 1, 1, plain), (PLAIN, 1, 2, plain), (PLAIN, 1, 4, plain), (PLAIN, 12, 1, p3), (FULL, 1, 8, plain)] {
        // (A curve the box doesn't name is looked for in the stream: sRGB's here.)
        let curve = if t == 2 { 13 } else { t };
        let want = quarters().mapped(|px| {
            let l = px.map(|v| to_light(curve, f64::from(v) / 255.0));
            std::array::from_fn(|r| to_srgb(m[r][0] * l[0] + m[r][1] * l[1] + m[r][2] * l[2]))
        });
        shows(&format!("primaries {p}, curve {t}, {} bits, chroma {}", coded.2, coded.1), &[coded], &single(coded, &[nclx(p, t, 6, true)]), &want, 2);
    }
    // Television's own, with 8 bits: the numbers as they are, as Windows' codec has them,
    // a single picture's and a grid's.
    for (p, t) in [(1, 1), (1, 6), (1, 14), (1, 15), (2, 1), (6, 6), (5, 1)] {
        let named = || nclx(p, t, 6, true);
        shows(&format!("primaries {p}, curve {t}, 8 bits"), &[PLAIN], &single(PLAIN, &[named()]), &quarters(), 1);
        shows(&format!("primaries {p}, curve {t}, a grid"), &[TILES[0]], &grid(128, 96, &[named()], |_, _| ()), &quarters(), 1);
    }
}

#[test]
fn a_matrix_or_a_range_that_nobody_names() {
    let _one = alone();
    // A stream that says nothing: BT.709's matrix, limited range, the numbers as they are.
    shows("nothing said", &[SILENT], &single(SILENT, &[]), &quarters(), 2);
    shows("nothing said, 10 bits", &[DEEP_SILENT], &single(DEEP_SILENT, &[]), &quarters(), 1);
    // With a profile, or in a grid, BT.601's: the picture was coded by BT.709's, so its red is another.
    let p3 = bx(b"colr", &[b"prof".as_slice(), &std::fs::read(fixture::dir().join("colour/vips_p3.icc")).expect("vips_p3.icc: run make.py")].concat());
    let file = single(SILENT, &[p3]);
    if read_here(&[SILENT], &file) {
        let got = own(&file).unwrap();
        // Y, U and V of the red quarter by BT.709's, taken as BT.601's.
        let [r, g, b] = QUARTERS[0].map(f64::from);
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let (u, v) = ((b - y) / 1.8556, (r - y) / 1.5748);
        let want = [y + 1.402 * v, y - 0.344_136 * u - 0.714_136 * v, y + 1.772 * u].map(|v| v.round() as u8);
        assert!(got.at(20, 20).iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2), "{:?} {want:?}", got.at(20, 20));
        beside("nothing said, a profile", &file, &got);
    }
    // The box says it: that counts. (Limited range has steps of 1.2 in Y and 1.8 in V: 2 levels.)
    let q = quarters();
    shows("said by the box", &[SILENT], &single(SILENT, &[nclx(1, 13, 1, false)]), &q, 2);
    shows("a matrix not named", &[SILENT], &single(SILENT, &[nclx(1, 13, 2, false)]), &q, 2);
}

#[test]
fn matrices_beside_the_common_ones() {
    let _one = alone();
    let gbr = single(GBR, &[nclx(1, 13, 0, true)]);
    if roads(&[Format { chroma: GBR.1, bits: GBR.2 }]).first().is_some_and(|&r| by_libheif(r)) {
        // (Ubuntu 24.04's libde265 gives three of the four quarters other samples.)
        own(&gbr).unwrap();
    } else {
        shows("green, blue and red", &[GBR], &gbr, &quarters(), 1);
    }
    // As their namesakes (10 as 9, 13 as 12 with the primaries' own).
    let picture = |coded: Coded, matrix: u8| own(&single(coded, &[nclx(1, 13, matrix, true)]));
    if read_here(&[PLAIN], &single(PLAIN, &[])) {
        assert!(picture(PLAIN, 10).unwrap() == picture(PLAIN, 9).unwrap());
        assert!(picture(PLAIN, 13).unwrap() == picture(PLAIN, 12).unwrap());
        assert!(picture(PLAIN, 0).unwrap() == picture(PLAIN, 6).unwrap(), "0 is no matrix with 4:2:0: the stream's");
        // YCgCo, by its formula.
        let ycc = |px: [u8; 3]| {
            let [r, g, b] = px.map(f64::from);
            let y = 0.299 * r + 0.587 * g + 0.114 * b;
            let (cg, co) = ((b - y) / 1.772, (r - y) / 1.402);
            [y - cg + co, y + cg, y - cg - co].map(|v| v.round().clamp(0.0, 255.0) as u8)
        };
        shows("YCgCo", &[PLAIN], &single(PLAIN, &[nclx(1, 13, 8, true)]), &quarters().mapped(ycc), 2);
    }
    for matrix in [11, 14] {
        refused("a matrix of none", &single(PLAIN, &[nclx(1, 13, matrix, true)]), &format!("(matrix {matrix})"));
    }
}

/// A decoder's estimate is for planning (`Store::holds`) and refuses nothing: large
/// pictures in one piece open and load on a PC of 2 GB (45 % of it free), as they did
/// before 10 bits were read here. Without room for their own pixels they are refused as
/// too big, and that before they are decoded.
#[test]
fn a_large_picture_in_one_piece_on_a_small_pc() {
    let _one = alone();
    let budget = |mb: u64| dfv_engine::Budget { ram: mb * 45 / 100 << 20, workers: 2 };
    for (coded, name) in [(MP33, "33 MP, 10 bits"), (MP48, "48 MP, 8 bits")] {
        let Coded(.., bits, (w, h)) = coded;
        if !read_here(&[coded], &single(coded, &[])) {
            eprintln!("{name}: skipped");
            continue;
        }
        let path = std::env::temp_dir().join(format!("dfv-heic-kinds-{}-large.heic", std::process::id()));
        // Its colours named (`heic.rs`' own with 8 bits) and not (the system's codec, or `heic_any.rs`).
        for props in [vec![nclx(1, 13, 6, true)], vec![nclx(1, 1, 6, true)]] {
            std::fs::write(&path, single(coded, &props)).unwrap();
            for mb in [8192, 4096, 2048] {
                let store = Store::open(&path, budget(mb)).unwrap_or_else(|e| panic!("{name}, {mb} MB: {e:?}"));
                assert_eq!((store.header().width, store.header().height), (w, h));
                let px = u64::from(w) * u64::from(h);
                assert!(store.scratch() <= u128::from(px) * 3, "{name}: the planes and no more");
                assert!(store.holds() >= px * 3, "{name}: {} told", store.holds());
            }
            let e = Store::open(&path, budget(256)).err().expect("no room for its pixels");
            assert_eq!(e.kind, dfv_engine::ErrorKind::TooBig, "{name}: {e:?}");
        }
        // (With transparency the system's codec would decode it at open: it isn't asked.)
        let alpha = heif(&[coded.item(1, &[]), coded.item(2, &[is_alpha()])], &[(b"auxl", 2, &[1])]);
        std::fs::write(&path, alpha).unwrap();
        assert_eq!(Store::open(&path, budget(256)).err().map(|e| e.kind), Some(dfv_engine::ErrorKind::TooBig), "{name}");
        if bits == 10 {
            std::fs::write(&path, single(coded, &[])).unwrap();
            let (_, px, _) = fixture::load(&path, budget(2048)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert!(px.iter().all(|v| v.abs_diff(128) <= 1), "{name}");
        }
        let _ = std::fs::remove_file(&path);
    }
}

// ---------------------------------------------------------------------------
// Who decodes
// ---------------------------------------------------------------------------

/// The picture of 28 x 48 whose dependent slice segments the published crate gets
/// wrong (5.1, rule 1).
const DEPENDENT: &str = "\
AAAAAUABDAH//wFgAAADAJAAAAMAAAMAePAkAAAAAUIBAQFgAAADAJAAAAMAAAMAeKBCDnbeX6vM0pJAAAAAAUQB4HmBEgAAAAEoAa+gr0ovJo\
pn+Vr7t8C/HCzoTAR38eX7fyIs8e6LWa/doKowxbEiC42a8Zpedqua99/K1wGzEPRcrUC6gz4fxejvjICqqru7qqq7u6qqu7uqqru7qqq7u6qq\
u7u7u8zMu7vMzDnOc5znOc5znOf3ve973ve973vekoD/3//f/v/d/+3/3/7//e/f3v///97////f///+//3+/ylMdSTKQVCSpKV7muetz3Qg+D\
mvBa6UEqFkLs/hxV0ygpv8AAAAASgBNZFMmlq36/+ykSnYAAAAASgBN7LrZwAAAAEoASj6w7gPFFa7BRfq9cCZmZmZmZmZmZmZmZmZmZmZmZmZ\
mZmZmZmZmZmZmZmZmRCEIQhCEIQhCEKlKUpSlKUpSlKUMrFtD3w=";

fn base64(text: &str) -> Vec<u8> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    let bits: Vec<u8> = text.bytes().filter(|&c| c != b'=').map(value).collect();
    bits.chunks(4).flat_map(|c| {
        let n = c.iter().fold(0u32, |n, &v| n << 6 | u32::from(v)) << (6 * (4 - c.len()));
        n.to_be_bytes()[1..c.len()].to_vec()
    }).collect()
}

/// SHA-256 (FIPS 180-4), its constants worked out.
fn sha256(data: &[u8]) -> String {
    let primes = (2u64..).filter(|n| (2..*n).take_while(|d| d * d <= *n).all(|d| n % d != 0));
    // The first 32 bits behind the point of a prime's root, found without floats' rounding.
    let root = |p: u64, power: u32| {
        let (mut low, mut high) = (0u128, 1u128 << 36);
        while high - low > 1 {
            let m = (low + high) / 2;
            let fits = if power == 2 { m * m <= u128::from(p) << 64 } else { m * m * m <= u128::from(p) << 96 };
            if fits { low = m } else { high = m }
        }
        low as u32
    };
    let first: Vec<u64> = primes.take(64).collect();
    let k: Vec<u32> = first.iter().map(|&p| root(p, 3)).collect();
    let mut h: Vec<u32> = first[..8].iter().map(|&p| root(p, 2)).collect();
    let mut all = [data, &[0x80]].concat();
    all.resize((all.len() + 8).next_multiple_of(64) - 8, 0);
    all.extend((8 * data.len() as u64).to_be_bytes());
    for block in all.chunks(64) {
        let mut w: Vec<u32> = block.chunks(4).map(|b| u32::from_be_bytes(b.try_into().unwrap())).collect();
        for i in 16..64 {
            let (a, b) = (w[i - 15], w[i - 2]);
            let (a, b) = (a.rotate_right(7) ^ a.rotate_right(18) ^ a >> 3, b.rotate_right(17) ^ b.rotate_right(19) ^ b >> 10);
            w.push(w[i - 16].wrapping_add(a).wrapping_add(w[i - 7]).wrapping_add(b));
        }
        let mut v = h.clone();
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let t1 = v[7].wrapping_add(s1).wrapping_add(v[4] & v[5] ^ !v[4] & v[6]).wrapping_add(k[i]).wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let t2 = s0.wrapping_add(v[0] & v[1] ^ v[0] & v[2] ^ v[1] & v[2]);
            v[3] = v[3].wrapping_add(t1);
            v.rotate_right(1);
            v[0] = t1.wrapping_add(t2);
        }
        h.iter_mut().zip(v).for_each(|(h, v)| *h = h.wrapping_add(v));
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

/// The patch of the bundled decoder (vendor/heifer-hevc-dec): its planes are those of
/// Windows' decoder, sample for sample. (libheif's isn't ours to test: Ubuntu 24.04's libde265 has others.)
#[test]
fn a_dependent_slice_segment_is_no_slice_of_its_own() {
    use dfv_engine::small::heif::{Coded as Px, Nv12};
    use dfv_engine::small::hevc_decoder::{with_session, Crew};

    assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    let _one = alone();
    let stream = base64(DEPENDENT);
    assert_eq!(stream.len(), 368);
    let (sets, coded): (Vec<&[u8]>, Vec<&[u8]>) = nals(&stream).into_iter().partition(|n| n[0] >> 1 >= 32);
    let head: Vec<u8> = sets.iter().flat_map(|n| [&[0, 0, 0, 1], *n].concat()).collect();
    assert_eq!((sets.len(), coded.len()), (3, 4));
    for road in roads(&[Format::PLAIN]) {
        if by_libheif(road) {
            continue;
        }
        let hash = std::sync::Mutex::new(String::new());
        with_session(road, &Crew { n: 1, apart: true, each: 0, pixels: 0, stop: &|| (), cancel: &std::sync::atomic::AtomicI32::new(0) }, &|session| {
            let mut take = |_: usize, px: Px| {
                let Px::Nv12(Nv12 { y: bright, uv, stride }) = px else { panic!("not NV12") };
                // (Windows gives the four rows above the stream's window, too. Whether macOS
                // does isn't known: its picture says so by its height.)
                let up = if road.shows_windows() || cfg!(target_os = "macos") && bright.len() < 51 * stride { 0 } else { 4 };
                let luma = (up..up + 48).flat_map(|y| bright[y * stride..][..28].to_vec());
                let chroma = (0..2).flat_map(|k| (up / 2..up / 2 + 24).flat_map(move |y| (0..14).map(move |x| uv[y * stride + 2 * x + k])));
                *hash.lock().unwrap() = sha256(&luma.chain(chroma).collect::<Vec<u8>>());
                Ok(())
            };
            // SAFETY: this is the thread of the session.
            unsafe {
                let mut d = session.decoder((28, 48), Format::PLAIN, 1).unwrap();
                d.give(&head, &coded, &mut take).unwrap();
                d.finish(&mut take).unwrap();
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(hash.into_inner().unwrap(), "0e0b7da7a9b8c3e82416f25c9fcefad3613f146a97d4c070832a4995f7a9e3d2", "{road:?}");
    }
}

/// Refused memory for a moment, Media Foundation says that there is no decoder, and the decoder
/// that it failed, in no word that names memory; then there is enough again. The picture was the
/// system's codec's then, whole or from some row on, and so was every later one: with other
/// pixels, and nobody was told (2027-01-01; perhaps what was seen once on GitHub, on Windows on Arm).
#[cfg(windows)]
#[test]
fn a_decoder_that_falters_for_a_moment_leaves_the_picture_to_nobody_else() {
    use dfv_engine::small::hevc_decoder::{windows_decoder_falters, windows_decoder_missing};

    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            windows_decoder_falters(0, 0);
            windows_decoder_missing(false);
        }
    }

    let _one = alone();
    if roads(&[Format::PLAIN]).is_empty() {
        eprintln!("Windows' own HEVC decoder isn't on this machine: skipped");
        return;
    }
    let _back = Back;
    let file = tiles::repeated(stream!("plain.heic"), (512, 384), &[]);
    let path = std::env::temp_dir().join(format!("dfv-heic-falters-{}.heic", std::process::id()));
    std::fs::write(&path, &file).unwrap();
    let whole = || Store::open(&path, common::fixture::PLENTY)?.load_frame().map(|(mut f, _)| f.rows().to_vec());
    let rows = || heic_rows(&file, 2, 0, 96).expect("read by rows").map(|(_, _, px)| px);
    let want = whole().unwrap();
    assert!(rows().unwrap() == want);
    assert!(heic_rows(&file, 2, 2, 96).expect("by the system's codec").unwrap().2 != want, "the codec's pixels are the same: this test sees nothing");
    for (starts, pictures) in [(1, 0), (2, 0), (0, 1)] {
        // (As in a program that has read no HEIC yet.)
        windows_decoder_missing(false);
        windows_decoder_falters(starts, pictures);
        assert!(rows().unwrap() == want, "{starts}, {pictures}: another picture by rows");
        windows_decoder_missing(false);
        windows_decoder_falters(starts, pictures);
        assert!(whole().unwrap() == want, "{starts}, {pictures}: another picture");
    }
    // One that was there is never called missing, however long it isn't found.
    windows_decoder_falters(1000, 0);
    let (by_rows, all) = (rows(), whole());
    windows_decoder_falters(0, 0);
    let _ = std::fs::remove_file(&path);
    assert_eq!(by_rows.map(|_| ()).unwrap_err(), format!("{}: ", messages::NO_MEMORY_TO_READ));
    assert_eq!(all.map(|_| ()).unwrap_err().kind, dfv_engine::ErrorKind::Memory);
    assert!(rows().unwrap() == want);
}

/// 5.1, rule 11: a Windows PC where Media Foundation has no HEVC decoder opens a
/// HEIC by the bundled one, or without that names Microsoft's extension; either
/// way for every picture from then on.
#[cfg(windows)]
#[test]
fn without_microsofts_extension() {
    use dfv_engine::small::hevc_decoder::windows_decoder_missing;

    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            windows_decoder_missing(false);
        }
    }

    let _one = alone();
    // (Windows Server 2025 has Microsoft's HEIF extension without the HEVC one: there it
    // is missing as it is.)
    let there = !roads(&[Format::PLAIN]).is_empty();
    if !there {
        eprintln!("the pictures as Windows' own HEVC decoder has them, which isn't on this machine: skipped");
    }
    let corpus = std::env::var_os("DFV_BENCH_DATA").map(std::path::PathBuf::from);
    let corpus = corpus.unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data"));
    let more = ["corpus/open/photo_heic/photo", "heic10/p3_10bit", "heic10/p3_10bit_grid", "heic10/pq_10bit"];
    let files = [Some(single(PLAIN, &[])), Some(single(DEEP, &[])), Some(grid(128, 96, &[], |_, _| ()))].into_iter();
    let files = files.chain(more.map(|n| std::fs::read(corpus.join(format!("{n}.heic"))).ok()));
    for (i, file) in files.flatten().enumerate() {
        windows_decoder_missing(false);
        let with = there.then(|| opened("with", &file).1);
        windows_decoder_missing(true);
        let _back = Back;
        if cfg!(feature = "bundled-hevc") {
            for _ in 0..2 {
                let (_, without) = opened("without", &file);
                let Some(with) = &with else { continue };
                // (The grid, whose tiles have parameter sets of their own, Windows' codec
                // reads as long as it can: beside the quarters' edges it draws them otherwise.)
                let near = i == 2 && Image { w: 128, h: 96, px: without.clone() }.off(&Image { w: 128, h: 96, px: with.clone() }) <= 1;
                assert!(without == *with || near, "file {i}: the same pixels");
            }
            continue;
        }
        let path = std::env::temp_dir().join(format!("dfv-heic-kinds-{}-missing.heic", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        for _ in 0..2 {
            let e = fixture::load(&path, fixture::PLENTY).err().expect("nobody decodes it");
            assert_eq!(e.kind, dfv_engine::ErrorKind::Unreadable);
            assert!(e.reason.contains("\"HEVC Video Extensions\"") && e.reason.contains("Microsoft Store"), "file {i}: {}", e.reason);
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// Nothing but EXIF says what the colours are, and that they are Adobe RGB's
/// (6.4, C1): the picture is the one that has the profile in its boxes. Once a box
/// or the stream names them, EXIF counts no more.
#[test]
fn adobe_rgb_that_only_exif_tells_of() {
    use dfv_engine::colour::adobe_rgb::{is_of_file, PROFILE};

    let _one = alone();
    // ColorSpace 65535 and the interoperability index R03.
    let entry = |tag: u16, kind: u16, n: u32, v: &[u8; 4]| [&tag.to_be_bytes()[..], &kind.to_be_bytes(), &n.to_be_bytes(), v].concat();
    let list = |entries: &[Vec<u8>]| [&(entries.len() as u16).to_be_bytes()[..], &entries.concat(), &[0; 4]].concat();
    let block = [
        b"MM\0\x2a\0\0\0\x08".to_vec(),
        list(&[entry(0x8769, 4, 1, &[0, 0, 0, 26])]),
        list(&[entry(0xA001, 3, 1, &[0xFF, 0xFF, 0, 0]), entry(0xA005, 4, 1, &[0, 0, 0, 56])]),
        list(&[entry(1, 2, 4, b"R03\0")]),
    ]
    .concat();
    let file = |coded: Coded, props: &[Vec<u8>]| {
        let exif = Item { id: 2, kind: *b"Exif", props: vec![], data: [&[0; 4][..], &block].concat() };
        heif(&[coded.item(1, props), exif], &[(b"cdsc", 2, &[1])])
    };
    if !read_here(&[SILENT], &single(SILENT, &[])) {
        return;
    }
    let prof = bx(b"colr", &[b"prof".as_slice(), &PROFILE[..]].concat());
    let (with, want) = opened("adobe-box", &single(SILENT, &[prof]));
    let (store, px) = opened("adobe-exif", &file(SILENT, &[]));
    assert_eq!(store.header().icc.as_deref(), Some(&PROFILE[..]));
    assert_eq!((&store.header().how, px == want), (&with.header().how, true));
    for (what, other) in [("the box", file(SILENT, &[nclx(1, 13, 1, false)])), ("the stream", file(PLAIN, &[]))] {
        assert_eq!(opened("adobe-said", &other).0.header().icc, None, "{what}");
    }
    // Where VideoToolbox fails on it after the header has the profile, ImageIO's picture has the numbers that go
    // with that, whatever it makes of the EXIF: those of the file with the profile in its boxes.
    #[cfg(target_os = "macos")]
    {
        use dfv_engine::small::hevc_decoder::mac_decoder_fails;
        let prof = bx(b"colr", &[b"prof".as_slice(), &PROFILE[..]].concat());
        mac_decoder_fails(2);
        let got = [single(SILENT, &[prof]), file(SILENT, &[])].map(|f| opened("adobe-image-io", &f));
        mac_decoder_fails(0);
        let [(with, want), (store, px)] = &got;
        assert_eq!((store.header().icc.as_deref(), &with.header().icc), (Some(&PROFILE[..]), &store.header().icc));
        let most = px.iter().zip(want).map(|(a, b)| a.abs_diff(*b)).max();
        println!("told: Adobe RGB by EXIF through ImageIO: up to {most:?} levels from the same with a profile");
        assert!(px.len() == want.len() && most <= Some(1), "{most:?}");
    }
    let path = std::env::temp_dir().join(format!("dfv-heic-kinds-{}-adobe.heic", std::process::id()));
    std::fs::write(&path, file(SILENT, &[])).unwrap();
    assert!(is_of_file(&path));
    let _ = std::fs::remove_file(&path);
}

/// macOS: what ImageIO gives, turned and cropped once, in sRGB or the file's profile,
/// HDR by the engine's own curve. It is asked where VideoToolbox has no decoder: so is
/// it made here. (Written without a Mac: it runs on the runners.)
#[cfg(target_os = "macos")]
#[test]
fn image_io_shows_the_same() {
    use dfv_engine::small::hevc_decoder::mac_decoder_fails;

    struct Back;
    impl Drop for Back {
        fn drop(&mut self) {
            mac_decoder_fails(0);
        }
    }

    let _one = alone();
    mac_decoder_fails(1);
    let _back = Back;
    for coded in [PLAIN, DEEP] {
        assert!(heic_own(&single(coded, &[]), 1, true).unwrap().is_err());
    }
    let q = quarters();
    let p3 = bx(b"colr", &[b"prof".as_slice(), &std::fs::read(fixture::dir().join("colour/vips_p3.icc")).expect("vips_p3.icc: run make.py")].concat());
    let srgb = || nclx(1, 13, 6, true);
    let cases = [
        ("plain", single(PLAIN, &[srgb()]), q.clone()),
        ("10 bits", single(DEEP, &[srgb()]), q.clone()),
        ("a grid", grid(128, 96, &[srgb()], |_, _| ()), q.clone()),
        ("turned", single(PLAIN, &[srgb(), irot(1)]), q.quarter()),
        ("turned half round", single(PLAIN, &[srgb(), irot(2)]), q.quarter().quarter()),
        ("mirrored", single(PLAIN, &[srgb(), imir(1)]), q.left_right()),
        ("cropped", single(PLAIN, &[srgb(), clap(2 * 100, 2 * 80, 0, 0)]), q.crop(14, 8, 100, 80)),
        ("cropped and turned", single(PLAIN, &[srgb(), clap(2 * 100, 2 * 80, 0, 0), irot(3)]), q.crop(14, 8, 100, 80).quarter().quarter().quarter()),
        ("a profile", single(PLAIN, &[p3, srgb()]), q.clone()),
    ];
    let mut wrong = Vec::new();
    for (what, file, want) in cases {
        let (store, px) = opened("image-io", &file);
        let h = store.header();
        let got = Image { w: h.width as usize, h: h.height as usize, px };
        if !h.how.ends_with("via ImageIO") {
            wrong.push(format!("{what}: by {}", h.how));
        }
        if (got.w, got.h) != (want.w, want.h) {
            wrong.push(format!("{what}: {} x {}", got.w, got.h));
        } else if got.off(&want) > 2 {
            wrong.push(format!("{what}: off by {}: {:?} for {:?}", got.off(&want), got.at(20, 20), want.at(20, 20)));
        }
    }
    // HDR: near what the bundled decoder's road makes of it (5.1, rule 13).
    let hdr = |curve: u8| opened("image-io", &single(DEEP, &[nclx(9, curve, 6, true)])).1;
    eprintln!("ImageIO's PQ and HLG: {:?} {:?}", &hdr(16)[..3], &hdr(18)[..3]);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// By rows a grid that Windows' codec reads is given to it a row of tiles at a time, as
/// files of their own (`Heif::cut`): with its transparency, turned, and cropped.
#[cfg(windows)]
#[test]
fn windows_codec_by_rows_gives_the_pixels_of_the_whole() {
    let _one = alone();
    if roads(&[Format::PLAIN]).is_empty() {
        // (Windows Server 2025 has no HEVC decoder.)
        eprintln!("Windows' own HEVC decoder isn't on this machine: skipped");
        return;
    }
    let small = |id: u8, alpha: bool| if alpha { SMALL_ALPHA.item(id, &[is_alpha()]) } else { TILES[(id % 4) as usize].item(id, &[]) };
    let (w, h) = (120u16, 122u16);
    let layout = [&[0, 0, 1, 1][..], &w.to_be_bytes(), &h.to_be_bytes()].concat();
    let top = |id: u8, props: &[Vec<u8>]| Item { id, kind: *b"grid", props: [&[ispe(w.into(), h.into())], props].concat(), data: layout.clone() };
    for (what, props) in [("upright", vec![]), ("turned", vec![irot(1)]), ("cropped", vec![clap(220, 202, 0, 1)]), ("both", vec![clap(234, 180, 1, 0), irot(3), imir(1)])] {
        let mut items = vec![top(1, &props)];
        items.extend((2..6).map(|id| small(id, false)));
        items.push(top(6, &[&[is_alpha()], &props[..]].concat()));
        items.extend((7..11).map(|id| small(id, true)));
        let file = heif(&items, &[(b"dimg", 1, &[2, 3, 4, 5]), (b"dimg", 6, &[7, 8, 9, 10]), (b"auxl", 6, &[1])]);
        let path = std::env::temp_dir().join(format!("dfv-heic-alpha-{}.heic", std::process::id()));
        std::fs::write(&path, &file).unwrap();
        let store = Store::open(&path, common::fixture::PLENTY).unwrap();
        let how = store.header().how.clone();
        let (mut whole, _) = store.load_frame().unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(how.contains("Windows"), "{what}: {how}");
        let (rw, rh, px) = heic_rows(&file, 2, 2, 48).expect("read by rows").unwrap();
        assert_eq!((rw, rh), (whole.width() as usize, whole.height() as usize), "{what}");
        let off = px.iter().zip(whole.rows()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(off == 0, "{what}: {off} levels off");
    }
}
