//! JPEG 2000 and TIFF with LZMA (PHASE6_DESIGN W4) beyond the pixels, which
//! `jp2.rs`, `tiff.rs` and `export_jp2.rs` hold against Python's: damaged
//! files, memory that runs out, several pictures at once, a cancel, the first
//! look, a hundred opens, and a CPU without AVX2.
//!
//! The files are make.py's fixtures and big ones that the engine's own writer
//! makes here. What needs a process of its own (its memory limited or
//! counted, a small pool, another CPU) is a child of this binary.

mod common;
#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;
#[path = "common/tries.rs"]
mod tries;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, OnceLock};
use std::time::{Duration, Instant};

use common::fixture::{dir, load, PLENTY};
use dfv_engine::export::extra::{self, Page, Pixels};
use dfv_engine::export::geometry::View;
use dfv_engine::export::Refusal;
use dfv_engine::{Budget, ErrorKind, Store};

/// As `dfv_app` has it (main.rs): a small request that Windows refuses is answered
/// from what is held back. (Without it one of 8 KB ended the child on GitHub's
/// Windows on Arm, 2026-12-29. Linux and macOS: `job`.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const MB: u64 = 1 << 20;
const JP2: [&str; 6] =
    ["jp2_lossy_rgb.jp2", "jp2_rgb.jp2", "jp2_tiles.jp2", "jp2_rgb.j2k", "jp2_palette.jp2", "jp2_sycc420.jp2"];
const LZMA: [&str; 9] = [
    "tif_lzma_strips.tif",
    "tif_lzma_tiles.tif",
    "tif_lzma_predictor.tif",
    "tif_lzma_rgb16_tiles.tif",
    "tif_lzma_f32_predictor.tif",
    "tif_lzma_one_strip.tif",
    "tif_lzma_one_strip16.tif",
    "tif_lzma_one_strip_f32.tif",
    "tif_lzma_strips300_rgba.tif",
];
/// In one strip that takes half a second.
const LONG_STRIP: &str = "tif_lzma_one_strip_big.tif";

/// Marker segments of a codestream, to put one together by hand (T.800 annex A).
fn marker(code: u8, body: &[u8]) -> Vec<u8> {
    [&[0xFF, code], &(body.len() as u16 + 2).to_be_bytes()[..], body].concat()
}

/// The start of one: a picture of 8-bit components in square tiles.
fn siz((w, h): (u32, u32), tile: u32, comps: u16) -> Vec<u8> {
    let places = [w, h, 0, 0, tile, tile, 0, 0].map(u32::to_be_bytes).concat();
    let body = [&[0, 0], &places[..], &comps.to_be_bytes(), &[7, 1, 1].repeat(comps as usize)].concat();
    [vec![0xFF, 0x4F], marker(0x51, &body)].concat()
}

/// One resolution, no wavelet, blocks of 2^block; its precincts 2^precinct wide and high.
fn cod(layers: u16, block: u8, precinct: u8) -> Vec<u8> {
    let [a, b] = layers.to_be_bytes();
    marker(0x52, &[1, 0, a, b, 0, 0, block - 2, block - 2, 0, 1, precinct << 4 | precinct])
}

/// The same for one component.
fn coc(comp: u8, precinct: u8) -> Vec<u8> {
    marker(0x53, &[comp, 1, 0, 4, 4, 0, 1, precinct << 4 | precinct])
}

fn qcd() -> Vec<u8> {
    marker(0x5C, &[0x40, 0x40])
}

/// The first tile, or part `number` of it: more headers, and data.
fn part(number: usize, headers: &[u8], data: &[u8]) -> Vec<u8> {
    let len = (14 + headers.len() + data.len()) as u32;
    [&[0xFF, 0x90, 0, 10, 0, 0], &len.to_be_bytes()[..], &[number as u8, 0], headers, &[0xFF, 0x93], data].concat()
}

/// One tile part with nothing in it but `data` zeros, each of which is a
/// packet that holds nothing.
fn empty_codestream(size: (u32, u32), tile: u32, comps: u16, layers: u16, precinct: u8, data: usize) -> Vec<u8> {
    [siz(size, tile, comps), cod(layers, 6, precinct), qcd(), part(0, &[], &vec![0; data])].concat()
}

/// Cancels a load of `path` after so many milliseconds, with one worker and
/// with four: it ends soon, with the error that says so.
fn cancelled(path: &Path, waits: [u64; 3]) {
    let mut stopped = 0;
    for (workers, after) in [1, 4].into_iter().flat_map(|w| waits.map(|a| (w, a))) {
        let what = format!("{}: {workers} workers, asked after {after} ms", path.display());
        stopped += tries::tried(&what, workers, || cancelled_once(path, workers, after)) as usize;
    }
    assert!(stopped > 0, "{}: never in time", path.display());
}

/// Whether the cancel came before the end; an error in words when that took long.
fn cancelled_once(path: &Path, workers: usize, after: u64) -> Result<bool, String> {
    let store = Arc::new(Store::open(path, Budget { workers, ..PLENTY }).unwrap());
    let frame = Arc::new(store.frame().unwrap());
    let stopper = store.clone();
    let stop = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(after));
        stopper.status().cancel();
        Instant::now()
    });
    let got = store.load(&*frame);
    let ended = Instant::now();
    let asked = stop.join().unwrap();
    // (The decode may have won the race.)
    let Err(e) = got else { return Ok(false) };
    assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
    let took = ended.saturating_duration_since(asked);
    println!("{}: {workers} workers, asked after {after} ms: ended {took:?} later", path.display());
    if took < Duration::from_millis(100) { Ok(true) } else { Err(format!("{took:?}")) }
}

