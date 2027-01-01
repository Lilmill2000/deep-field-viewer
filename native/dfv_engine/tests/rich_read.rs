//! PNG and TIFF read for the rich road (`rich::read::read`, PHASE6_DESIGN
//! 6.3), on the files of fixtures/make_rich.py and on all of make.py's.
//!
//! - Every file comes as that script worked it out from what tifffile,
//!   imagecodecs, libvips, OpenCV and Pillow read, sample for sample, or as
//!   None; and laid on the page it is the plain road's picture.
//! - So for WebP, AVIF, JPEG XL, JPEG 2000 and GIF (`Store::rich`), and
//!   fixtures/make_rich_codecs.py.
//! - What `export::png::write_rich` wrote comes back.
//! - Damaged files, memory that is refused, and a stop: an error or None, soon.
//! - By hand (`--ignored`): `rich_read_times` measures.
//!
//! A test binary of its own, for its allocator.

mod common;
#[path = "common/tries.rs"]
mod tries;

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicUsize, Ordering};
use std::sync::{RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use common::{fixture, Json, Parser};
use dfv_engine::export::{self, png::write_rich};
use dfv_engine::how::How;
use dfv_engine::rich::{read::read, More, Picture, Samples};
use dfv_engine::{Budget, Error, ErrorKind, Kind, Store};

/// Counts what is held, and refuses memory as a PC that has none left does:
/// `MOST` bytes or more, or the one request, of those for `COUNTED` bytes or
/// more, that brings `LEFT` from 1 to 0.
struct Refusing;

static MOST: AtomicUsize = AtomicUsize::new(usize::MAX);
static LEFT: AtomicIsize = AtomicIsize::new(0);
static HELD: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

/// (Smaller ones are Rust's own: names, boxes, lists of a few entries.)
const COUNTED: usize = 4 << 10;

fn refused(l: Layout) -> bool {
    l.size() >= MOST.load(Ordering::Relaxed) || l.size() >= COUNTED && LEFT.fetch_sub(1, Ordering::Relaxed) == 1
}

fn held(size: usize) {
    PEAK.fetch_max(HELD.fetch_add(size as isize, Ordering::Relaxed) + size as isize, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Refusing {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if refused(l) {
            return std::ptr::null_mut();
        }
        held(l.size());
        System.alloc(l)
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if refused(l) {
            return std::ptr::null_mut();
        }
        held(l.size());
        System.alloc_zeroed(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        HELD.fetch_sub(l.size() as isize, Ordering::Relaxed);
        System.dealloc(p, l)
    }
}

#[global_allocator]
static ALLOCATOR: Refusing = Refusing;

/// Held for reading by every test but those that refuse or measure memory.
static MEMORY: RwLock<()> = RwLock::new(());

fn with_memory() -> RwLockReadGuard<'static, ()> {
    MEMORY.read().unwrap_or_else(|e| e.into_inner())
}

static GO: AtomicI32 = AtomicI32::new(0);

fn kind_of(name: &str) -> Kind {
    match name.rsplit('.').next() {
        Some("tif") => Kind::Tiff,
        Some("apng") => Kind::Apng,
        _ => Kind::Png,
    }
}

fn rich(path: &Path, budget: Budget) -> Result<Option<Picture>, Error> {
    stopped(path, budget, &GO)
}

fn stopped(path: &Path, budget: Budget, stop: &AtomicI32) -> Result<Option<Picture>, Error> {
    let name = path.to_string_lossy();
    if ["png", "tif"].iter().any(|x| name.ends_with(x)) {
        return read(path, kind_of(&name), How::default(), false, budget, stop);
    }
    Ok(Store::open_how(path, budget, How::default())?.rich(false, budget, stop)?.map(|got| got.picture))
}

/// The samples as bytes, in this computer's order.
fn bytes_of(p: &Picture) -> Vec<u8> {
    match &p.samples {
        Samples::U8(s) => s.clone(),
        Samples::U16(s) => s.iter().flat_map(|v| v.to_ne_bytes()).collect(),
        Samples::F32(s) => s.iter().flat_map(|v| v.to_ne_bytes()).collect(),
    }
}

/// The picture on the page (white). The plain road takes the top bytes of 16
/// bits, before this (`cut`: its own TIFF reader) or after (libvips' ways,
/// and a PNG): the two are up to two levels apart.
fn on_the_page(p: &Picture, cut: bool) -> Vec<u8> {
    let c = p.channels();
    let sixteen = p.bits() == 16 && !cut;
    let value = |i: usize| match &p.samples {
        Samples::U8(s) => s[i] as f64,
        Samples::U16(s) if sixteen => s[i] as f64 / 257.0,
        Samples::U16(s) => (s[i] >> 8) as f64,
        Samples::F32(s) => if s[i].is_nan() { 0.0 } else { s[i].clamp(0.0, 1.0) as f64 * 255.0 },
    };
    let mut out = Vec::with_capacity(p.samples.len() / c * 3);
    for i in (0..p.samples.len()).step_by(c) {
        let a = if p.alpha { value(i + 3) / 255.0 } else { 1.0 };
        let whole = |v: f64| if sixteen { (v * 257.0 / 256.0) as u8 } else { (v + 0.5) as u8 };
        out.extend((0..3).map(|k| whole(value(i + k) * a + 255.0 * (1.0 - a))));
    }
    out
}

/// Every file of make_rich.py's list, one after another.
fn index() -> Vec<(String, PathBuf, Json)> {
    listed("index.json")
}

fn listed(list: &str) -> Vec<(String, PathBuf, Json)> {
    let dir = fixture::dir().join("rich");
    let text = fs::read_to_string(dir.join(list))
        .unwrap_or_else(|e| panic!(r"{} ({e}): run .venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make_rich.py", dir.display()));
    let Json::List(list) = Parser::parse(&text) else { panic!("index.json") };
    list.into_iter()
        .map(|e| {
            let name = e.at("name").str().unwrap().to_string();
            let path = match name.strip_prefix("../") {
                Some(plain) => fixture::dir().join(plain),
                None => dir.join(&name),
            };
            (name, path, e.at("rich").clone())
        })
        .collect()
}

#[test]
fn every_file_comes_as_other_programs_read_it() {
    let _m = with_memory();
    let mut wrong = Vec::new();
    let (mut some, mut none, mut left, mut cut_out) = (0, 0, Vec::new(), 0);
    for (name, path, want) in index() {
        let got = match rich(&path, fixture::PLENTY) {
            Ok(got) => got,
            Err(e) => {
                wrong.push(format!("{name}: {e}"));
                continue;
            }
        };
        let plain = fixture::load(&path, fixture::PLENTY);
        let (got, want) = match (got, want.is_null()) {
            (None, true) => {
                none += 1;
                continue;
            }
            (None, false) if plain.as_ref().is_err_and(|e| e.kind == dfv_engine::ErrorKind::Unreadable) => {
                left.push(name); // (A compression that isn't read at all.)
                continue;
            }
            (Some(got), false) => (got, want),
            (got, _) => {
                wrong.push(format!("{name}: {} for {want:?}", if got.is_some() { "a picture" } else { "None" }));
                continue;
            }
        };
        some += 1;
        let n = |k: &str| want.at(k).num().unwrap() as u32;
        let shape = (got.width, got.height, got.bits() as u32, Json::Bool(got.alpha));
        if shape != (n("width"), n("height"), n("bits"), want.at("alpha").clone()) {
            wrong.push(format!("{name}: {shape:?} for {want:?}"));
            continue;
        }
        let file = fixture::dir().join("rich").join(format!("{}.rich", name.trim_start_matches("../")));
        let (have, samples) = (bytes_of(&got), fs::read(file).unwrap());
        if have != samples {
            let at = have.iter().zip(&samples).position(|(a, b)| a != b);
            wrong.push(format!("{name}: other samples from byte {at:?} of {}", have.len()));
            continue;
        }
        // One worker, and little memory to spare: the same.
        let dictionary = if name.contains("lzma") { 32 << 20 } else { 0 };
        let few = Budget { ram: samples.len() as u64 * 4 + fs::metadata(&path).unwrap().len() * 2 + (1 << 20) + dictionary, workers: 1 };
        match rich(&path, few) {
            Ok(Some(again)) if bytes_of(&again) == samples => {}
            other => wrong.push(format!("{name}: on one worker {:?}", other.map(|p| p.is_some()))),
        }
        // Laid on the page: the plain road's picture.
        let hidden = *want.at("hidden") == Json::Bool(true);
        cut_out += hidden as usize;
        match plain {
            Ok((_, rgb, _)) => {
                let off = |cut| on_the_page(&got, cut).iter().zip(&rgb).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                let worst = off(false).min(off(true));
                if rgb.len() != samples.len() / got.channels() / (got.bits() as usize / 8) * 3 || worst > 1 {
                    wrong.push(format!("{name}: on the page {worst} levels from the plain road's"));
                }
            }
            Err(e) => wrong.push(format!("{name}: the plain road: {e}")),
        }
    }
    println!("{some} pictures, {cut_out} of them cut out of the dark, {none} times None, {} left: {}", left.len(), left.join(" "));
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
    assert!(some > 800 && none > 300 && cut_out > 160 && left.is_empty());
}

/// A dark picture cut out, its colours multiplied by an opacity of a half and
/// nothing or a very bright nothing around it: on the plain road each colour is
/// the one it has in the same picture without a cut, half on the page.
#[test]
fn a_dark_cut_out_is_brightened_as_it_is_by_itself() {
    let _m = with_memory();
    let d = Scratch::new("dark");
    let (w, h) = (301, 257);
    let mut alone = picture(w, h, false, 32);
    let Samples::F32(ink) = &mut alone.samples else { unreachable!() };
    ink.iter_mut().for_each(|v| *v *= 0.03);
    let ink = ink.clone();
    let shown = |name: &str, data: &[u8], ram: u64| {
        let path = d.file(name, data);
        assert!(rich(&path, fixture::PLENTY).unwrap().is_none(), "{name}: brightened, so the plain road's");
        fixture::load(&path, Budget { ram, workers: 2 }).unwrap_or_else(|e| panic!("{name}: {e}")).1
    };
    for (packed, rows) in [(Packed::Not, 64), (Packed::Lzw, 64), (Packed::Deflate, 900), (Packed::Deflate, 5 * h as usize)] {
        let bright = shown("alone.tif", &tiff(&alone, packed, rows.min(h as usize)), 1 << 30);
        assert!(bright.iter().map(|&v| v as u64).sum::<u64>() / bright.len() as u64 > 40, "not brightened");
        for hidden in [0.0, 1e6] {
            let mut cut = Picture::blank(w, 5 * h, true, 32).unwrap();
            let Samples::F32(all) = &mut cut.samples else { unreachable!() };
            for (i, px) in all.chunks_exact_mut(4).enumerate() {
                match ink.get(i * 3..i * 3 + 3) {
                    Some(v) => px.copy_from_slice(&[v[0] * 0.5, v[1] * 0.5, v[2] * 0.5, 0.5]),
                    None => px.copy_from_slice(&[hidden, hidden, hidden, 0.0]),
                }
            }
            let mut data = tiff(&cut, packed, rows);
            let at = data.windows(8).rposition(|e| e == [82, 1, 4, 0, 1, 0, 0, 0]).expect("ExtraSamples") + 8;
            data[at] = 1; // (multiplied in)
            for ram in [1 << 30, w as u64 * h as u64 * 5 * 12 + (48 << 20)] {
                let px = shown("cut.tif", &data, ram);
                let off = px.iter().zip(&bright).map(|(a, b)| (*a as f32 - (*b as f32 + 255.0) / 2.0).abs()).fold(0.0, f32::max);
                assert!(off <= 1.5, "{packed:?} {rows} hidden {hidden}: {off} levels away");
                assert!(px[bright.len()..].iter().all(|&v| v == 255), "{packed:?} {rows}: the page");
            }
        }
    }
}

/// Floats whose profile says sRGB are shown as they are, brighter than white as white;
/// others with light over 1 on a scale, asked of what can be seen. Both at once, however
/// the file is packed and read, and on both roads the same: hidden numbers don't count,
/// and one that shows next to nothing as it is, or has numbers past 16, is scaled for all
/// its profile (with opacity: is not).
#[test]
fn a_profile_and_an_opacity_say_how_floats_are_shown() {
    let _m = with_memory();
    let d = Scratch::new("told");
    let (w, h) = (301u32, 700u32);
    let srgb = dfv_engine::export::colour_plan::srgb_profile_bytes();
    let mut files = 0;
    for (most, alpha, icc, as_they_are) in [
        (3.0, false, true, true),
        (3.0, true, true, true),
        (3.0, false, false, false),
        (3.0, true, false, false),
        (90.0, false, true, false),
        (90.0, true, true, false),
        (0.9, false, true, true),
        (0.9, true, false, true),
    ] {
        for hidden in if alpha { &[0.0, 1e6][..] } else { &[0.0] } {
            let mut p = picture(w, h, alpha, 32);
            let c = p.channels();
            let Samples::F32(v) = &mut p.samples else { unreachable!() };
            for (i, px) in v.chunks_exact_mut(c).enumerate() {
                let light = i as f32 / (w * h) as f32 * most;
                px[..3].iter_mut().for_each(|v| *v = 0.02 * most + *v * light);
                if alpha && i % w as usize > 200 {
                    px.copy_from_slice(&[*hidden, *hidden, *hidden, 0.0]);
                } else if alpha {
                    px[3] = if i % 7 == 0 { 0.5 } else { 1.0 };
                }
            }
            let want = on_the_page(&p, false);
            for (packed, rows) in [(Packed::Not, 64), (Packed::Not, 700), (Packed::Lzw, 64), (Packed::Deflate, 700), (Packed::Deflate, 350)] {
                let what = format!("up to {most}, opacity {alpha}, sRGB {icc}, hidden {hidden}, {packed:?} {rows}");
                let path = d.file("told.tif", &tiff_with(&p, packed, rows, 3, icc.then_some(srgb)));
                let there = rich(&path, fixture::PLENTY).unwrap().unwrap_or_else(|| panic!("{what}: nothing"));
                let there = on_the_page(&there, false);
                for ram in [1 << 30, w as u64 * h as u64 * 12 + (48 << 20)] {
                    let (store, px, _) = fixture::load(&path, Budget { ram, workers: 2 }).unwrap_or_else(|e| panic!("{what}: {e}"));
                    let off = |a: &[u8]| a.iter().zip(&px).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                    assert!(off(&there) <= 1, "{what}: {} levels between the roads", off(&there));
                    assert_eq!(off(&want) <= 1, as_they_are, "{what}: {} levels from the numbers", off(&want));
                    let measured = store.header().more.unwrap().measured;
                    assert!(measured.is_none_or(|m| m != as_they_are), "{what}: {measured:?}");
                    files += 1;
                }
            }
        }
    }
    // Colours multiplied by their opacity, and a black that isn't 0: the opacity is undone before
    // the scale, on both roads. So each looks as the same picture whose colours were left alone.
    for kind in ["floats", "i16", "i32"] {
        let whole = |v: f32, top: f64| (v as f64 * top).round().clamp(-top - 1.0, top);
        let file = |multiplied: bool| {
            let mut p = picture(w, h, true, 32);
            let Samples::F32(v) = &mut p.samples else { unreachable!() };
            for (i, px) in v.chunks_exact_mut(4).enumerate() {
                let a = [1.0, 0.5, 0.1, 0.0, 0.9][i % 5];
                let by = if multiplied { a } else { 1.0 };
                let (least, most) = if kind == "floats" { (-0.1, 1.0) } else { (-1.0, 1.0) };
                px[..3].iter_mut().for_each(|v| *v = (least + *v * (most - least)) * by);
                px[3] = a;
            }
            let v = std::mem::take(v);
            p.samples = match kind {
                "i16" => Samples::U16(v.iter().map(|&v| whole(v, 32767.0) as i16 as u16).collect()),
                "i32" => Samples::F32(v.iter().map(|&v| f32::from_bits(whole(v, 2147483647.0) as i32 as u32)).collect()),
                _ => Samples::F32(v),
            };
            p
        };
        let format = if kind == "floats" { 3 } else { 2 };
        for (packed, rows) in [(Packed::Not, 64), (Packed::Not, 700), (Packed::Lzw, 64), (Packed::Deflate, 700)] {
            let mut both = Vec::new();
            for multiplied in [false, true] {
                let what = format!("{kind}, multiplied {multiplied}, {packed:?} {rows}");
                let mut data = tiff_of(&file(multiplied), packed, rows, format);
                if multiplied {
                    let ifd = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize + 2;
                    let at = data[ifd..].chunks(12).position(|e| e[..2] == 338u16.to_le_bytes()).unwrap() * 12 + ifd;
                    data[at + 8] = 1;
                }
                let path = d.file("apart.tif", &data);
                let mut there = rich(&path, fixture::PLENTY).unwrap().unwrap_or_else(|| panic!("{what}: nothing"));
                // (The plain road rounds these to 8 bits; of 16 without a sign it takes the upper 8.)
                if let Samples::U16(v) = &there.samples {
                    there.samples = Samples::F32(v.iter().map(|&v| v as f32 / 65535.0).collect());
                }
                let there = on_the_page(&there, false);
                let px = fixture::load(&path, Budget { ram: 1 << 30, workers: 2 }).unwrap_or_else(|e| panic!("{what}: {e}")).1;
                let off = there.iter().zip(&px).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
                assert!(off <= 1, "{what}: {off} levels between the roads");
                both.push(there);
                files += 1;
            }
            let off = both[0].iter().zip(&both[1]).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(off <= 1, "{kind}, {packed:?} {rows}: {off} levels from the one left alone");
        }
    }
    println!("{files} loads");
}

/// A strip that isn't in the file of a picture with opacity can be seen through on both
/// roads: the page is there. Without opacity it is black.
#[test]
fn a_strip_left_out_can_be_seen_through() {
    let _m = with_memory();
    let d = Scratch::new("left-out");
    let (w, h, rows) = (101u32, 300u32, 100usize);
    for (alpha, bits, packed) in [(true, 8, Packed::Not), (true, 8, Packed::Lzw), (true, 16, Packed::Deflate), (true, 32, Packed::Lzw), (false, 8, Packed::Lzw), (false, 16, Packed::Deflate), (false, 32, Packed::Not)] {
        let what = format!("opacity {alpha}, {bits} bits, {packed:?}");
        let mut data = tiff(&picture(w, h, alpha, bits), packed, rows);
        // (The second strip's place and its length become 0.)
        let ifd = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        for tag in [273u16, 279] {
            let at = data[ifd + 2..].chunks(12).position(|e| e[..2] == tag.to_le_bytes()).unwrap() * 12 + ifd + 2;
            let list = u32::from_le_bytes(data[at + 8..at + 12].try_into().unwrap()) as usize;
            data[list + 4..list + 8].fill(0);
        }
        let path = d.file("left-out.tif", &data);
        let hole = rows * w as usize * 3..2 * rows * w as usize * 3;
        let (_, px, _) = fixture::load(&path, fixture::PLENTY).unwrap_or_else(|e| panic!("{what}: {e}"));
        let page = if alpha { 255 } else { 0 };
        assert!(px[hole.clone()].iter().all(|&v| v == page), "{what}");
        if let Some(p) = rich(&path, fixture::PLENTY).unwrap() {
            let there = on_the_page(&p, bits == 16);
            assert!(there[hole].iter().all(|&v| v == page), "{what}: the rich road");
        } else {
            assert!(!alpha && bits == 8, "{what}: nothing rich");
        }
    }
}

/// How far the samples are from `want`'s, of the same kind; what can't be seen
/// at all doesn't count, unless they are to be the very same (`near` 0).
fn furthest(p: &Picture, want: &[u8], near: f64) -> f64 {
    let value = |i: usize| match &p.samples {
        Samples::U8(s) => (s[i] as f64, want[i] as f64),
        Samples::U16(s) => (s[i] as f64, u16::from_le_bytes([want[2 * i], want[2 * i + 1]]) as f64),
        Samples::F32(s) => (s[i] as f64, f32::from_le_bytes(want[4 * i..4 * i + 4].try_into().unwrap()) as f64),
    };
    let c = p.channels();
    (0..p.samples.len()).filter(|i| near == 0.0 || !p.alpha || i % c == 3 || value(i - i % c + 3).1 > 0.0).map(|i| (value(i).0 - value(i).1).abs()).fold(0.0, f64::max)
}

#[test]
fn the_other_kinds_come_as_other_programs_read_them() {
    let _m = with_memory();
    let mut wrong = Vec::new();
    let (mut some, mut by_others, mut none, mut damaged, mut opaque) = (0, 0, 0, 0, 0);
    for (name, path, want) in listed("codecs.json") {
        let plain = fixture::load(&path, fixture::PLENTY);
        let read = |floats, budget| Store::open_how(&path, budget, How::default()).and_then(|s| s.rich(floats, budget, &GO));
        let got = read(false, fixture::PLENTY);
        let Ok((store, rgb, _)) = plain else {
            if matches!(got, Ok(Some(_))) {
                wrong.push(format!("{name}: a picture, where the plain road has none"));
            }
            continue;
        };
        let more = store.header().more;
        let sound = store.status().warning().is_none();
        let got = match got {
            Ok(Some(got)) => got.picture,
            // (Only the pixels say that a fourth channel is no opacity.)
            Ok(None) if !sound || more.is_none() || store.header().opaque.is() => {
                // (GIF: every row and pixel is there.)
                let unsaid = !want.is_null() && (want.at("bits").num() != Some(8.0) || !name.ends_with(".gif") && *want.at("alpha") == Json::Bool(true));
                if sound && unsaid {
                    wrong.push(format!("{name}: None for {want:?}"));
                }
                none += sound as usize;
                damaged += !sound as usize;
                continue;
            }
            other => {
                wrong.push(format!("{name}: {:?}, though its header says {more:?}, sound {sound}", other.map(|g| g.is_some())));
                continue;
            }
        };
        some += 1;
        let Some(More { alpha, bits, .. }) = more else {
            wrong.push(format!("{name}: a picture that its header says nothing of"));
            continue;
        };
        if (got.alpha, got.bits()) != (alpha, bits.min(16)) || (got.width, got.height) != (store.header().width, store.header().height) {
            wrong.push(format!("{name}: {} x {}, alpha {}, {} bits, for {more:?}", got.width, got.height, got.alpha, got.bits()));
            continue;
        }
        let floats = read(true, fixture::PLENTY).unwrap().unwrap();
        assert_eq!(floats.picture.bits(), bits, "{name}");
        assert_eq!(floats.light, bits == 32 && name.contains("linear") || floats.light && !name.contains("rich/"), "{name}");
        // One worker: the same.
        let again = read(false, Budget { ram: 1 << 30, workers: 1 }).unwrap().unwrap().picture;
        if again != got {
            wrong.push(format!("{name}: another picture on one worker"));
        }
        // On the page it is the plain road's picture. (Which takes 8 bits of the
        // colour, and of the opacity, and then of the two: here and there that is one more.)
        let off = |cut| {
            let page = on_the_page(&got, cut);
            let off = page.iter().zip(&rgb).map(|(a, b)| a.abs_diff(*b));
            let further = off.clone().filter(|&d| d > 1).count();
            off.max().unwrap_or(0).saturating_sub((further * 1000 < page.len()) as u8)
        };
        let worst = off(false).min(off(true));
        if rgb.len() != got.samples.len() / got.channels() * 3 || worst > 1 {
            wrong.push(format!("{name}: on the page {worst} levels from the plain road's"));
        }
        // Said while the plain road read it: whether anything is seen through.
        let least = if alpha { on_the_page(&Picture { samples: alone(&got), ..got.clone() }, false).into_iter().max().unwrap() } else { 0 };
        if alpha && (least == 0) != store.header().opaque.is() {
            wrong.push(format!("{name}: opaque: {}, though it is seen through by {least}", store.header().opaque.is()));
        }
        opaque += (alpha && least == 0) as usize;
        if want.is_null() {
            continue;
        }
        by_others += 1;
        let compared = if want.at("bits").num() == Some(32.0) { &floats.picture } else { &got };
        let shape = (compared.width as f64, compared.height as f64, compared.bits() as f64);
        let n = |k: &str| want.at(k).num().unwrap();
        if shape != (n("width"), n("height"), n("bits")) || Json::Bool(compared.alpha) != *want.at("alpha") {
            wrong.push(format!("{name}: {shape:?}, alpha {} for {want:?}", compared.alpha));
            continue;
        }
        let samples = fs::read(fixture::dir().join("rich").join(format!("{}.rich", name.trim_start_matches("../")))).unwrap();
        let far = furthest(compared, &samples, n("near"));
        if far > n("near") {
            wrong.push(format!("{name}: samples {far} away, {} at most", n("near")));
        }
    }
    println!("{some} pictures, {by_others} of them as others read them, {opaque} opaque; {none} times None, {damaged} damaged");
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
    assert!(some > 100 && by_others > 70 && none > 60 && opaque > 3);
}

/// The opacity as a picture of its own: black where all is there.
fn alone(p: &Picture) -> Samples {
    let mut samples = p.samples.clone();
    match &mut samples {
        Samples::U8(s) => s.chunks_exact_mut(4).for_each(|p| p[..3].fill(0)),
        Samples::U16(s) => s.chunks_exact_mut(4).for_each(|p| p[..3].fill(0)),
        Samples::F32(s) => s.chunks_exact_mut(4).for_each(|p| p[..3].fill(0.0)),
    }
    samples
}

/// Noise, slopes and flat colour, with every opacity.
fn picture(w: u32, h: u32, alpha: bool, bits: u8) -> Picture {
    let mut p = Picture::blank(w, h, alpha, bits).unwrap();
    let c = p.channels();
    let mut r = 0x9E37_79B9_7F4A_7C15u64;
    let mut v = |i: usize| -> u16 {
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        let (x, y) = (i / c % w as usize, i / c / w as usize);
        match (x * 3 / w as usize + y * 3 / h as usize) % 3 {
            0 => (r >> 24) as u16,
            1 => (x * 97 + y * 311 + i % c * 9000) as u16,
            _ => [60_000, 1, 513, 40_000][i % c],
        }
    };
    match &mut p.samples {
        Samples::U8(s) => s.iter_mut().enumerate().for_each(|(i, s)| *s = (v(i) >> 8) as u8),
        Samples::U16(s) => s.iter_mut().enumerate().for_each(|(i, s)| *s = v(i)),
        Samples::F32(s) => s.iter_mut().enumerate().for_each(|(i, s)| *s = v(i) as f32 / 65535.0),
    }
    p
}

/// A folder of its own, gone with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let d = std::env::temp_dir().join(format!("dfv-rich-read-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }

    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, data).unwrap();
        path
    }

    /// The app's own PNG of `p`.
    fn ours(&self, name: &str, p: &Picture) -> PathBuf {
        let path = self.0.join(name);
        write_rich(&path, p, p.whole(), None, 300.0, 8, &GO).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The app's own PNG without its mark: what any program might have written.
fn unmarked(png: &[u8]) -> Vec<u8> {
    let at = png.windows(4).position(|w| w == b"dfSL").expect("dfSL") - 4;
    let n = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
    [&png[..at], &png[at + 12 + n..]].concat()
}

/// How the strips of `tiff` are packed: nothing really is, so that a test needs no encoder.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Packed {
    Not,
    /// The table starts anew before it has an entry of more than 9 bits.
    Lzw,
    /// Stored blocks.
    Deflate,
    PackBits,
}

