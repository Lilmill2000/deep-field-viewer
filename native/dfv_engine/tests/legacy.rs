//! The ten old kinds (PHASE6_DESIGN F1 and F2): SGI, Sun raster, MSP, DCX, XBM,
//! XPM, ICNS, BLP, IM and Photo CD. The files of `make_legacy.py` in every
//! variety that is read, against the pictures they were made of (it has seen to it
//! that 1.1.0 shows the same, but for what GATE1 1.4 lists from 42 on); files that
//! are cut, changed or lie about their size, with 1 GB of memory at the most.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;
#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::fixture::{self, load, Want, PLENTY};
use common::{Json, Parser};
use dfv_engine::mapped::Mapped;
use dfv_engine::rare::{legacy, Values};
use dfv_engine::{ErrorKind, How, Kind, Store};

const KINDS: [Kind; 10] =
    [Kind::Sgi, Kind::Sun, Kind::Msp, Kind::Dcx, Kind::Xbm, Kind::Xpm, Kind::Icns, Kind::Blp, Kind::Im, Kind::Pcd];

fn folder() -> PathBuf {
    fixture::dir().join("old")
}

/// make_legacy.py's files: name and facts.
fn files() -> Vec<(String, Json)> {
    let index = folder().join("old.json");
    let text = fs::read_to_string(&index).unwrap_or_else(|e| panic!("{}: {e} (run tests/fixtures/make.py first)", index.display()));
    let Json::List(files) = Parser::parse(&text) else { panic!("no list") };
    files.into_iter().map(|f| (f.at("name").str().unwrap().to_string(), f)).collect()
}

fn kind(facts: &Json) -> Kind {
    Kind::from_name(facts.at("kind").str().unwrap()).unwrap()
}

fn check(name: &str, facts: &Json) {
    let (store, px, outcome) = load(&folder().join(name), PLENTY).unwrap_or_else(|e| panic!("{e}"));
    let (h, num) = (store.header(), |k: &str| facts.at(k).num().unwrap());
    assert_eq!(h.kind, kind(facts));
    assert_eq!((h.width as f64, h.height as f64), (num("width"), num("height")), "size");
    assert_eq!((h.bits as f64, h.pages as f64), (num("bits"), num("pages")), "bits, pages");
    assert_eq!(&Json::Bool(h.grey), facts.at("grey"), "grey");
    assert_eq!(outcome.how, format!("{} via this viewer's reader", h.kind.display_name().unwrap()));
    assert_eq!((h.turn, h.top, h.ppi), (1, 0, None));
    assert_eq!(&Json::Bool(outcome.warning.is_some()), facts.at("warned"), "a warning");
    let want = fs::read(folder().join(format!("{name}.rgb"))).unwrap();
    assert_eq!(px.len(), want.len());
    let worst = px.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    let first = px.iter().zip(&want).position(|(a, b)| a != b).unwrap_or(0) / 3;
    assert_eq!(worst, 0, "the pixels differ, from {}, {} on", first % h.width as usize, first / h.width as usize);
}

#[test]
fn every_variety_is_the_picture_it_was_made_of() {
    let files = files();
    let mut failed = Vec::new();
    for (name, facts) in &files {
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| check(name, facts))) {
            failed.push(format!("{name}: {}", p.downcast_ref::<String>().cloned().unwrap_or_default()));
        }
    }
    assert!(failed.is_empty(), "{} of {}:\n{}", failed.len(), files.len(), failed.join("\n"));
    for kind in KINDS {
        let of = files.iter().filter(|(_, f)| self::kind(f) == kind);
        // Some go by another ending, but an IM file, which has nothing else to be known by.
        let ending = |n: &str| Path::new(n).extension().unwrap().to_str().unwrap().to_string();
        let kinds = dfv_engine::kinds::of(kind).unwrap();
        let named = of.clone().filter(|(n, _)| !kinds.exts.contains(&format!(".{}", ending(n)).as_str())).count();
        assert!(of.count() >= 4 && (named > 0) == (kind != Kind::Im), "{kind:?}: {named}");
    }
}