fn temp(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("jp2-life");
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// The numbers of xorshift, the same at every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// 3,300 x 2,300 pixels: shapes, edges and some grain.
const BIG: (u32, u32) = (3300, 2300);

fn picture() -> Vec<u8> {
    let mut dice = Dice(77);
    let mut v = Vec::with_capacity(BIG.0 as usize * BIG.1 as usize * 3);
    for y in 0..BIG.1 {
        for x in 0..BIG.0 {
            let (fx, fy) = (x as f32, y as f32);
            let edge = ((x / 211 + y / 97) % 3) as f32 * 30.0;
            let base = 90.0 + 50.0 * (fx / 171.0).sin() * (fy / 93.0).cos() + 12.0 * (fx / 5.0 + fy / 9.0).sin() + (dice.below(9) as f32);
            v.extend([base + edge, base * 0.8 + edge, 40.0 + base * 0.5].map(|v| v as u8));
        }
    }
    v
}

fn page(px: &[u8]) -> Page<'_> {
    Page::new(Pixels::Plain(View { data: px, stride: BIG.0 as usize * 3, w: BIG.0, h: BIG.1 }))
}

/// The big picture without loss and with, made once.
fn big() -> &'static [PathBuf; 2] {
    static MADE: OnceLock<[PathBuf; 2]> = OnceLock::new();
    MADE.get_or_init(|| {
        [("big_lossless.jp2", true), ("big_lossy.jp2", false)].map(|(name, lossless)| {
            let path = temp(name);
            if !is_child() {
                extra::save(&path, "jp2", &Page { lossless, threads: 4, ..page(&picture()) }).unwrap();
            }
            path
        })
    })
}

/// Runs a child test of this binary with `vars`, and gives what it printed.
fn child(test: &str, vars: &[(&str, &str)]) -> String {
    big();
    let out = job::felt(&mut Command::new(std::env::current_exe().unwrap()))
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "{test} failed ({}):\n{text}", out.status);
    text
}

const CHILD: &str = "DFV_TEST_JP2_CHILD";

fn is_child() -> bool {
    std::env::var_os(CHILD).is_some()
}

/// Copies of `files` with bytes changed, cut out or missing at the end: a
/// picture or an error each time, never a crash or a wait. Half of the harm is
/// near the start, or in the last bytes (a TIFF's directory), where the
/// headers are. The memory is a small PC's: some say they are gigapixels.
fn damaged(name: &str, files: &[PathBuf], seed: u64) {
    // (What asks for more than that must not get it from the PC the tests run on.)
    static LIMIT: OnceLock<job::Job> = OnceLock::new();
    LIMIT.get_or_init(|| {
        let job = job::Job::of_this_process();
        job.set(Some(8 << 30));
        job
    });
    let many = std::env::var("DFV_JP2_DAMAGED").ok().and_then(|n| n.parse().ok()).unwrap_or(300usize);
    let mut dice = Dice(seed);
    let files: Vec<Vec<u8>> = files.iter().map(|p| fs::read(p).unwrap()).collect();
    let budget = Budget { ram: 4 << 30, ..PLENTY };
    let path = temp(name);
    let (mut opened, mut warned, mut refused, mut longest) = (0, 0, 0, Duration::ZERO);
    for i in 0..many {
        let whole = &files[i % files.len()];
        let mut data = whole.clone();
        let span = match dice.below(4) {
            0 => 0..data.len().min(300),
            1 if name.ends_with("tif") => data.len() - data.len().min(300)..data.len(),
            _ => 0..data.len(),
        };
        match dice.below(4) {
            0 => data.truncate(1 + dice.below(whole.len() - 1)),
            1 => {
                let from = span.start + dice.below(span.len());
                let to = (from + 1 + dice.below(200)).min(data.len());
                data.drain(from..to);
            }
            _ => {
                for _ in 0..1 + dice.below(8) {
                    data[span.start + dice.below(span.len())] = dice.below(256) as u8;
                }
            }
        }
        fs::write(&path, &data).unwrap();
        let started = Instant::now();
        // (Not `load`: it copies the pixels, a gigabyte of them for some, and that is no time of ours.)
        match Store::open(&path, budget).and_then(|store| store.load_frame().map(|(_, outcome)| outcome)) {
            Ok(outcome) => {
                opened += 1;
                warned += outcome.warning.is_some() as usize;
            }
            Err(e) => {
                assert_ne!(e.kind, ErrorKind::Internal, "copy {i}: {e:?}");
                refused += 1;
            }
        }
        longest = longest.max(started.elapsed());
    }
    let _ = fs::remove_file(&path);
    println!("{name}: {opened} opened, {warned} of them with a warning, {refused} refused, the longest {longest:?}");
    assert!(refused > many / 20 && opened > 0);
    // (Some say they are 1,900 megapixels: that much white takes seconds.)
    assert!(longest < Duration::from_secs(30), "{longest:?}");
}

#[test]
fn damaged_jp2_files_end_in_a_picture_or_an_error() {
    let files: Vec<PathBuf> = JP2.iter().filter(|n| n.ends_with("jp2")).map(|n| dir().join(n)).collect();
    damaged("damaged.jp2", &files, 0x9e37_79b9_7f4a_7c15);
}