/// The tag of the colour profile: bytes, all others here are LONGs.
const PROFILE: u16 = 34675;

/// A little-endian TIFF of `p` in strips of `rows` rows.
fn tiff(p: &Picture, packed: Packed, rows: usize) -> Vec<u8> {
    tiff_of(p, packed, rows, if p.bits() == 32 { 3 } else { 1 })
}

/// The same, whose samples are of the kind `format` (1: whole numbers, 3: floats).
fn tiff_of(p: &Picture, packed: Packed, rows: usize, format: u32) -> Vec<u8> {
    tiff_with(p, packed, rows, format, None)
}

/// The same with a profile.
fn tiff_with(p: &Picture, packed: Packed, rows: usize, format: u32, icc: Option<&[u8]>) -> Vec<u8> {
    let raw = bytes_of(p);
    let row = raw.len() / p.height as usize;
    let mut out = b"II*\0\0\0\0\0".to_vec();
    let (mut offsets, mut counts) = (Vec::new(), Vec::new());
    for strip in raw.chunks(rows * row) {
        offsets.push(out.len() as u32);
        match packed {
            Packed::Not => out.extend_from_slice(strip),
            Packed::Lzw => {
                let (mut acc, mut bits) = (0u64, 0);
                let mut put = |code: u16, out: &mut Vec<u8>| {
                    acc = acc << 9 | code as u64;
                    bits += 9;
                    while bits >= 8 {
                        bits -= 8;
                        out.push((acc >> bits) as u8);
                    }
                };
                for part in strip.chunks(250) {
                    put(256, &mut out);
                    part.iter().for_each(|&b| put(b as u16, &mut out));
                }
                put(257, &mut out);
                put(0, &mut out);
            }
            Packed::Deflate => {
                out.extend([0x78, 0x01]);
                let blocks = strip.chunks(65535);
                let last = blocks.len() - 1;
                for (i, block) in blocks.enumerate() {
                    let n = block.len() as u16;
                    out.push((i == last) as u8);
                    out.extend(n.to_le_bytes());
                    out.extend((!n).to_le_bytes());
                    out.extend_from_slice(block);
                }
                let (mut a, mut b) = (1u32, 0u32);
                for part in strip.chunks(5000) {
                    for &v in part {
                        a += v as u32;
                        b += a;
                    }
                    (a, b) = (a % 65521, b % 65521);
                }
                out.extend((b << 16 | a).to_be_bytes());
            }
            Packed::PackBits => strip.chunks(128).for_each(|run| {
                out.push(run.len() as u8 - 1);
                out.extend_from_slice(run);
            }),
        }
        counts.push(out.len() as u32 - offsets.last().unwrap());
        out.resize(out.len().next_multiple_of(2), 0);
    }
    let c = p.channels() as u32;
    let bits = p.bits() as u32;
    let code = match packed {
        Packed::Not => 1,
        Packed::Lzw => 5,
        Packed::Deflate => 8,
        Packed::PackBits => 32773,
    };
    let mut tags: Vec<(u16, Vec<u32>)> = vec![
        (256, vec![p.width]), (257, vec![p.height]), (258, vec![bits; c as usize]), (259, vec![code]), (262, vec![2]), (273, offsets),
        (277, vec![c]), (278, vec![rows as u32]), (279, counts), (339, vec![format; c as usize]),
    ];
    if p.alpha {
        tags.insert(9, (338, vec![2]));
    }
    tags.extend(icc.map(|icc| (PROFILE, icc.iter().map(|&b| b as u32).collect())));
    let mut ifd = (tags.len() as u16).to_le_bytes().to_vec();
    for (tag, values) in tags {
        let field = if values.len() == 1 {
            values[0]
        } else {
            let at = out.len() as u32;
            match tag {
                PROFILE => out.extend(values.iter().map(|&v| v as u8)),
                _ => values.iter().for_each(|v| out.extend(v.to_le_bytes())),
            }
            out.resize(out.len().next_multiple_of(2), 0);
            at
        };
        ifd.extend(tag.to_le_bytes());
        ifd.extend(if tag == PROFILE { 7u16 } else { 4 }.to_le_bytes());
        ifd.extend((values.len() as u32).to_le_bytes());
        ifd.extend(field.to_le_bytes());
    }
    ifd.extend([0; 4]);
    let at = out.len() as u32;
    out[4..8].copy_from_slice(&at.to_le_bytes());
    out.extend(ifd);
    out
}

