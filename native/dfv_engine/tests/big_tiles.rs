//! P6-F20b, second half (PHASE6_DESIGN 6.3): HEIC and AVIF pictures that don't fit in
//! the memory, decoded a row of tiles at a time: held reduced, looked into, and saved,
//! with the pixels and the files of the whole picture; a cancel is quick; damaged files
//! end in what there is or in words. Each is a grid made here of the tiles of a small
//! fixture, named again and again, so that a large one is a small file.
//! (`src/big/tests.rs` holds every fixture's rows against the ordinary readers, and
//! `heic_kinds.rs` and `heic.rs` those of every sort of HEIC.)

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use dfv_engine::avif::strips::avif_rows;
use dfv_engine::export::{self, formats, Lost, Progress, Refusal, Request};
use dfv_engine::isobmff::{Heif, Property};
use dfv_engine::{Budget, ErrorKind, Frame, How, Store};

#[path = "common/tries.rs"]
mod tries;

const PLENTY: Budget = Budget { ram: 8 << 30, workers: 4 };
static NEVER: AtomicI32 = AtomicI32::new(0);
/// (Scratch files are counted, and cancels timed.)
static ONE: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(|p| p.into_inner())
}

struct Folder(PathBuf);

impl Folder {
    fn new(tag: &str) -> Folder {
        let d = std::env::temp_dir().join(format!("dfv-big-tiles-{tag}-{}", std::process::id()));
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

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    [&(8 + body.len() as u32).to_be_bytes()[..], kind, body].concat()
}

fn full(kind: &[u8; 4], version: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    bx(kind, &[&[version, 0, 0, flags], body].concat())
}

fn u16s(v: &[usize]) -> Vec<u8> {
    v.iter().flat_map(|&x| u16::try_from(x).unwrap().to_be_bytes()).collect()
}

fn u32s(v: &[usize]) -> Vec<u8> {
    v.iter().flat_map(|&x| (x as u32).to_be_bytes()).collect()
}

fn clap(w: usize, h: usize) -> Vec<u8> {
    bx(b"clap", &u32s(&[w, 1, h, 1, 0, 1, 0, 1]))
}

fn irot(n: u8) -> Vec<u8> {
    bx(b"irot", &[n])
}

fn imir(axis: u8) -> Vec<u8> {
    bx(b"imir", &[axis])
}

/// A coded tile of `avif_grid_alpha.avif`'s transparency, 136 x 128, through which
/// nothing can be seen (libaom, without loss).
const WHITE: [u8; 23] = [0x12, 0x00, 0x0A, 0x06, 0x18, 0x1D, 0xA1, 0xFF, 0xF2, 0xA8, 0x32, 0x0B, 0x10, 0x00, 0x00, 0x00, 0x9B, 0x5E, 0xC0, 0x13, 0xA7, 0x7F, 0xB8];

/// The tiles of the picture in `file` (or itself, if it isn't a grid), and of its
/// transparency, if that is a picture of its own: as many of them, by turns, as a
/// picture of `w` x `h` needs, which has `props` besides the colours of the first.
fn repeated(file: &[u8], size: (usize, usize), props: &[Vec<u8>]) -> Vec<u8> {
    veiled(file, size, props, None)
}

/// The same, each tile of its transparency being `veil`.
fn veiled(file: &[u8], (w, h): (usize, usize), props: &[Vec<u8>], veil: Option<&[u8]>) -> Vec<u8> {
    let from = Heif::parse(file).unwrap();
    let main = from.primary.unwrap();
    let place = |p: &Property| from.properties.iter().position(|q| std::ptr::eq(p, q)).unwrap() + 1;
    let ipco = file.windows(4).position(|w| w == b"ipco").unwrap();
    let ipco_end = ipco - 4 + u32::from_be_bytes(file[ipco - 4..ipco].try_into().unwrap()) as usize;
    let mut ipco = file[ipco + 4..ipco_end].to_vec();
    let mut n_props = from.properties.len();
    let mut new = |p: &[u8]| {
        ipco.extend_from_slice(p);
        n_props += 1;
        n_props
    };
    let mut own = vec![(new(&full(b"ispe", 0, 0, &u32s(&[w, h]))), false)];
    own.extend(props.iter().map(|p| (new(p), true)));
    let tiles_of = |id: u32| Some(from.references_from(b"dimg", id)).filter(|t| !t.is_empty()).unwrap_or(vec![id]);
    let (tw, th) = from.ispe(tiles_of(main)[0]).unwrap();
    let (cols, rows) = (w.div_ceil(tw as usize), h.div_ceil(th as usize));
    let layout = [&[0, 1, rows as u8 - 1, cols as u8 - 1][..], &u32s(&[w, h])].concat();
    let (mut items, mut iref, mut ipma, mut data): (Vec<(&[u8; 4], usize, usize)>, _, _, _) = (Vec::new(), Vec::new(), Vec::new(), layout.clone());
    let listed = |id: usize, props: &[(usize, bool)]| {
        let props: Vec<u8> = props.iter().flat_map(|&(p, needed)| u16s(&[p | usize::from(needed) << 15])).collect();
        [u16s(&[id]), vec![props.len() as u8 / 2], props].concat()
    };
    let alphas = from.references_to(b"auxl", main).into_iter().filter(|_| from.has_alpha(main));
    for (layer, top) in [main].into_iter().chain(alphas).enumerate() {
        items.push((b"grid", 0, layout.len()));
        let id = items.len();
        let mut mine = own.clone();
        for (p, needed) in from.properties_of(top) {
            if !matches!(p, Property::Ispe { .. } | Property::HvcC(_) | Property::Irot(_) | Property::Imir(_) | Property::Clap { .. }) && !needed {
                mine.push((place(p), needed));
            }
        }
        if layer > 0 {
            iref.extend(bx(b"auxl", &u16s(&[id, 1, 1])));
        }
        ipma.extend(listed(id, &mine));
        let mut coded = Vec::new();
        for t in tiles_of(top) {
            let bytes = veil.filter(|_| layer > 0).map_or_else(|| from.item_data(t).unwrap(), <[u8]>::to_vec);
            let props: Vec<(usize, bool)> = from.properties_of(t).into_iter().filter(|(p, _)| !matches!(p, Property::AuxC { .. })).map(|(p, needed)| (place(p), needed)).collect();
            coded.push((data.len(), bytes.len(), props, from.item(t).unwrap().kind));
            data.extend(bytes);
        }
        let first = items.len() + 1;
        // (Of very many the first few come again.)
        let n = cols * rows;
        let own = if n > 2000 { 20 } else { n };
        for i in 0..own {
            let (at, len, props, kind) = &coded[(i % cols * 5 + i / cols * 3) % coded.len()];
            items.push((if kind == b"hvc1" { b"hvc1" } else { b"av01" }, *at, *len));
            ipma.extend(listed(items.len(), props));
        }
        let to: Vec<usize> = (0..n).map(|i| first + i % own).collect();
        iref.extend(bx(b"dimg", &[u16s(&[id, to.len()]), u16s(&to)].concat()));
    }
    let count = u16s(&[items.len()]);
    let infe = items.iter().enumerate().flat_map(|(i, item)| full(b"infe", 2, u8::from(i > 0), &[&u16s(&[i + 1, 0])[..], item.0, &[0]].concat()));
    let iinf = full(b"iinf", 0, 0, &[count.clone(), infe.collect()].concat());
    let iprp = bx(b"iprp", &[bx(b"ipco", &ipco), full(b"ipma", 0, 1, &[u32s(&[items.len()]), ipma].concat())].concat());
    let meta = |start: usize| {
        let iloc = items.iter().enumerate().flat_map(|(i, item)| [u16s(&[i + 1, 0, 1]), u32s(&[start + item.1, item.2])].concat());
        let iloc = full(b"iloc", 0, 0, &[&[0x44, 0], &count[..], &iloc.collect::<Vec<u8>>()].concat());
        let hdlr = full(b"hdlr", 0, 0, &[&[0; 4][..], b"pict", &[0; 13]].concat());
        full(b"meta", 0, 0, &[hdlr, full(b"pitm", 0, 0, &[0, 1]), iloc, iinf.clone(), full(b"iref", 0, 0, &iref), iprp.clone()].concat())
    };
    let ftyp = bx(b"ftyp", if from.item(tiles_of(main)[0]).unwrap().kind == *b"hvc1" { b"heic\0\0\0\0mif1heic" } else { b"avif\0\0\0\0mif1avif" });
    let start = ftyp.len() + meta(0).len() + 8;
    [ftyp, meta(start), bx(b"mdat", &data)].concat()
}

struct Sample {
    name: String,
    path: PathBuf,
    /// In which it is held reduced.
    short: Budget,
    whole: Frame,
}

/// Whether the HEICs are of larger tiles, and two of four: macOS' ImageIO, which reads them
/// there, is slow by the tile where a Mac has no decoder of its own, as GitHub's have none
/// (run 51885391400: these tests took over 55 minutes there with the 1,890 tiles of 128 x 96
/// that each has elsewhere; now it is 368 of 256 x 256, and all else as before).
const WIDE: bool = cfg!(target_os = "macos");

/// (Windows' HEVC decoder takes 60 MB at least, so a HEIC is larger.)
fn samples(d: &Path) -> Vec<Sample> {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
    let turned = [clap(1300, 3802), irot(1), imir(1)];
    let both = [clap(3803, 5401), irot(3), imir(0)];
    let small = (1501, 4103);
    let large = (4005, 5701);
    let all: [(&str, &str, (usize, usize), &[Vec<u8>]); 11] = [
        ("tiles.avif", "avif_grid.avif", small, &[]),
        ("tiles_turned.avif", "avif_grid.avif", small, &turned),
        ("tiles_upside_down.avif", "avif_grid.avif", small, &[irot(2)]),
        ("tiles_deep.avif", "avif_grid_10.avif", small, &[]),
        ("tiles_see_through.avif", "avif_grid_alpha.avif", small, &[]),
        ("tiles_see_through_turned.avif", "avif_grid_alpha.avif", small, &turned),
        ("one.avif", "", small, &[]),
        ("tiles.heic", "heic_plain.heic", large, &[]),
        ("tiles_turned.heic", "heic_plain.heic", large, &both),
        ("tiles_deep.heic", "heic_deep.heic", large, &[]),
        ("tiles_deep_turned.heic", "heic_deep.heic", large, &both),
    ];
    let mut samples = Vec::new();
    for (name, from, size, props) in all {
        if WIDE && ["tiles_turned.heic", "tiles_deep.heic"].contains(&name) {
            continue;
        }
        let path = d.join(name);
        if from.is_empty() {
            // What this program writes: in one piece, 4:4:4.
            let px: Vec<u8> = (0..size.0 * size.1).flat_map(|i| {
                let (x, y) = (i % size.0, i / size.0);
                [(x / 7) as u8, (y / 9) as u8, ((x + y) / 5) as u8]
            }).collect();
            fs::write(d.join("one.ppm"), [format!("P6\n{} {}\n255\n", size.0, size.1).into_bytes(), px].concat()).unwrap();
            save(&d.join("one.ppm"), PLENTY, &request("avif"), &path, &NEVER).unwrap();
        } else {
            let from = match from {
                "heic_plain.heic" if WIDE => include_bytes!("heic_streams/wide.heic").to_vec(),
                "heic_deep.heic" if WIDE => include_bytes!("heic_streams/wide_deep.heic").to_vec(),
                _ => fs::read(fixtures.join(from)).unwrap(),
            };
            fs::write(&path, repeated(&from, size, props)).unwrap();
        }
        // (One in one piece keeps all its planes, here as large as the picture.)
        let ram = if size == large { 108 << 20 } else if from.is_empty() { 30 << 20 } else { 24 << 20 };
        let start = Instant::now();
        let whole = Store::open(&path, PLENTY).and_then(|s| s.load_frame().map(|(f, o)| (f, o.warning)));
        if WIDE && size == large {
            println!("told: {name}: whole in {} ms", start.elapsed().as_millis());
        }
        match whole {
            Ok((whole, warning)) => {
                assert!(warning.is_none(), "{name}: {warning:?}");
                samples.push(Sample { name: name.into(), path, short: Budget { ram, workers: 3 }, whole });
            }
            Err(e) if name.ends_with(".heic") => eprintln!("{name}: nobody here decodes it: {}", e.reason),
            Err(e) => panic!("{name}: {e:?}"),
        }
    }
    samples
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
fn held_reduced_they_are_the_same_pictures() {
    let _one = alone();
    let d = Folder::new("held");
    for mut s in samples(&d.0) {
        let name = &s.name;
        let store = Store::open_held(&s.path, s.short).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let plain = Store::open(&s.path, PLENTY).unwrap();
        let (now, was) = (store.header(), plain.header());
        assert_eq!((now.bits, now.grey, &now.icc, now.alpha, &now.how), (was.bits, was.grey, &was.icc, was.alpha, &was.how), "{name}");
        assert_eq!(now.alpha, name.contains("see_through"), "{name}");
        let top = now.top as u32;
        assert!(top > 0, "{name}");
        let mut held = store.frame().unwrap();
        let start = Instant::now();
        store.load(&held).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        if WIDE {
            println!("told: {name}: by rows in {} ms", start.elapsed().as_millis());
        }
        assert!(store.status().error().is_none() && store.status().bands_left() == 0, "{name}");
        let (w, h) = (s.whole.width() as usize, s.whole.height() as usize);
        let levels = s.whole.build_levels(top).unwrap();
        assert!(held.rows() == &levels[top as usize - 1].data[..], "{name}: level {top}");
        // Level 0 again, a region at a time, the last rows first.
        let (reader, px) = (store.region_reader().unwrap(), s.whole.rows());
        for (x0, y0, x1, y1) in [(700, h - 300, w, h), (0, 0, 300, 200), (17, 1130, 1211, 1131), (3, 500, 900, 1200)] {
            let got = reader.read(x0 as u32, y0 as u32, x1 as u32, y1 as u32, &NEVER, 3).unwrap();
            let want: Vec<u8> = (y0..y1).flat_map(|y| px[(y * w + x0) * 3..(y * w + x1) * 3].to_vec()).collect();
            assert!(got == want, "{name}: region ({x0}, {y0}) to ({x1}, {y1})");
        }
        assert!(reader.read(0, 0, 99, 99, &AtomicI32::new(1), 3).is_err(), "{name}: cancelled before it starts");
    }
}

/// From a memory that is too small for the picture to one that has room for all that the
/// ordinary reader holds.
#[test]
fn no_size_is_left_out_between_whole_and_by_rows() {
    let _one = alone();
    let d = Folder::new("between");
    for mut s in samples(&d.0) {
        let px = (s.whole.width() * s.whole.height() * 3) as u64;
        let mut by_rows = 0;
        for tenths in [0, 13, 15, 17, 19, 21, 24, 28, 34, 50] {
            let budget = Budget { ram: (px * tenths / 10).max(s.short.ram), workers: 3 };
            let what = format!("{} of {} MB in {} MB", s.name, px >> 20, budget.ram >> 20);
            let store = Store::open_held(&s.path, budget).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            if let Err(e) = Store::open_to_save(&s.path, budget, How::default()) {
                panic!("{what}, to save: {e:?}");
            }
            by_rows += usize::from(store.header().top > 0);
            if store.header().top == 0 && tenths < 30 {
                let mut held = store.frame().unwrap();
                store.load(&held).unwrap_or_else(|e| panic!("{what}: {e:?}"));
                assert!(held.rows() == s.whole.rows(), "{what}: other pixels");
            }
        }
        assert!((1..9).contains(&by_rows), "{}: {by_rows} of 10 held reduced", s.name);
    }
    assert_eq!(scratch_files(), 0);
}

#[test]
fn saved_they_are_the_same_files() {
    let _one = alone();
    let d = Folder::new("saved");
    let shapes: [(&str, Request); 4] = [
        ("whole", request("jpeg")),
        ("cut out", Request { box_: Some([700.0, 900.0, 601.0, 303.0]), ..request("png") }),
        ("a quarter turn", Request { box_: Some([650.0, 1050.0, 1201.0, 503.0]), angle: 90.0, ..request("tiff") }),
        ("smaller", Request { out_size: Some((300, 420)), ..request("png") }),
    ];
    for s in samples(&d.0) {
        for (shape, req) in &shapes {
            let what = format!("{}, {shape}", s.name);
            let (a, b) = (d.0.join("a.out"), d.0.join("b.out"));
            // (The pixels wanted as well, as 8-bit RGB: so it goes the plain road.)
            let plain = Request { dump_pixels: Some(d.0.join("a.rgb")), ..req.clone() };
            save(&s.path, PLENTY, &plain, &a, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            save(&s.path, s.short, req, &b, &NEVER).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert!(fs::read(&a).unwrap() == fs::read(&b).unwrap(), "{what}: another file");
        }
    }
    assert_eq!(scratch_files(), 0);
}

#[test]
fn a_cancel_is_quick() {
    let _one = alone();
    let d = Folder::new("cancel");
    let mut slowest = (Duration::ZERO, String::new());
    for s in samples(&d.0) {
        for share in [0.02, 0.5] {
            let (name, out) = (&s.name, d.0.join("out.bmp"));
            let took = tries::within(&format!("{name} at {share}"), Duration::from_millis(200), 3, || {
                let (cancel, when) = (Arc::new(AtomicI32::new(0)), Arc::new(Mutex::new(None)));
                let (c, w) = (Arc::clone(&cancel), Arc::clone(&when));
                let progress = Progress::telling(move |x| {
                    if x >= share {
                        w.lock().unwrap().get_or_insert_with(Instant::now);
                        c.store(1, Ordering::Release);
                    }
                });
                let req = Request { progress: Some(Arc::new(progress)), ..request("bmp") };
                match save(&s.path, s.short, &req, &out, &cancel) {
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
    assert_eq!(scratch_files(), 0);
}

/// Cut and changed files: an end, in what there is or in words, and no panic; and as
/// the whole picture's, where that is read.
#[test]
fn damaged_files_end() {
    let _one = alone();
    let d = Folder::new("damaged");
    let (mut shown, mut said, mut refused) = (0, 0, 0);
    let mut x = 0x2545_F491u32;
    let mut next = |n: usize| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as usize % n
    };
    let samples = samples(&d.0);
    for s in &samples {
        let (file, name) = (fs::read(&s.path).unwrap(), &s.name);
        let coded = file.windows(4).position(|w| w == b"mdat").unwrap() + 20;
        for i in 0..12 {
            let mut hurt = file.clone();
            match i {
                0..=2 => hurt.truncate([file.len() - 1, file.len() - (file.len() - coded) / 2, coded / 2][i]),
                3..=5 => hurt[next(coded)] = next(256) as u8,
                _ => (0..1 << (i - 6)).for_each(|_| hurt[coded + next(file.len() - coded)] ^= 1 << next(8)),
            }
            let path = d.0.join(format!("hurt_{name}"));
            fs::write(&path, hurt).unwrap();
            let opened = Store::open_held(&path, s.short);
            let loaded = opened.as_ref().map(|store| store.load(&store.frame().unwrap()));
            let why = match &loaded {
                Ok(Ok(_)) => None,
                Ok(Err(e)) => Some(e),
                Err(e) => Some(*e),
            };
            assert!(why.is_none_or(|e| !e.reason.is_empty() && e.kind != ErrorKind::Internal), "{name} {i}: {why:?}");
            *[&mut shown, &mut said, &mut refused][if loaded.is_err() { 2 } else { why.is_some() as usize }] += 1;
        }
    }
    println!("{shown} shown, {said} damaged, {refused} refused");
    // (Of each some; where nobody decodes a HEIC there are fewer of them.)
    assert!(shown > 2 * samples.len() && said > samples.len(), "of {}", samples.len());
    assert_eq!(scratch_files(), 0);
}

fn fixture(name: &str) -> Vec<u8> {
    fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures").join(name)).unwrap()
}

/// Tiles of odd size (203 x 149), which only chroma that isn't halved can have, turned and
/// cropped so that some 64 rows begin exactly at a tile's edge, from an odd column on.
#[test]
fn rows_that_begin_at_the_edge_of_an_odd_tile() {
    let _one = alone();
    let d = Folder::new("odd");
    let path = d.0.join("odd.avif");
    let mut read = Vec::new();
    for name in ["444", "10_444", "limited_444", "grey", "grey_12", "grey_alpha", "alpha", "grain", "pq", "hlg", "p3", "lossless", "lossless_12", "ycgco"] {
        for props in [vec![irot(1)], vec![irot(3)], vec![irot(3), imir(0)], vec![]] {
            // Columns 11 to 587, rows 5 to 391: 203 is 3 x 64 from the one side, and 6 x 64 from the other.
            let props = [vec![clap(576, 386)], props].concat();
            let file = repeated(&fixture(&format!("avif_{name}.avif")), (598, 396), &props);
            fs::write(&path, &file).unwrap();
            let (mut whole, _) = Store::open(&path, PLENTY).unwrap().load_frame().unwrap_or_else(|e| panic!("{name}: {e:?}"));
            for step in [64, 7] {
                let (w, h, px, _) = avif_rows(&file, 3, step).expect(name).unwrap();
                assert_eq!((w as u32, h as u32), (whole.width(), whole.height()), "{name}");
                assert!(px == whole.rows(), "{name}: other pixels, {step} rows at a time");
            }
        }
        read.push(name);
    }
    assert_eq!(read.len(), 14);
}

/// What isn't there isn't lost: a transparency through which nothing can be seen is no
/// more told of than when the picture is held whole.
#[test]
fn an_opaque_picture_loses_no_transparency() {
    let _one = alone();
    let d = Folder::new("opaque");
    let short = Budget { ram: 24 << 20, workers: 3 };
    let grid = fixture("avif_grid_alpha.avif");
    for (veil, clear) in [(Some(&WHITE[..]), false), (None, true)] {
        let path = d.0.join("veiled.avif");
        fs::write(&path, veiled(&grid, (1501, 4103), &[], veil)).unwrap();
        assert!(Store::open_held(&path, short).unwrap().header().top > 0);
        for req in [request("jpeg"), request("png"), Request { box_: Some([700.0, 900.0, 601.0, 303.0]), ..request("png") }] {
            for budget in [PLENTY, short] {
                let out = d.0.join("a.out");
                let req = Request { ram: Some(budget.ram), ..req.clone() };
                let saved = save(&path, budget, &req, &out, &NEVER).unwrap();
                let what = format!("{} in {} MB: {:?}", req.fmt.key, budget.ram >> 20, saved.lost);
                let told = saved.lost.iter().any(|l| matches!(l, Lost::Transparency | Lost::Memory(_)));
                // (PNG keeps it, if there is the memory.)
                assert_eq!(told, clear && (req.fmt.key == "jpeg" || budget == short), "{what}");
            }
        }
    }
}

/// By rows it takes less than whole, and that is the figure to tell.
#[test]
fn what_stays_refused_says_what_it_takes() {
    let _one = alone();
    let d = Folder::new("refused");
    // In one piece: its planes, three bytes a pixel, and more for the decoder.
    let one = samples(&d.0).into_iter().find(|s| s.name == "one.avif").unwrap();
    for ram in [14, 20] {
        let e = Store::open_held(&one.path, Budget { ram: ram << 20, workers: 3 }).err().unwrap();
        assert_eq!(e.kind, ErrorKind::TooBig);
        let mb = |after: &str| -> f64 { e.reason.split(after).nth(1).and_then(|r| r.split_whitespace().next()).unwrap().parse().unwrap() };
        assert!(e.reason.contains("stored in one piece") && !e.reason.contains("piece by piece"), "{}", e.reason);
        assert!((20.0..34.0).contains(&mb("needs about ")), "{}", e.reason);
        assert!(mb("only ") <= ram as f64, "{}", e.reason);
    }
    // Gigapixels of a few bytes: one tile named again and again.
    fs::write(d.0.join("flat.ppm"), [b"P6
1024 1024
255
".to_vec(), vec![200; 3 << 20]].concat()).unwrap();
    let flat = d.0.join("flat.avif");
    save(&d.0.join("flat.ppm"), PLENTY, &request("avif"), &flat, &NEVER).unwrap();
    let vast = d.0.join("vast.avif");
    fs::write(&vast, repeated(&fs::read(&flat).unwrap(), (48 << 10, 48 << 10), &[])).unwrap();
    let e = Store::open_held(&vast, Budget { ram: 2 << 30, workers: 3 }).err().unwrap();
    assert!(e.kind == ErrorKind::Damaged && e.reason.contains("far too small"), "{e:?}");
}