#[test]
fn damaged_codestreams_end_in_a_picture_or_an_error() {
    let files: Vec<PathBuf> =
        ["jp2_rgb.j2k", "jp2_tiles.jp2", "jp2_lossy_rgb.jp2"].iter().map(|n| dir().join(n)).collect();
    // (Without their boxes.)
    let bare: Vec<PathBuf> = (files.iter().enumerate())
        .map(|(i, p)| {
            let data = fs::read(p).unwrap();
            let at = data.windows(4).position(|b| b == [0xFF, 0x4F, 0xFF, 0x51]).unwrap();
            let path = temp(&format!("bare{i}.j2k"));
            fs::write(&path, &data[at..]).unwrap();
            path
        })
        .collect();
    damaged("damaged.j2k", &bare, 0x2545_f491_4f6c_dd1d);
}

#[test]
fn damaged_lzma_tiffs_end_in_a_picture_or_an_error() {
    let files: Vec<PathBuf> = LZMA.iter().map(|n| dir().join(n)).collect();
    damaged("damaged.tif", &files, 0x5851_f42d_4c95_7f2d);
}

/// Several pictures at once, on a pool of any size: every load ends, with the
/// pixels of a load by itself.
fn at_once(rounds: usize) {
    let (a, b) = (&big()[0], &dir().join("tif_lzma_tiles.tif"));
    let budget = Budget { workers: 28, ..PLENTY };
    let want = [load(a, budget).unwrap().1, load(b, budget).unwrap().1];
    let done = Arc::new(AtomicBool::new(false));
    let watch = done.clone();
    // A deadlock would keep the test running for ever: say so and end.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(100));
        if !watch.load(Ordering::Acquire) {
            eprintln!("DEADLOCK: the loads have not ended in 100 s");
            std::process::exit(3);
        }
    });
    let px = picture();
    for round in 0..rounds {
        let start = Barrier::new(5);
        std::thread::scope(|s| {
            for i in 0..4 {
                let (want, start) = (&want, &start);
                s.spawn(move || {
                    start.wait();
                    let k = i % 2;
                    let (_, px, _) = load([a, b][k], budget).unwrap();
                    assert!(px == want[k], "another picture when loaded beside others");
                });
            }
            // (And one is written.)
            start.wait();
            // (The test of a small pool does the same beside this one.)
            let path = temp(&format!("beside{round}_{}.jp2", std::process::id()));
            extra::save(&path, "jp2", &Page { lossless: round % 2 == 0, threads: 28, ..page(&px) }).unwrap();
            assert!(fs::read(&path).unwrap() == fs::read(&big()[round % 2]).unwrap());
            fs::remove_file(&path).unwrap();
        });
    }
    done.store(true, Ordering::Release);
}

#[test]
fn several_at_once_do_not_wait_for_each_other() {
    at_once(6);
}

#[test]
fn small_pool_child() {
    if is_child() {
        at_once(2);
        println!("child ok");
    }
}

#[test]
fn several_at_once_on_a_small_pool() {
    for threads in ["1", "2", "3"] {
        child("small_pool_child", &[("DFV_POOL_THREADS", threads)]);
    }
}

/// A cancel in the middle of a decode ends it soon, with the error that says so.
#[test]
fn a_cancel_stops_it() {
    for path in big() {
        cancelled(path, [0, 15, 30]);
    }
    cancelled(&dir().join(LONG_STRIP), [0, 50, 200]);
}

/// The walk over 21 million packets that hold nothing, 65,535 layers of 324
/// precincts, can be stopped too.
#[test]
fn a_cancel_stops_the_walk_over_the_packets() {
    let path = temp("layers.j2k");
    fs::write(&path, empty_codestream((70, 70), 70, 1, 65535, 2, 65535 * 324)).unwrap();
    let started = Instant::now();
    let whole = load(&path, PLENTY).map(|(_, px, _)| px.iter().all(|&v| v == 128));
    println!("walked in {:?}", started.elapsed());
    assert!(whole.unwrap());
    cancelled(&path, [0, 20, 60]);
    fs::remove_file(&path).unwrap();
}

/// Nor is the making of two million code blocks' lists waited for, nor the
/// giving back of their memory.
#[test]
fn a_cancel_does_not_wait_for_the_lists() {
    let path = temp("lists.j2k");
    fs::write(&path, [siz((5600, 5600), 5600, 1), cod(999, 2, 15), qcd(), part(0, &[], &[vec![0x80; 998], vec![0; 100_000]].concat())].concat()).unwrap();
    cancelled(&path, [0, 20, 300]);
    fs::remove_file(&path).unwrap();
}

/// Gives a tag of a little-endian TIFF another value; false when there is no
/// such tag of one number.
fn patched(data: &mut [u8], tag: u16, value: u32) -> bool {
    if !data.starts_with(b"II*\0") {
        return false;
    }
    let first = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let Some(count) = data.get(first..first + 2).map(|n| n[0] as usize | (n[1] as usize) << 8) else { return false };
    for at in (0..count).map(|i| first + 2 + 12 * i) {
        let Some(entry) = data.get_mut(at..at + 12) else { return false };
        if entry[..2] == tag.to_le_bytes() && entry[4..8] == [1, 0, 0, 0] {
            // A number of 16 bits lies first in the four bytes for it; a wide
            // value makes it one of 32.
            if value > 0xFFFF {
                entry[2] = 4;
            }
            entry[8..].copy_from_slice(&value.to_le_bytes());
            return true;
        }
    }
    false
}

/// Runs it, which may take so long, in one of a few tries.
fn within<T: std::fmt::Debug>(what: &str, most: Duration, mut run: impl FnMut() -> T) {
    tries::within(what, most, 1, || {
        let started = Instant::now();
        let got = run();
        let took = started.elapsed();
        println!("{what}: {got:?} in {took:?}");
        Some(took)
    });
}