#[test]
fn what_was_written_comes_back() {
    let _m = with_memory();
    let d = Scratch::new("back");
    for (alpha, bits) in [(false, 8), (true, 8), (false, 16), (true, 16)] {
        for (w, h) in [(1, 1), (1, 700), (700, 1), (333, 257), (1601, 1203)] {
            let p = picture(w, h, alpha, bits);
            let ours = d.ours("p.png", &p);
            let bare = d.file("bare.png", &unmarked(&fs::read(&ours).unwrap()));
            for workers in [1, 3, 16] {
                for file in [&ours, &bare] {
                    let got = rich(file, Budget { ram: 1 << 30, workers }).unwrap();
                    let want = ((alpha, bits) != (false, 8)).then_some(&p);
                    assert!(got.as_ref() == want, "{alpha} {bits} {w} x {h} on {workers}: {}", file.display());
                }
            }
        }
    }
    let p = picture(701, 907, true, 16);
    // A damaged slab, an empty name, another kind: nothing to save richly.
    let mut data = fs::read(d.ours("p.png", &p)).unwrap();
    let middle = data.len() / 2;
    data[middle] ^= 1;
    assert_eq!(rich(&d.file("bad.png", &data), fixture::PLENTY).unwrap(), None);
    let ours = d.ours("p.png", &p);
    assert_eq!(read(&ours, Kind::Bmp, How::default(), false, fixture::PLENTY, &GO).unwrap(), None);
    assert_eq!(rich(&d.0.join("none.png"), fixture::PLENTY).unwrap_err().kind, ErrorKind::FileNotFound);
    assert_eq!(rich(&d.0.join("none.tif"), fixture::PLENTY).unwrap_err().kind, ErrorKind::FileNotFound);
    for packed in [Packed::Not, Packed::Lzw, Packed::Deflate, Packed::PackBits] {
        for rows in [1, 100, 907] {
            let file = d.file("p.tif", &tiff(&p, packed, rows));
            assert!(rich(&file, fixture::PLENTY).unwrap().as_ref() == Some(&p), "{packed:?} {rows}");
            // More than there is memory for: said before any is taken.
            let e = rich(&file, Budget { ram: 1 << 20, workers: 4 }).unwrap_err();
            assert_eq!(e.kind, ErrorKind::TooBig, "{e}");
        }
    }
}