/// Those of `make.py`'s own list, which `tests_native` opens too.
#[test]
fn what_pillow_writes_is_as_1_1_0_shows_it() {
    let list = fixture::named(&["old_"]);
    assert_eq!(list.len(), 11);
    for one in list.iter().filter(|(name, _)| name != "old_xbm.xbm") {     // (GATE1 1.4 item 42)
        let kind = dfv_engine::identify(&fixture::dir().join(&one.0)).unwrap().unwrap();
        fixture::check_all(std::slice::from_ref(one), kind, |_| Want::Python { tolerance: 0 });
    }
}

#[test]
fn a_page_can_be_asked_for() {
    let open = |name: &str, page: u32| -> Result<(u32, u32, Vec<u8>), dfv_engine::Error> {
        let store = Store::open_how(&folder().join(name), PLENTY, How { page, ..How::default() })?;
        let (mut frame, _) = store.load_frame()?;
        assert_eq!((store.header().asked.page, frame.rows().len()), (page, store.header().width as usize * store.header().height as usize * 3));
        Ok((store.header().width, store.header().pages, frame.rows().to_vec()))
    };
    // The second is the first with every colour turned round (make_legacy.py's `other`).
    for (name, pages) in [("dcx_3.dcx", 3), ("im_frames.im", 2)] {
        let (first, second) = (open(name, 0).unwrap(), open(name, 1).unwrap());
        assert_eq!((first.1, second.1), (pages, pages), "{name}");
        assert!(first.2.iter().zip(&second.2).all(|(a, b)| *a == 255 - b), "{name}");
        let e = open(name, pages).unwrap_err();
        assert_eq!((e.kind, e.reason), (ErrorKind::Value, format!("This file has no page {}: it ends with page {pages}.", pages + 1)));
    }
}

/// The rows of a large packed Sun raster are made by several threads, which
/// begin in the middle of it, and of a run.
#[test]
fn a_large_packed_sun_raster_is_the_plain_one() {
    let (w, h) = (3001, 2400);
    let mut dice = Dice(7);
    let mut px = Vec::with_capacity((w + 1) * h);
    while px.len() < (w + 1) * h {
        let (n, value) = ([1, 2, 7, 900][dice.below(4)], [0x80, dice.below(256) as u8][dice.below(2)]);
        px.extend(std::iter::repeat_n(value, 1 + dice.below(n)));
    }
    px.truncate((w + 1) * h);
    let file = |layout: u32, body: &[u8]| {
        let head = [0x59A6_6A95, w as u32, h as u32, 8, body.len() as u32, layout, 0, 0];
        [&head.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>()[..], body].concat()
    };
    let mut packed = Vec::new();
    for run in px.chunk_by(|a, b| a == b).flat_map(|run| run.chunks(256)) {
        match (run.len(), run[0]) {
            (1, 0x80) => packed.extend([0x80, 0]),
            (1, v) => packed.push(v),
            (n, v) => packed.extend([0x80, (n - 1) as u8, v]),
        }
    }
    let path = std::env::temp_dir().join(format!("dfv-sun-{}", std::process::id()));
    let read = |data: &[u8]| {
        fs::write(&path, data).unwrap();
        let (_, px, outcome) = load(&path, PLENTY).unwrap_or_else(|e| panic!("{e}"));
        fs::remove_file(&path).unwrap();
        (px, outcome.warning)
    };
    let want: Vec<u8> = px.chunks(w + 1).flat_map(|row| &row[..w]).flat_map(|&v| [v; 3]).collect();
    assert!(read(&file(1, &px)) == (want.clone(), None));
    assert!(read(&file(2, &packed)) == (want.clone(), None));
    // Cut: what is there, and black.
    let (some, warning) = read(&file(2, &packed[..packed.len() / 2]));
    let there = some.iter().zip(&want).position(|(a, b)| a != b).unwrap();
    assert!(warning.is_some() && there > w * h && some[there + 3 * w..].iter().all(|&v| v == 0), "{there}");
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

const LIMIT: u64 = 1 << 30;
const CHILD: &str = "DFV_TEST_LEGACY";

/// Reads `data` as `kind`, by the reader itself or, `whole`, as a file by the
/// store; "words", "picture" or "picture with a warning". `worst`: the longest that
/// one took. (One that seems slow is read again: the PC may be at work.)
fn tried(kind: Kind, data: &[u8], whole: Option<&Path>, worst: &mut Duration) -> &'static str {
    let mut least = Duration::MAX;
    for _ in 0..4 {
        let (answer, took) = once(kind, data, whole);
        least = least.min(took);
        if least < Duration::from_millis(100) {
            *worst = least.max(*worst);
            return answer;
        }
    }
    *worst = least.max(*worst);
    once(kind, data, whole).0
}