/// Run only as the child of `small_files_that_ask_for_much_are_refused_at_once`.
#[test]
fn small_files_child() {
    if !is_child() {
        return;
    }
    let job = job::Job::of_this_process();
    let path = temp("asks.j2k");
    let small = fs::read(dir().join("jp2_grey.jp2")).unwrap();
    assert!(load(&dir().join("jp2_grey.jp2"), PLENTY).is_ok() && small.len() > 1000);
    // (What they may take is not the point here: how long, and that they do.)
    job.set(Some(job::committed() + 700 * MB));
    for (size, tile, comps, layers, precinct) in [
        // 65,535 layers, precincts of one sample: gigabytes, and minutes that no cancel ended.
        ((180, 180), 180, 1, 65535, 0),
        ((100, 100), 100, 3, 65535, 0),
        ((100, 100), 100, 1, 65535, 0),
        ((1000, 1000), 1000, 1, 1, 0),
        ((60_000, 60_000), 60_000, 1, 1, 15),
        // Tiles of one sample, each with a table for each of many components.
        ((255, 255), 1, 40, 1, 15),
        ((255, 255), 1, 100, 1, 15),
        ((255, 255), 1, 1000, 1, 15),
        ((255, 255), 4, 1000, 65535, 0),
        ((30_000, 1), 1, 100, 65535, 15),
    ] {
        for data in [0, 100, 3000] {
            fs::write(&path, empty_codestream(size, tile, comps, layers, precinct, data)).unwrap();
            let what = format!("{size:?} in {tile}, {comps} components, {layers} layers, 2^{precinct}, {data} bytes");
            // (Shown as far as it goes, or refused: nothing is in them.)
            within(&what, Duration::from_secs(1), || {
                let got = load(&path, PLENTY).map(|(_, _, o)| o.warning);
                assert!(!matches!(&got, Err(e) if e.kind == ErrorKind::Internal), "{what}: {got:?}");
                got
            });
        }
    }
    job.set(None);
    fs::remove_file(&path).unwrap();

    // A TIFF's strip or tile, however it is packed: a changed number in the
    // header makes it 1.1 GB of 18,000 bytes, or up to 312 GB of 10 MB.
    // Nothing like that is to be asked for.
    let before = job::peak();
    job.set(Some(job::committed() + 2048 * MB));
    let path = temp("asks.tif");
    for (name, tag, value) in [
        ("tif_lzma_tall_strip.tif", 256, 80_000u32),
        ("tif_lzma_one_strip_f32.tif", 277, 49_153),
        ("tif_lzma_one_strip_f32.tif", 256, 40_000_000),
        ("tif_lzma_one_strip_big.tif", 256, 40_000_000),
        ("tif_lzma_tiles.tif", 322, 2_000_000_000),
        ("tif_cut1_f32.tif", 256, 20_000_000),
        ("tif_ready_f32_pred3.tif", 256, 20_000_000),
        ("tif_extra_assoc16_zlib16.tif", 256, 40_000_000),
        ("tif_strip_deflate_p2.tif", 256, 40_000_000),
        ("tif_tile_deflate_p2.tif", 322, 2_000_000_000),
        ("tif_planar_tile_zlib.tif", 322, 2_000_000_000),
        ("tif_grey.tif", 256, 1_000_000_000),
        ("tif_extra_f32_alpha_lzwtile.tif", 322, 2_000_000_000),
        ("tif_strip_packbits_p2.tif", 256, 40_000_000),
        ("tif_tile_packbits_p1.tif", 322, 2_000_000_000),
        ("tif_zstd_grey16_turn3.tif", 256, 2_000_000_000),
        ("tif_tile_none_p1.tif", 322, 2_000_000_000),
    ] {
        let mut data = fs::read(dir().join(name)).unwrap();
        assert!(patched(&mut data, tag, value), "{name}");
        fs::write(&path, &data).unwrap();
        // (Rows that were never there: the file as a whole is too short.)
        within(&format!("{name}, tag {tag} is {value}"), Duration::from_secs(1), || {
            let e = load(&path, PLENTY).map(|_| ()).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Damaged, "{e:?}");
        });
        let taken = job::peak() - before;
        assert!(taken < 300 * MB, "{name}: {} MB", taken / MB);
    }
    // And every packing with a pixel of 49,153 samples, 16 rows of which may
    // fit into the memory or not. It ends in words.
    job.set(Some(job::committed() + 700 * MB));
    let mut tried = 0;
    for file in fs::read_dir(dir()).unwrap() {
        let name = file.unwrap().file_name().into_string().unwrap();
        let packed = ["ready", "lzma", "zstd", "strip", "tile", "planar", "cut1"].iter().any(|p| name.starts_with(&format!("tif_{p}_")));
        if !packed || !name.ends_with(".tif") {
            continue;
        }
        let mut data = fs::read(dir().join(&name)).unwrap();
        if data.len() > MB as usize || !patched(&mut data, 277, 49_153) {
            continue;
        }
        fs::write(&path, &data).unwrap();
        let started = Instant::now();
        let e = load(&path, Budget { workers: 2, ..PLENTY }).map(|_| ());
        tried += 1;
        println!("{name}, 49,153 samples: {:?} in {:?}", e.as_ref().map_err(|e| (e.kind, &e.reason[..e.reason.len().min(60)])), started.elapsed());
        assert!(!matches!(&e, Err(e) if e.kind == ErrorKind::Internal), "{name}: {e:?}");
    }
    assert!(tried > 60, "{tried}");
    job.set(None);
    fs::remove_file(&path).unwrap();
    // And a sound one of 15.6 MB a strip, where there is less than that.
    let long = dir().join(LONG_STRIP);
    let e = load(&long, Budget { ram: 15 * MB, ..PLENTY }).map(|_| ()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::TooBig, "{e:?}");
    // libvips' road: the picture is 63 KB and its one strip, of 2,000 samples a
    // pixel, 42 MB.
    let path = temp("inks.tif");
    let mut data = fs::read(dir().join("tif_cmyk_lzw.tif")).unwrap();
    assert!(patched(&mut data, 277, 2000));
    fs::write(&path, &data).unwrap();
    assert_eq!(load(&path, PLENTY).unwrap().0.header().how, "TIFF via libvips");
    let e = load(&path, Budget { ram: 20 * MB, ..PLENTY }).map(|_| ()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::TooBig, "{e:?}");
    fs::remove_file(&path).unwrap();
    // Read whole, by eight workers of which each would hold a tile of 32 MB:
    // only as many as there is room for.
    let path = temp("wide.tif");
    fs::write(&path, wide_tiles((64, 16_384), (32_768, 1024))).unwrap();
    let before = job::committed();
    job.set(Some(before + 180 * MB));
    let (store, px, _) = load(&path, Budget { ram: 128 * MB, workers: 8 }).unwrap();
    job.set(None);
    assert_eq!(store.header().how, "zstd TIFF read whole");
    assert!(px.iter().all(|&v| v == 77));
    fs::remove_file(&path).unwrap();
    // 629 million samples of a bit in 215 KB (without BitsPerSample they are
    // that), read whole where there is 1 GB: held once, not twice.
    let path = temp("bits.tif");
    let mut data = fs::read(dir().join("tif_ppi300_icc.tif")).unwrap();
    assert!(patched(&mut data, 256, 1 << 20));
    let ifd = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let at = (0..data[ifd] as usize).map(|i| ifd + 2 + 12 * i).find(|&at| data[at..at + 2] == 258u16.to_le_bytes()).unwrap();
    data[at..at + 2].copy_from_slice(&65_000u16.to_le_bytes());
    fs::write(&path, &data).unwrap();
    job.set(Some(job::committed() + (1024 + 64) * MB));
    within("629 million bits", Duration::from_secs(3), || {
        let got = load(&path, Budget { ram: 1024 * MB, workers: 4 }).map(|(s, _, _)| s.header().how.clone());
        assert!(matches!(&got, Err(e) if e.kind == ErrorKind::TooBig), "{got:?}");
    });
    job.set(None);
    fs::remove_file(&path).unwrap();
    println!("child ok");
}