/// `p`'s samples of 16 bits, as floats of which 1 is `white`; or their bits those of whole numbers of 32.
fn wide(p: &Picture, white: Option<f32>) -> Picture {
    let Samples::U16(s) = &p.samples else { panic!("16 bits") };
    let of = |&v: &u16| white.map_or(f32::from_bits(v as u32 * 65537), |white| v as f32 / 65535.0 * white);
    Picture { samples: Samples::F32(s.iter().map(of).collect()), ..p.clone() }
}

/// For a target that takes floats, the file's own: too dark to be seen or
/// brighter than white. For any other, None and a scale of their own.
#[test]
fn floats_as_they_are() {
    let _m = with_memory();
    let d = Scratch::new("floats");
    for alpha in [false, true] {
        let p = picture(301, 203, alpha, 16);
        for (white, other) in [(1.0, true), (0.02, false), (3.0, true)] {
            let p = wide(&p, Some(white));
            for (packed, rows) in [(Packed::Not, 203), (Packed::Lzw, 9), (Packed::Deflate, 203)] {
                let file = d.file("p.tif", &tiff(&p, packed, rows));
                let got = read(&file, Kind::Tiff, How::default(), true, Budget { ram: 1 << 30, workers: 3 }, &GO).unwrap();
                assert!(got.as_ref() == Some(&p), "{alpha} {white} {packed:?}");
                let got = rich(&file, fixture::PLENTY).unwrap();
                assert_eq!((got.is_some(), got.as_ref() == Some(&p)), (other, white == 1.0), "{alpha} {white} {packed:?}");
            }
        }
    }
    // It changes nothing for whole numbers, nor for other kinds of file.
    let p = picture(301, 203, true, 16);
    let whole = d.file("whole.tif", &tiff_of(&wide(&p, None), Packed::Not, 203, 1));
    for file in [whole, d.ours("p.png", &p), d.file("p.tif", &tiff(&p, Packed::Lzw, 9))] {
        assert!(read(&file, kind_of(&file.to_string_lossy()), How::default(), true, fixture::PLENTY, &GO).unwrap().as_ref() == Some(&p), "{}", file.display());
    }
}