fn once(kind: Kind, data: &[u8], whole: Option<&Path>) -> (&'static str, Duration) {
    let start = Instant::now();
    let answer = if let Some(path) = whole {
        fs::write(path, data).unwrap();
        match load(path, PLENTY) {
            Ok((_, _, o)) => Ok(o.warning.is_some()),
            Err(e) => {
                assert!(e.kind != ErrorKind::Internal && !e.reason.is_empty(), "{e:?}");
                Err(())
            }
        }
    } else {
        match legacy::read(kind, Path::new("a"), &Arc::new(Mapped::from_vec(data.to_vec())), PLENTY) {
            Ok(got) => {
                let a = &got.array;
                let Values::U8(px) = &a.values else { panic!("not bytes") };
                assert!(a.width > 0 && a.height > 0);
                Ok(match got.later {
                    Some(rows) => !rows(0, &mut vec![0; a.width * a.height * 3]),
                    None => {
                        assert_eq!(px.len(), a.width * a.height * a.channels);
                        got.warning.is_some()
                    }
                })
            }
            Err(_) => Err(()),
        }
    };
    let took = start.elapsed();
    let answer = match answer {
        Ok(false) => "picture",
        Ok(true) => "picture with a warning",
        Err(()) => "words",
    };
    (answer, took)
}