/// A TIFF with its three colours apart, of tiles that are all the same one:
/// each sample 77, by a zstd frame of blocks of one byte again and again.
fn wide_tiles((w, h): (u32, u32), (tw, th): (u32, u32)) -> Vec<u8> {
    let (size, block, count) = (tw * th, 128 << 10, h.div_ceil(th) * 3);
    let mut piece = [&[0x28, 0xB5, 0x2F, 0xFD, 0xA0][..], &size.to_le_bytes()].concat();
    for i in 1..=size / block {
        piece.extend(&(block << 3 | 2 | (i == size / block) as u32).to_le_bytes()[..3]);
        piece.push(77);
    }
    let (offsets, counts) = (8 + piece.len() as u32, 8 + piece.len() as u32 + 4 * count);
    let bits = counts + 4 * count;
    let mut d = [&b"II*\0"[..], &(bits + 6).to_le_bytes(), &piece].concat();
    d.extend([8u32, piece.len() as u32].iter().flat_map(|v| v.to_le_bytes().repeat(count as usize)));
    d.extend([8, 0, 8, 0, 8, 0]);
    let tags = [
        (256u16, 4u16, 1, w),
        (257, 4, 1, h),
        (258, 3, 3, bits),
        (259, 4, 1, 50000),
        (262, 4, 1, 2),
        (277, 4, 1, 3),
        (284, 4, 1, 2),
        (322, 4, 1, tw),
        (323, 4, 1, th),
        (324, 4, count, offsets),
        (325, 4, count, counts),
    ];
    d.extend((tags.len() as u16).to_le_bytes());
    for (tag, kind, count, value) in tags {
        d.extend([&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes(), &value.to_le_bytes()].concat());
    }
    d.extend([0; 4]);
    d
}

#[test]
fn small_files_that_ask_for_much_are_refused_at_once() {
    child("small_files_child", &[]);
}