/// An opacity that no pixel has (ExtraSamples says so, SamplesPerPixel not):
/// there is none, whichever reader takes the file.
#[test]
fn an_opacity_that_is_not_there() {
    let _m = with_memory();
    let d = Scratch::new("extra");
    for bits in [8, 16, 32] {
        for packed in [Packed::Not, Packed::Lzw] {
            let mut file = tiff(&picture(67, 5000, true, bits), packed, 5000);
            let at = (0..file.len()).rev().find(|&i| file[i..].starts_with(&[82, 1, 4, 0, 1, 0, 0, 0])).unwrap();
            file[at + 2..at + 12].copy_from_slice(&[3, 0, 2, 0, 0, 0, 0, 0, 2, 0]);
            let file = d.file("p.tif", &file);
            let got = rich(&file, fixture::PLENTY).unwrap();
            assert_eq!(got.map(|p| p.alpha), (bits != 8).then_some(false), "{bits} {packed:?}");
            match fixture::load(&file, fixture::PLENTY) {
                Ok((_, rgb, _)) => assert_eq!(rgb.len(), 67 * 5000 * 3),
                Err(e) => assert!(e.kind != ErrorKind::Internal, "{bits} {packed:?}: {e}"),
            }
        }
    }
}

/// What the numbers take that say where white is: up to 8 million of them,
/// more than the picture has. They are gone before it is made, or are measured in it.
#[test]
fn the_scale_of_a_small_picture() {
    let _all = MEMORY.write().unwrap_or_else(|e| e.into_inner());
    let d = Scratch::new("scale");
    for alpha in [false, true] {
        let p = picture(1801, 1403, alpha, 16);
        let px = 1801 * 1403 * p.channels();
        for (format, wide, bits) in [(3, wide(&p, Some(1.0)), 32), (1, wide(&p, None), 16)] {
            for (packed, rows) in [(Packed::Not, 1403), (Packed::Lzw, 9), (Packed::Deflate, 1403)] {
                let data = tiff_of(&wide, packed, rows, format);
                let packed_bytes = if packed == Packed::Not { 0 } else { data.len() };
                let file = d.file("p.tif", &data);
                drop(data);
                let budget = |ram| Budget { ram, workers: 4 };
                let before = HELD.load(Ordering::Relaxed);
                PEAK.store(before, Ordering::Relaxed);
                let got = rich(&file, budget(1 << 30)).unwrap().unwrap();
                let peak = (PEAK.load(Ordering::Relaxed) - before) as usize;
                assert_eq!(got.bits(), bits);
                assert!(got == if format == 3 { wide.clone() } else { p.clone() });
                let (size, sample) = (px * bits as usize / 8, if format == 1 || packed == Packed::Not { px * 4 } else { 0 });
                println!("{packed:?} of {} {}: {:.1} MB, the picture has {:.1}", p.channels(), if format == 3 { "floats" } else { "whole numbers" }, peak as f64 / 1e6, size as f64 / 1e6);
                assert!(peak <= size.max(sample) / 10 * 11 + packed_bytes, "{alpha} {format} {packed:?}: {peak} for {size}");
                if (format, packed) == (1, Packed::Lzw) {
                    continue; // (64 of its 156 strips are enough.)
                }
                // Asked for before it is taken.
                let r = rich(&file, budget((sample.max(size) as f64 / 0.6) as u64 - 1000));
                assert!(r.is_err_and(|e| e.kind == ErrorKind::TooBig), "{alpha} {format} {packed:?}");
            }
        }
    }
}