/// Run by the test below in a process of its own that gets 1 GB.
#[test]
fn damaged_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let job = job::Job::of_this_process();
    job.set(Some(LIMIT));
    let path = std::env::temp_dir().join(format!("dfv-legacy-{}", std::process::id()));
    let files = files();
    for kind in KINDS {
        let sound: Vec<Vec<u8>> = files.iter().filter(|(_, f)| self::kind(f) == kind).map(|(n, _)| fs::read(folder().join(n)).unwrap()).collect();
        let (mut dice, mut worst) = (Dice(0x9E37_79B9 + kind as u64), Duration::ZERO);
        let mut counts = std::collections::BTreeMap::new();
        for i in 0..2000 {
            let mut data = sound[i % sound.len()].clone();
            // The heads are what matters most: half of the changes are there.
            let head = data.len().min(700);
            match dice.below(4) {
                0 => data.truncate(dice.below(data.len())),
                1 => {
                    let (at, n) = (dice.below(data.len()), 1 + dice.below(64));
                    data.drain(at..(at + n).min(data.len()));
                }
                more => {
                    for _ in 0..1 + dice.below(8) {
                        let at = dice.below(if more == 2 { head } else { data.len() });
                        data[at] = [0, 0xFF, 0x80, 0x7F, dice.below(256) as u8][dice.below(5)];
                    }
                }
            }
            let whole = (i % 20 == 0).then(|| path.with_extension(["bin", "im"][(kind == Kind::Im) as usize]));
            *counts.entry(tried(kind, &data, whole.as_deref(), &mut worst)).or_insert(0) += 1;
        }
        println!("{kind:?}: {counts:?}, the slowest {worst:?}, {} MB at the most so far", job::peak() >> 20);
        assert!(worst < Duration::from_secs(1), "{kind:?}: {worst:?}");
        assert!(counts.len() > 1, "{kind:?}: {counts:?}");
    }

    // Sizes that lie, of files of a few bytes.
    let text = |s: &str| s.as_bytes().to_vec();
    let be = |v: &[u32]| v.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<u8>>();
    let sgi = |rle: u8, bytes: u8, w: u16, h: u16| {
        let mut d = vec![0x01, 0xDA, rle, bytes, 0, 3];
        d.extend([w, h, 4].iter().flat_map(|v| v.to_be_bytes()));
        d.resize(700, 0);
        d
    };
    let msp = |magic: &[u8; 4], w: u16, h: u16| [&magic[..], &w.to_le_bytes(), &h.to_le_bytes(), &[1; 90]].concat();
    let blp = |version: u8, compression: u32, encoding: [u8; 4], w: u32, h: u32| {
        let mut d = [&b"BLP"[..], &[version], &compression.to_le_bytes(), &encoding, &w.to_le_bytes(), &h.to_le_bytes()].concat();
        d.resize(1300, 7);
        d
    };
    let mut icon = be(&[0x69636E73, 200, 0x69633037, 180, 0x89504E47, 0x0D0A1A0A, 13, 0x49484452, 60000, 60000]);
    icon.extend([8, 6, 0, 0, 0]);
    let mut jpeg = blp(b'1', 0, [8, 0, 0, 0], 65000, 65000);
    jpeg.truncate(156);
    jpeg[28..32].copy_from_slice(&160u32.to_le_bytes());
    jpeg[92..96].copy_from_slice(&40u32.to_le_bytes());
    jpeg.extend([0, 0, 0, 0, 0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0xFD, 0xE8, 0xFD, 0xE8, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 0xFF, 0xDA, 0, 12, 3, 1, 0, 2, 0, 3, 0, 0, 63, 0]);
    let lies: Vec<(Kind, Vec<u8>)> = vec![
        (Kind::Sgi, sgi(0, 1, 65535, 65535)), (Kind::Sgi, sgi(1, 1, 65535, 65535)), (Kind::Sgi, sgi(1, 2, 65535, 4)),
        (Kind::Sun, be(&[0x59A66A95, u32::MAX, u32::MAX, 32, 0, 1, 0, 0, 0])), (Kind::Sun, be(&[0x59A66A95, 60000, 60000, 24, 0, 2, 1, u32::MAX, 0])),
        (Kind::Sun, be(&[0x59A66A95, 1, u32::MAX, 1, 0, 2, 0, 0, 0])), (Kind::Msp, msp(b"DanM", 65535, 65535)), (Kind::Msp, msp(b"LinS", 65535, 65535)),
        (Kind::Xbm, text("#define a_width 4000000000\n#define a_height 4000000000\nstatic char a_bits[] = {1,2};")),
        (Kind::Xbm, text("#define a_width 99999999999999999999999\n#define a_height 1\nstatic char a_bits[] = {1,2};")),
        (Kind::Xpm, text("/* XPM */ \"4000000000 4000000000 1 8\", \"aaaaaaaa c red\", \"aaaaaaaa\"")),
        (Kind::Xpm, text("/* XPM */ \"1 1 4000000000 1\", \"a c red\", \"a\"")), (Kind::Icns, icon),
        (Kind::Blp, jpeg), (Kind::Blp, blp(b'1', 1, [8, 0, 0, 0], u32::MAX, u32::MAX)), (Kind::Blp, blp(b'2', 1, [2, 8, 7, 0], 60000, 60000)),
        (Kind::Blp, blp(b'2', 1, [3, 8, 7, 0], 60000, 60000)),
        (Kind::Im, text("Image type: RGB image\r\nImage size (x*y): 99999999999*99999999999\r\nFile size (no of images): 1e99\r\n\x1a....")),
        (Kind::Im, text("Image type: L 32F image\r\nImage size (x*y): 1e300*1\r\n\x1a....")), (Kind::Pcd, [&[0; 2048][..], b"PCD_", &[3; 4000]].concat()),
    ];
    // (JPEG 2000: the size is in its codestream, whatever the box before it says.)
    let j2k = ["icns_j2k.icns", "icns_jp2.icns"].iter().flat_map(|name| [4097u32, 8000, 12000].map(|side| {
        let mut data = fs::read(folder().join(name)).unwrap();
        let at = data.windows(4).position(|w| w == [0xFF, 0x4F, 0xFF, 0x51]).unwrap() + 8;
        data[at..at + 8].copy_from_slice(&[side.to_be_bytes(), side.to_be_bytes()].concat());
        (Kind::Icns, data)
    }));
    let lies: Vec<_> = lies.into_iter().chain(j2k).collect();
    let before = job::peak();
    let mut worst = Duration::ZERO;
    for (i, (kind, data)) in lies.iter().enumerate() {
        assert_eq!(tried(*kind, data, None, &mut worst), "words", "lie {i}, {kind:?}");
        let ending = if *kind == Kind::Im { "im" } else { "bin" };
        assert_eq!(tried(*kind, data, Some(&path.with_extension(ending)), &mut worst), "words", "lie {i}, {kind:?}");
    }
    println!("{} sizes that lie: the slowest {worst:?}, {} MB more at the most", lies.len(), (job::peak() - before) >> 20);
    assert!(worst < Duration::from_secs(1) && job::peak() - before < 64 << 20);
    for ending in ["bin", "im"] {
        let _ = fs::remove_file(path.with_extension(ending));
    }

    // Long files that ask for much work or memory.
    let xpm = |colours: usize, rows: usize, colour: &str, then: &str, n: usize| text(&format!("/* XPM */ \"1 {rows} {colours} 1\",{}{}", colour.repeat(colours), then.repeat(n)));
    let icon = |part: &[u8], n: usize| {
        let sound = [b"il32\0\0\x0c\x08".as_slice(), &[9; 32 * 32 * 3]].concat();
        [&b"icns\0\0\0\0"[..], &part.repeat(n), &sound].concat()
    };
    for (what, kind, data, want) in [
        ("rows that aren't there", Kind::Xpm, xpm(1, 1_000_000, "\"a c red\"", "a", 1_000_000), "picture with a warning"),
        ("comments without an end", Kind::Xpm, xpm(1, 330_000, "\"a c red\"", "/*a", 330_000), "picture with a warning"),
        ("colours by name", Kind::Xpm, xpm(200_000, 1, "\"a c yellowgreen\"", "\"a\"", 1), "picture"),
        ("a colour without an end", Kind::Xpm, [text("/* XPM */ \"1 1 1 1\",\"a c "), vec![0xFF; 100 << 20]].concat(), "words"),
        ("comments in numbers", Kind::Xbm, text(&format!("#define a_width 8\n#define a_height 400000\nstatic char a_bits[] = {{{}", "/*a".repeat(330_000))), "picture with a warning"),
        ("parts of an icon", Kind::Icns, icon(b"abcd\0\0\0\x08", 8 << 20), "picture"),
    ] {
        let (before, mut worst) = (job::peak(), Duration::ZERO);
        assert_eq!(tried(kind, &data, None, &mut worst), want, "{what}");
        println!("{what}: {} MB in {worst:?}, {} MB more at the most", data.len() >> 20, (job::peak() - before) >> 20);
        // (A copy of the file is made here.)
        assert!(worst < Duration::from_secs(1), "{what}: {worst:?}");
        assert!(job::peak() - before < data.len() as u64 + (64 << 20), "{what}: {} MB", (job::peak() - before) >> 20);
    }
    println!("child ok");
}

#[test]
fn damaged_files_end_in_words_or_a_picture() {
    let mut run = std::process::Command::new(std::env::current_exe().unwrap());
    let out = job::felt(run.args(["--exact", "damaged_child", "--nocapture", "--test-threads=1"]).env(CHILD, "1")).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "the child failed ({}):\n{text}", out.status);
}