/// Run only as the child of `headers_that_mislead_cost_nothing`.
#[test]
fn headers_child() {
    if !is_child() {
        return;
    }
    let job = job::Job::of_this_process();
    // A sound one, whose one tile part is said to be 4 GB long.
    let mut lying = fs::read(dir().join("jp2_rgb.j2k")).unwrap();
    let at = lying.windows(4).position(|b| b == [0xFF, 0x90, 0, 10]).unwrap() + 6;
    lying[at..at + 4].fill(0xFF);
    // Six million precincts, whichever way it comes about; a sound file has a packet for each.
    let (grey, many) = (siz((2500, 2500), 2500, 1), 16384);
    let table = |i: u8| marker(0x74, &[&[0, 0, 0, i, 0, 0], &[1; 60_000][..]].concat());
    let colours = siz((16, 16), 16, many);
    let ten = [marker(0x52, &[0, 0, 0, 1, 0, 9, 4, 4, 0, 1]), marker(0x5C, &[0x40; 29])].concat();
    let order = |i: usize| part(i, &marker(0x5F, &[0, 0, 0, 0, 1, 10, 0, 1, 0]), &[]);
    let nothing = part(0, &[], &[0; 100]);
    let mut first = part(0, &marker(0x64, b"\0\x01hi"), &[]);
    first[6..10].copy_from_slice(&12u32.to_be_bytes());
    // What each is, whether it is shown, and how many MB it may take (beside
    // the 64 that are always left free).
    for (what, shown, most, file) in [
        ("said to be 4 GB", true, 40, lying),
        ("a marker that is no segment", false, 40, [grey.clone(), vec![0xFF, 0x30], cod(1, 6, 0), qcd(), nothing.clone()].concat()),
        ("a component's own coding, then all of them", false, 40, [grey.clone(), coc(0, 15), cod(1, 6, 0), qcd(), nothing.clone()].concat()),
        ("a tile part of 12 bytes, then the coding", false, 40, [grey, cod(1, 6, 15), qcd(), first, part(1, &cod(1, 6, 0), &[0; 100])].concat()),
        (
            "a component more in each tile part",
            false,
            40,
            [siz((400, 400), 400, 100), cod(1, 6, 15), qcd(), (0..100).flat_map(|c| part(c, &coc(c as u8, 0), &[0; 10])).collect()].concat(),
        ),
        ("tables for each of 10,000 tiles", true, 200, [siz((100, 100), 1, 1), cod(1, 6, 15), qcd(), (0..4).flat_map(table).collect(), nothing.clone()].concat()),
        // 422,500 code blocks, which are asked for in 2,000 layers whether they come in yet.
        ("layers and blocks", true, 400, [siz((2600, 2600), 2600, 1), cod(65535, 2, 15), qcd(), part(0, &[], &[0x80; 2000])].concat()),
        // Twenty thousand tile parts, each with an order of its own for 16,384 components.
        ("tile parts and components", false, 100, [colours.clone(), ten, (0..20_000).flat_map(order).collect()].concat()),
        // Four bytes each; and each speaks of 16,384 components.
        ("half a million comments", true, 40, [siz((64, 64), 64, 1), cod(1, 6, 15), qcd(), marker(0x64, &[]).repeat(500_000), nothing.clone()].concat()),
        ("half a million in a tile", true, 40, [siz((64, 64), 64, 1), cod(1, 6, 15), qcd(), part(0, &marker(0x64, &[]).repeat(500_000), &[0; 100])].concat()),
        ("codings by the thousand", false, 100, [colours, cod(1, 6, 15).repeat(200_000), qcd(), nothing].concat()),
    ] {
        let path = temp("headers.j2k");
        fs::write(&path, [file, vec![0xFF, 0xD9]].concat()).unwrap();
        let before = job::committed();
        job.set(Some(before + (64 + most) * MB));
        within(what, Duration::from_secs(3), || {
            let got = load(&path, PLENTY).map(|(_, _, o)| o.warning);
            assert!(got.is_ok() == shown && !matches!(&got, Err(e) if matches!(e.kind, ErrorKind::Internal | ErrorKind::Memory)), "{what}: {got:?}");
            got
        });
        job.set(None);
        fs::remove_file(&path).unwrap();
    }
    println!("child ok");
}

/// Headers that OpenJPEG takes otherwise than they look, that say what isn't
/// so, or that there are a great many of: no memory and no time is spent on
/// them. (Each of these took gigabytes or a minute.)
#[test]
fn headers_that_mislead_cost_nothing() {
    child("headers_child", &[]);
}

/// A look at the whole picture comes well before the end, and the bands land
/// one by one.
#[test]
fn a_look_comes_before_the_picture() {
    let strip = dir().join(LONG_STRIP);
    for path in big().iter().chain([&strip]) {
        // (On a busy PC the one who watches may sleep through the look or the
        // bands.)
        tries::tried(&path.display().to_string(), 2, || bands_land_one_by_one(path, *path != strip));
    }
}

/// Opens the file and watches it: whether some bands were there before
/// others, and the look, if there is to be one, in the first half.
fn bands_land_one_by_one(path: &Path, look_first: bool) -> Result<(), tries::Miss> {
    let store = Arc::new(Store::open(path, Budget { workers: 2, ..PLENTY }).unwrap());
    let frame = Arc::new(store.frame().unwrap());
    let bands = store.status().bands();
    // (`convert` of many files asks: a strip is one thread's.)
    assert_eq!(store.spreads(), look_first);
    let started = Instant::now();
    let loading = store.clone().start(frame.clone());
    let (mut look, mut seen) = (None, Vec::new());
    while !loading.is_finished() {
        if look.is_none() && store.status().coarse().is_some() {
            look = Some(started.elapsed());
        }
        let n = (0..bands).filter(|&b| store.status().band_done(b)).count();
        if seen.last() != Some(&n) {
            seen.push(n);
        }
        std::thread::yield_now();
    }
    loading.join().unwrap();
    let whole = started.elapsed();
    assert!((0..bands).all(|b| store.status().band_done(b)));
    let said = format!("a look after {look:?}, all after {whole:?}, bands {seen:?}");
    println!("{}: {said}", path.display());
    // (Of a strip the rows come one after another: they are the look.)
    let early = !look_first || look.is_some_and(|at| at < whole / 2);
    if early && seen.iter().any(|&n| n > 0 && n < bands) { Ok(()) } else { Err(tries::raced(said)) }
}