/// A 24-megapixel picture of 16 bits with opacity, on a PC with 2 cores and
/// half a gigabyte to spare: the picture, a tenth more, and the file's
/// compressed bytes.
#[test]
fn a_big_picture_on_a_small_pc() {
    let _all = MEMORY.write().unwrap_or_else(|e| e.into_inner());
    let d = Scratch::new("small");
    let p = picture(6000, 4000, true, 16);
    let ours = d.ours("ours.png", &p);
    let mut files = vec![d.file("bare.png", &unmarked(&fs::read(&ours).unwrap())), ours];
    for (packed, rows) in [(Packed::Not, 4000), (Packed::Lzw, 5), (Packed::Lzw, 4000), (Packed::Deflate, 64), (Packed::PackBits, 21)] {
        files.push(d.file(&format!("{packed:?}{rows}.tif"), &tiff(&p, packed, rows)));
    }
    let size = 6000 * 4000 * 8;
    for workers in [2, 16] {
        for file in &files {
            let packed = if file.ends_with("Not4000.tif") { 0 } else { fs::metadata(file).unwrap().len() as isize };
            let before = HELD.load(Ordering::Relaxed);
            PEAK.store(before, Ordering::Relaxed);
            let got = rich(file, Budget { ram: 512 << 20, workers }).unwrap();
            let peak = PEAK.load(Ordering::Relaxed) - before;
            assert!(got.as_ref() == Some(&p), "{}", file.display());
            println!("{workers:2} workers, {:12} {:6.1} MB over the picture's {}", file.file_name().unwrap().to_string_lossy(), (peak - size) as f64 / 1e6, size / 1_000_000);
            assert!(peak <= size + size / 10 + packed, "{}: {peak} bytes", file.display());
        }
    }
}

#[test]
fn memory_that_is_refused_is_an_error() {
    let _all = MEMORY.write().unwrap_or_else(|e| e.into_inner());
    let d = Scratch::new("memory");
    let p = picture(601, 503, true, 16);
    let ours = d.ours("ours.png", &p);
    let big = fs::read(d.ours("big.png", &picture(1501, 1203, true, 16))).unwrap(); // (inflated on several threads)
    let mut files = vec![d.file("big.png", &unmarked(&big)), d.file("bare.png", &unmarked(&fs::read(&ours).unwrap())), ours, d.file("float.tif", &tiff(&picture(601, 503, true, 32), Packed::Deflate, 50))];
    files.extend([Packed::Not, Packed::Lzw, Packed::Deflate].map(|k| d.file(&format!("{k:?}.tif"), &tiff(&p, k, 50))));
    let made = fixture::dir().join("rich");
    files.extend(
        ["rgba16_adam7.png", "rgba16_turn6.png", "palette8_clear.png", "greya16_planar_lzw_p.tif", "rgba16_pre_tile_zlib_p.tif", "rgbah_tile_zlib_p.tif", "rgb_12bits.tif", "rgbd_strip_lzw_p.tif", "palette_deep.tif"]
            .map(|n| made.join(n)),
    );
    files.extend(
        ["webp_exact_turn6.webp", "webp_lossy_turn1.webp", "avif_exact_10.avif", "avif_grid_alpha_10.avif", "jxl_groups16.jxl", "jp2_exact_rgba16.jp2", "gif_holes_lace.gif"].map(|n| made.join(n)),
    );
    let budget = Budget { ram: 1 << 30, workers: 4 };
    for file in &files {
        let name = file.file_name().unwrap().to_string_lossy();
        let whole = rich(file, budget).unwrap().unwrap_or_else(|| panic!("{name}")); // (the pool's threads are there from now on)
        MOST.store(whole.samples.len() * whole.bits() as usize / 8, Ordering::SeqCst);
        let r = rich(file, budget);
        MOST.store(usize::MAX, Ordering::SeqCst);
        // (A GIF's is told before from one that is damaged by its size.)
        assert_eq!(r.unwrap_err().kind, ErrorKind::Memory, "{name}: the picture itself");
        // (These are decoded as on the plain road, whose small tables are taken for granted.)
        if !name.ends_with(".png") && !name.ends_with(".tif") {
            continue;
        }
        let (mut n, mut managed) = (0, 0);
        loop {
            n += 1;
            LEFT.store(n, Ordering::SeqCst);
            let r = rich(file, budget);
            if LEFT.swap(0, Ordering::SeqCst) > 0 {
                assert!(r.unwrap().as_ref() == Some(&whole), "{name}: another picture afterwards");
                break;
            }
            // (A stretch of a PNG that a worker has no memory for is inflated in
            // order, a float TIFF without room for its picture yet is measured first.)
            match r {
                Err(e) if e.kind == ErrorKind::Memory => {}
                Ok(Some(p)) if p == whole => managed += 1,
                other => panic!("{name}: request {n}: {:?}", other.map(|p| p.is_some())),
            }
        }
        println!("{name}: {} requests refused in turn, {managed} of them done without", n - 1);
    }
}