/// A load with more and more memory to spare: errors in words up to where it
/// goes well, and the same picture then.
fn stepped(job: &job::Job, name: &str, from: u64, step: u64, mut run: impl FnMut() -> Result<bool, dfv_engine::Error>) -> usize {
    assert!(run().unwrap(), "{name}: another picture with plenty");
    let (start, held) = (job::committed(), job::held());
    let (mut spare, mut errors, mut good) = (from, 0, 0);
    while good < 3 {
        assert!(spare < 900 * MB, "{name}: still an error with {} MB to spare", spare / MB);
        job.set(Some(start + spare));
        let got = run();
        job.set(None);
        match got {
            Ok(same) => {
                assert!(same, "{name}: another picture with little memory");
                good += 1;
            }
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Memory, "{name}, {} MB to spare: {e:?}", spare / MB);
                (errors, good) = (errors + 1, 0);
            }
        }
        spare += step;
    }
    // (Windows' heap keeps what is freed for a moment.)
    let left = tries::settled(held + 40 * MB - 1, job::held).saturating_sub(held);
    println!("{name}: {errors} errors, then well with {} MB to spare; {} KB left behind", spare / MB, left >> 10);
    assert!(left < 40 * MB, "{name}: {} MB left behind", left / MB);
    errors
}

/// Run only as the child of `memory_that_runs_out_is_an_error_not_an_abort`.
#[test]
fn low_memory_child() {
    if !is_child() {
        return;
    }
    let job = job::Job::of_this_process();
    let mut errors = 0;
    let small = |list: &[&str]| -> Vec<PathBuf> { list.iter().map(|n| dir().join(n)).collect() };
    let files = [small(&JP2), small(&LZMA), big().to_vec()].concat();
    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let step = if name.starts_with("big") { MB } else { MB / 8 };
        let want = load(&path, PLENTY).unwrap().1;
        errors += stepped(&job, &name, MB / 4, step, || {
            let store = Store::open(&path, PLENTY)?;
            let (mut frame, _) = store.load_frame()?;
            Ok(frame.rows() == &want[..])
        });
    }
    let px = picture();
    for (made, lossless) in big().iter().zip([true, false]) {
        let want = fs::read(made).unwrap();
        let out = temp("little.jp2");
        errors += stepped(&job, &format!("written, lossless {lossless}"), MB / 4, MB / 2, || {
            let _ = fs::remove_file(&out);
            match extra::save(&out, "jp2", &Page { lossless, threads: 4, ..page(&px) }) {
                Ok(()) => Ok(same(&out, &want)),
                Err(Refusal::Words(e)) => {
                    assert!(!out.exists());
                    Err(e)
                }
                Err(r) => panic!("{r:?}"),
            }
        });
        fs::remove_file(&out).unwrap();
    }
    assert!(errors > 50, "the limit did not hold");
    huge_dictionaries(&job);
    println!("child ok");
}

/// Where the .xz streams of a TIFF begin.
fn streams(data: &[u8]) -> Vec<usize> {
    (0..data.len() - 6).filter(|&i| data[i..].starts_with(b"\xFD7zXZ\0")).collect()
}

/// `tif_lzma_strips300.tif` with its first two strips as one, of 600 rows,
/// whose data are two .xz streams one after the other.
fn two_streams() -> Vec<u8> {
    let mut d = fs::read(dir().join("tif_lzma_strips300.tif")).unwrap();
    let ifd = u32::from_le_bytes(d[4..8].try_into().unwrap()) as usize;
    let field = |d: &[u8], tag: u16| {
        let at = (0..d[ifd] as usize).map(|i| ifd + 2 + 12 * i).find(|&at| d[at..at + 2] == tag.to_le_bytes()).unwrap();
        (at, u32::from_le_bytes(d[at + 8..at + 12].try_into().unwrap()) as usize)
    };
    let ((offsets, starts), (counts, sizes)) = (field(&d, 273), field(&d, 279));
    let of = |d: &[u8], at: usize| u32::from_le_bytes(d[at..at + 4].try_into().unwrap());
    let both = of(&d, starts + 4) + of(&d, sizes + 4) - of(&d, starts);
    d[sizes..sizes + 4].copy_from_slice(&both.to_le_bytes());
    d.copy_within(starts + 8..starts + 12, starts + 4);
    d.copy_within(sizes + 8..sizes + 12, sizes + 4);
    (d[offsets + 4], d[counts + 4]) = (2, 2);
    assert!(patched(&mut d, 278, 600));
    d
}

/// `xz` reads on after a stream's end, and so do its library's users.
#[test]
fn a_strip_may_be_of_several_xz_streams() {
    let path = temp("streams.tif");
    let sound = two_streams();
    let want = load(&dir().join("tif_lzma_strips300.tif"), PLENTY).unwrap().1;
    fs::write(&path, &sound).unwrap();
    let (_, px, outcome) = load(&path, PLENTY).unwrap();
    assert!(outcome.warning.is_none() && px == want);
    fs::remove_file(&path).unwrap();
}

/// A strip that asks for a dictionary of 512 MB is read where there is so much
/// memory; where there isn't, that is what is said, not that it is damaged.
/// (Each block of its data can ask for another, not only the first.)
fn huge_dictionaries(job: &job::Job) {
    let name = "tif_lzma_strips300.tif";
    let sound = fs::read(dir().join(name)).unwrap();
    let want = load(&dir().join(name), PLENTY).unwrap().1;
    let (strips, two) = (streams(&sound), two_streams());
    assert_eq!(strips.len(), 3);
    let path = temp("dictionary.tif");
    for (sound, strip) in [(&sound, strips[0]), (&sound, strips[2]), (&two, strips[1])] {
        // (After the stream's header, 12 bytes, the block's: its length, what
        // it has, the filter's number and 1, the dictionary, a CRC-32.)
        let mut data = sound.clone();
        let end = strip + 12 + (data[strip + 12] as usize + 1) * 4 - 4;
        let at = strip + 12 + data[strip + 12..end].windows(2).position(|w| w == [0x21, 1]).unwrap() + 2;
        data[at] = 34;
        let sum = !data[strip + 12..end].iter().fold(!0u32, |c, &b| {
            (0..8).fold(c ^ b as u32, |c, _| if c & 1 != 0 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 })
        });
        data[end..end + 4].copy_from_slice(&sum.to_le_bytes());
        fs::write(&path, &data).unwrap();
        assert!(load(&path, PLENTY).unwrap().1 == want);
        job.set(Some(job::committed() + 300 * MB));
        let got = load(&path, PLENTY).map(|_| ());
        job.set(None);
        assert_eq!(got.unwrap_err().kind, ErrorKind::Memory);
        // Nor is it taken where there would be room, but the memory told is less.
        let before = job::committed();
        let got = load(&path, Budget { ram: 400 * MB, ..PLENTY }).map(|_| ());
        assert_eq!(got.unwrap_err().kind, ErrorKind::Memory);
        assert!(job::committed() < before + 200 * MB);
    }
    fs::remove_file(&path).unwrap();
}

/// (Read bit by bit: the job may still be small.)
fn same(path: &Path, want: &[u8]) -> bool {
    use std::io::Read;
    let mut file = fs::File::open(path).unwrap();
    let mut buffer = [0u8; 4096];
    let mut at = 0;
    loop {
        let n = file.read(&mut buffer).unwrap();
        if n == 0 {
            return at == want.len();
        }
        if want.get(at..at + n) != Some(&buffer[..n]) {
            return false;
        }
        at += n;
    }
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS holds no C library to a limit")]
fn memory_that_runs_out_is_an_error_not_an_abort() {
    child("low_memory_child", &[]);
}

/// Run only as the child of `a_hundred_opens_leave_nothing_behind`.
#[test]
fn hundred_opens_child() {
    if !is_child() {
        return;
    }
    let held = || {
        std::thread::sleep(Duration::from_millis(100));
        (job::handles(), job::committed() >> 20)
    };
    let px = picture();
    for name in ["read", "tif", "written"] {
        let mut seen = Vec::new();
        for i in 1..=100 {
            match name {
                "read" => drop(load(&big()[i % 2], PLENTY).unwrap()),
                "tif" => drop(load(&dir().join(LZMA[i % LZMA.len()]), PLENTY).unwrap()),
                _ => extra::save(&temp("again.jp2"), "jp2", &Page { lossless: i % 2 == 0, threads: 4, ..page(&px) }).unwrap(),
            }
            if i % 20 == 0 {
                seen.push(held());
            }
        }
        println!("{name}: handles, MB after 20, 40, .. 100 pictures: {seen:?}");
        assert!(tries::settled(seen[0].0 as u64 + 10, || held().0 as u64) <= seen[0].0 as u64 + 10, "{seen:?}");
        // The heap keeps freed blocks and gives them back when it likes: 27 to
        // 50 MB, up and down, over 800 pictures (and 12,000 small ones leave
        // nothing). So the least at the end against the most at the start: a
        // buffer forgotten with every picture is still found.
        let most = seen[..3].iter().map(|s| s.1).max().unwrap();
        let least = seen[3..].iter().map(|s| s.1).min().unwrap();
        assert!(tries::settled(most + 10, || held().1.min(least)) <= most + 10, "{seen:?}");
    }
    println!("child ok");
}

#[test]
fn a_hundred_opens_leave_nothing_behind() {
    child("hundred_opens_child", &[]);
}

/// Run only as the child of `without_avx2_the_same_picture`: the pixels of a
/// few files, and the big picture written, into the folder named.
#[test]
fn held_cpu_child() {
    let Some(out) = std::env::var_os("DFV_TEST_JP2_OUT").map(PathBuf::from).filter(|_| is_child()) else {
        return;
    };
    dfv_engine::budget::apply_sim_cpu();
    for (i, path) in JP2.iter().map(|n| dir().join(n)).chain(big().iter().cloned()).enumerate() {
        fs::write(out.join(format!("{i}.rgb")), load(&path, PLENTY).unwrap().1).unwrap();
    }
    for (i, lossless) in [true, false].into_iter().enumerate() {
        extra::save(&out.join(format!("{i}.jp2")), "jp2", &Page { lossless, threads: 4, ..page(&picture()) }).unwrap();
    }
    println!("child ok");
}

#[test]
fn without_avx2_the_same_picture() {
    let paths: Vec<PathBuf> = JP2.iter().map(|n| dir().join(n)).chain(big().iter().cloned()).collect();
    let want: Vec<Vec<u8>> = paths.iter().map(|p| load(p, PLENTY).unwrap().1).collect();
    for cpu in ["sse41", "sse2"] {
        let out = temp(cpu);
        fs::create_dir_all(&out).unwrap();
        child("held_cpu_child", &[("DFV_SIM_CPU", cpu), ("DFV_TEST_JP2_OUT", out.to_str().unwrap())]);
        for (path, i) in paths.iter().zip(0..) {
            let got = fs::read(out.join(format!("{i}.rgb"))).unwrap();
            assert!(got == want[i], "{cpu}, {}: other pixels", path.display());
        }
        for (i, made) in big().iter().enumerate() {
            assert!(fs::read(out.join(format!("{i}.jp2"))).unwrap() == fs::read(made).unwrap(), "{cpu}: another file written");
        }
        let _ = fs::remove_dir_all(&out);
    }
}