/// Stopped somewhere on its way: it returns within 50 ms, whatever the file.
/// (Beside other programs everything takes longer: then in less than half of
/// what was left to do. Giving the picture's memory back is part of it. dav1d can't be
/// stopped inside a coded picture, so an AVIF's stop waits for that one.)
#[test]
fn a_stop_is_heard() {
    let _alone = MEMORY.write().unwrap_or_else(|e| e.into_inner());
    let d = Scratch::new("stop");
    let p = picture(6000, 4000, true, 16);
    let ours = d.ours("ours.png", &p);
    let mut files = vec![d.file("bare.png", &unmarked(&fs::read(&ours).unwrap())), ours];
    for (packed, rows) in [(Packed::Not, 4000), (Packed::Lzw, 5), (Packed::Lzw, 4000), (Packed::Deflate, 4000), (Packed::PackBits, 4000)] {
        files.push(d.file(&format!("{packed:?}{rows}.tif"), &tiff(&p, packed, rows)));
    }
    // Small ones whose scale has to be measured.
    let (big, p) = (files.len(), picture(1801, 1403, true, 16));
    files.push(d.file("floats.tif", &tiff(&wide(&p, Some(1.0)), Packed::Not, 1403)));
    files.push(d.file("floats_lzw.tif", &tiff(&wide(&p, Some(1.0)), Packed::Lzw, 9)));
    files.push(d.file("whole.tif", &tiff_of(&wide(&p, None), Packed::Not, 1403, 1)));
    // The other kinds. (libwebp's lossless one can't be stopped: a WebP of the other.)
    let from = d.ours("from.png", &picture(3000, 2000, true, 16));
    for (key, ext) in [("webp", "webp"), ("jxl", "jxl"), ("avif", "avif"), ("jp2", "jp2")] {
        let (store, to) = (std::sync::Arc::new(Store::open_to_save(&from, fixture::PLENTY, How::default()).unwrap()), d.0.join(format!("p.{ext}")));
        let req = export::Request { quality: Some(90), threads: 8, ..export::Request::new(export::formats::save(key).unwrap()) };
        assert_eq!(export::save(&store, &req, &to, &GO).unwrap().phases.road, export::Road::Rich, "{key}");
        files.push(to);
    }
    for (i, file) in files.iter().enumerate() {
        let name = file.file_name().unwrap().to_string_lossy();
        let budget = Budget { ram: 4 << 30, workers: if i < big { 2 } else { 1 } };
        let once = |_| {
            let start = Instant::now();
            rich(file, budget).unwrap().unwrap();
            start.elapsed()
        };
        // (Other work on the PC takes a stop as much time as a read: on GitHub's Intel Mac an AVIF
        // whose whole read took 697 ms once needed 795 for a stop, 2026-12-25.)
        tries::tried(&name, budget.workers, || -> Result<(), tries::Miss> {
            let whole = (0..3).map(once).min().unwrap();
            let (mut late, mut soon): (Vec<Duration>, usize) = (Vec::new(), 0);
            for part in [0.1, 0.3, 0.5, 0.2, 0.4, 0.15, 0.25] {
                let (stop, done) = (AtomicI32::new(0), AtomicBool::new(false));
                std::thread::scope(|s| {
                    let at = s.spawn(|| {
                        std::thread::sleep(whole.mul_f64(part));
                        stop.store(1, Ordering::SeqCst);
                        (Instant::now(), done.load(Ordering::SeqCst))
                    });
                    let r = stopped(file, budget, &stop);
                    let end = Instant::now();
                    done.store(true, Ordering::SeqCst);
                    let (at, over) = at.join().unwrap();
                    match r {
                        Err(e) if e.kind == ErrorKind::Cancelled => {
                            late.push(end.saturating_duration_since(at));
                            soon += (late[late.len() - 1] < Duration::from_millis(50).max(whole.mul_f64((1.0 - part) / 2.0))) as usize;
                        }
                        Ok(Some(_)) if over || end.saturating_duration_since(at) < Duration::from_millis(50) => {}
                        // (Not heard; or all that was left was to let go of the file.)
                        Ok(Some(_)) => late.push(end - at),
                        other => panic!("{name}: {:?}", other.map(|p| p.is_some())),
                    }
                });
            }
            let said = format!("{name}: {whole:?}; stopped after {late:?}");
            // (A small one may be done before the other thread has its turn, on a virtual machine any that is quick.)
            if !(late.len() >= 3 || i >= big || whole < Duration::from_millis(200)) {
                return Err(tries::raced(said));
            }
            if !(soon > late.len() / 2 || late.is_empty()) {
                return Err(said.into());
            }
            println!("{said}");
            Ok(())
        });
    }
}

/// A file may list more strips than its picture has: those past its end say
/// nothing, not of its scale either.
#[test]
fn more_strips_than_the_picture_has() {
    let _all = with_memory();
    let d = Scratch::new("surplus");
    let budget = Budget { ram: 1 << 30, workers: 4 };
    let mut taken = 0;
    for (alpha, format, packed) in [false, true].into_iter().flat_map(|a| [1, 3].map(|f| (a, f))).flat_map(|(a, f)| [Packed::Not, Packed::Lzw, Packed::Deflate].map(|p| (a, f, p))) {
        let p = picture(60, 96, alpha, 16);
        let all = wide(&p, (format == 3).then_some(3.0));
        for height in [16, 15] {
            let mut data = tiff_of(&all, packed, 16, format);
            // ImageLength is the second of its tags.
            let at = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize + 2 + 12;
            assert_eq!(data[at..at + 2], 257u16.to_le_bytes());
            data[at + 8..at + 12].copy_from_slice(&(height as u32).to_le_bytes());
            let mut alone = all.clone();
            alone.height = height as u32;
            let Samples::F32(s) = &mut alone.samples else { unreachable!() };
            s.truncate(60 * height * p.channels());
            let alone = rich(&d.file("alone.tif", &tiff_of(&alone, packed, 16, format)), budget).unwrap();
            let got = rich(&d.file("surplus.tif", &data), budget).unwrap();
            assert!(got == alone, "{alpha} {format} {packed:?} {height}");
            taken += alone.is_some() as u32;
        }
    }
    assert!(taken >= 12, "{taken} of 24");
}

/// 2,000 damaged copies of each format: a picture, None or an error, soon,
/// and no more memory than an open may take.
#[test]
fn damaged_files_end_well() {
    let _all = MEMORY.write().unwrap_or_else(|e| e.into_inner());
    let d = Scratch::new("damaged");
    let made = fixture::dir().join("rich");
    let ours = fs::read(d.ours("ours.png", &picture(67, 300, true, 16))).unwrap();
    let from = |names: &[&str]| -> Vec<Vec<u8>> { names.iter().map(|n| fs::read(made.join(n)).unwrap_or_else(|e| panic!("{n}: {e}"))).collect() };
    let mut pngs = from(&["rgba8.png", "rgba16_adam7.png", "greya16.png", "rgb16_key.png", "palette4_clear.png", "grey1_key_adam7.png", "vips_rgba16.png", "rgba16_turn6.png", "opencv_rgb16.png"]);
    pngs.push(ours);
    let tiffs = from(&[
        "rgba16_raw.tif", "rgba16_strip_lzw_p.tif", "rgba8_tile_zlib_p.tif", "greya16_planar_lzw_p.tif", "rgbaf_strip_lzw_p.tif", "rgbah_planar_tile_zlib_be.tif",
        "rgb32_tile_zstd.tif", "rgba_12bits.tif", "palette_deep.tif", "rgbd_strip_packbits.tif", "rgba16_pre_raw_be_planar.tif", "vips_ushort_big.tif", "white_greya8_raw.tif", "greyf_one_zlib.tif",
    ]);
    // (Those of the other kinds take their time where they are packed for that:
    // the small ones, one of each way.)
    let webps = from(&["webp_exact_turn1.webp", "webp_exact_turn6.webp", "webp_lossy_turn1.webp", "webp_opaque.webp", "../webp_lossless_alpha.webp", "../webp_lossy_alpha.webp", "../moving_mixed.webp"]);
    let avifs = from(&["avif_exact_10.avif", "avif_exact_8.avif", "avif_lossy_12_422.avif", "avif_grey_alpha_10.avif", "avif_alpha_irot.avif", "avif_rgb_10.avif", "avif_grid_alpha_10.avif"]);
    let jxls = from(&["jxl_rgba16.jxl", "jxl_rgba16_linear.jxl", "jxl_rgba16_lossy.jxl", "jxl_rgbaf.jxl", "jxl_la8.jxl", "../jxl_lossless_10.jxl"]);
    let jp2s = from(&["jp2_exact_rgba16.jp2", "jp2_exact_la16.jp2", "jp2_rgba16_lossy.jp2", "jp2_palette_alpha.jp2", "jp2_sycc_alpha.jp2", "jp2_rgba16_premultiplied.jp2"]);
    let gifs = from(&["gif_holes.gif", "gif_holes_lace.gif", "../gif_transparent.gif"]);
    let ram = 64u64 << 20;
    let mut r = 0x2545_F491_4F6C_DD1Du64;
    let mut any = move |n: usize| {
        r ^= r << 13;
        r ^= r >> 7;
        r ^= r << 17;
        (r >> 20) as usize % n.max(1)
    };
    for (kind, files) in [("png", pngs), ("tif", tiffs), ("webp", webps), ("avif", avifs), ("jxl", jxls), ("jp2", jp2s), ("gif", gifs)] {
        let (mut some, mut none, mut errors, mut slowest, mut most) = (0, 0, std::collections::BTreeMap::new(), Duration::ZERO, 0);
        for i in 0..2000 {
            let mut data = files[i % files.len()].clone();
            // A TIFF's tags lie at one end or the other, a PNG's header at the start.
            for _ in 0..1 + any(2) {
                let near = match any(4) {
                    0 => any(data.len()),
                    1 => data.len() - 1 - any(300.min(data.len())),
                    _ => 8 + any(300.min(data.len() - 8)),
                };
                match any(5) {
                    0 => data[near] ^= 1 << any(8),
                    1 => data[near] = [0, 1, 255, 127, 128][any(5)],
                    2 => {
                        let n = (1 + any(40)).min(data.len() - near);
                        (0..n).for_each(|k| data[near + k] = any(256) as u8);
                    }
                    3 => {
                        let to = any(data.len());
                        let n = (1 + any(16)).min(data.len() - near.max(to));
                        data.copy_within(near..near + n, to);
                    }
                    _ if data.len() > 64 => data.truncate(data.len() - any(data.len() / 2)),
                    _ => {}
                }
            }
            if kind == "png" && any(4) != 0 {
                mend(&mut data); // (or nearly every file ends at its checksum)
            }
            let file = d.file(&format!("p.{kind}"), &data);
            let got = tries::tried(&format!("{kind} {i}"), 2, || {
                let before = HELD.load(Ordering::Relaxed);
                PEAK.store(before, Ordering::Relaxed);
                let start = Instant::now();
                let got = rich(&file, Budget { ram, workers: 2 });
                let took = start.elapsed();
                most = most.max(PEAK.load(Ordering::Relaxed) - before);
                if took >= Duration::from_secs(2) {
                    return Err(format!("{took:?}"));
                }
                slowest = slowest.max(took);
                Ok(got)
            });
            match got {
                Ok(Some(p)) => {
                    p.check("damaged", p.whole()).unwrap();
                    some += 1;
                }
                Ok(None) => none += 1,
                Err(e) => {
                    assert!(e.kind != ErrorKind::Internal, "{kind} {i}: {e}"); // (a panic comes as one)
                    *errors.entry(format!("{:?}", e.kind)).or_insert(0) += 1;
                }
            }
        }
        println!("{kind}: {some} pictures, {none} None, {errors:?}; the slowest {slowest:?}, the most memory {:.1} MB", most as f64 / 1e6);
        assert!(most as u64 <= ram, "{most} bytes");
        assert!(some > 50 && none + errors.values().sum::<i32>() > 100, "{kind}");
    }
}

/// The checksum of every chunk set right again.
fn mend(png: &mut [u8]) {
    let mut at = 8;
    while at + 12 <= png.len() {
        let n = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        let Some(end) = at.checked_add(8 + n).filter(|end| end + 4 <= png.len()) else { return };
        let sum = !png[at + 4..end].iter().fold(!0u32, |c, &b| (0..8).fold(c ^ b as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 }));
        png[end..end + 4].copy_from_slice(&sum.to_be_bytes());
        at = end + 4;
    }
}

/// The app's own PNG `DFV_RICH_TO` of the file `DFV_RICH_FROM`, for `engine_bench --rich`.
#[test]
#[ignore = "writes a file to measure with"]
fn a_png_of_ours() {
    let [from, to] = ["DFV_RICH_FROM", "DFV_RICH_TO"].map(|k| PathBuf::from(std::env::var(k).expect(k)));
    let p = rich(&from, Budget::now()).unwrap().expect("no more than the plain road carries");
    write_rich(&to, &p, p.whole(), None, 300.0, 8, &GO).unwrap();
}
