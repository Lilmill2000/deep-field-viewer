//! JPEG-LS (PHASE6_DESIGN F13): make_jls.py's files as Python shows them, or as
//! they were made where Python shows them otherwise or not at all; files that are
//! damaged, stopped and watched; and our own files read back. (All bits of 490
//! more: `jls::tests` in the engine.)
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;
#[cfg(windows)]
#[path = "common/job.rs"]
mod job;
#[path = "common/tries.rs"]
mod tries;

use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::fixture::{self, dir, load, Want, PLENTY};
use dfv_engine::export::extra::{self, Page, Pixels};
use dfv_engine::export::geometry::View;
use dfv_engine::rich::{read::read, Picture, Samples};
use dfv_engine::{messages, Budget, ErrorKind, Kind, Store};

fn temp(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("jls-tests");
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
        ((self.0 >> 8) % n as u64) as usize
    }
}

/// What the files of jls_own.bin show, by name: width, height, RGB.
fn own() -> BTreeMap<String, (u32, u32, Vec<u8>)> {
    let all = fs::read(dir().join("jls_own.bin")).expect("run make.py first");
    let (mut rest, mut own) = (&all[..], BTreeMap::new());
    while !rest.is_empty() {
        let [name, w, h] = std::array::from_fn(|i| u32::from_le_bytes(rest[4 * i..][..4].try_into().unwrap()));
        let (name, more) = rest[16..].split_at(name as usize);
        let (rgb, more) = more.split_at((w * h * 3) as usize);
        own.insert(String::from_utf8(name.to_vec()).unwrap(), (w, h, rgb.to_vec()));
        rest = more;
    }
    own
}

#[test]
fn every_fixture_as_python_or_as_it_was_made() {
    let own = own();
    let list = fixture::named(&["jls_"]);
    assert!(list.len() >= 40, "{} fixtures", list.len());
    let mut by_python = 0;
    for (name, e) in &list {
        if name.starts_with("jls_cut") {
            continue; // (Python shows nothing of it: a_cut_file_shows_what_it_has)
        }
        if let Some((w, h, rgb)) = own.get(name) {
            let (store, px, outcome) = load(&dir().join(name), PLENTY).unwrap_or_else(|e| panic!("{name}: {e}"));
            let hd = store.header();
            assert_eq!((hd.kind, hd.width, hd.height, outcome.warning), (Kind::JpegLs, *w, *h, None), "{name}");
            assert!(px == *rgb, "{name}: other pixels");
        }
        // (Its error is CharLS' own, or it shows some otherwise: then ours is right.)
        if e.at("error").is_null() && !name.starts_with("jls_two") && !name.starts_with("jls_five") {
            fixture::check(name, e, Kind::JpegLs, Want::Python { tolerance: 0 });
            by_python += 1;
        }
    }
    println!("{} files, {by_python} of them as Python, {} as they were made", list.len(), own.len());
    assert!(by_python >= 35 && own.len() >= 20);
}

/// The rows before the cut, and a warning; nothing before the first row is an
/// error, and so is a picture far bigger than the file can hold.
#[test]
fn a_cut_file_shows_what_it_has() {
    let (_, whole, _) = load(&dir().join("jls_rgb.jls"), PLENTY).unwrap();
    let (store, px, outcome) = load(&dir().join("jls_cut.jls"), PLENTY).unwrap();
    assert_eq!(outcome.warning.as_deref(), Some(messages::INCOMPLETE));
    let row = store.header().width as usize * 3;
    let same = px.chunks(row).zip(whole.chunks(row)).take_while(|(a, b)| a == b).count();
    let black = px.chunks(row).rev().take_while(|r| r.iter().all(|&v| v == 0)).count();
    println!("{same} rows, {black} black, of {}", store.header().height);
    assert_eq!(same + black, store.header().height as usize);
    assert!(same > 100);

    // Of three scans two: red and green are there, and grey is shown.
    let data = fs::read(dir().join("jls_planes.jls")).unwrap();
    let scans: Vec<usize> = (0..data.len() - 1).filter(|&i| data[i..i + 2] == [0xFF, 0xDA]).collect();
    let path = temp("two-scans.jls");
    fs::write(&path, &data[..scans[2]]).unwrap();
    let (_, px, outcome) = load(&path, PLENTY).unwrap();
    assert_eq!(outcome.warning.as_deref(), Some(messages::INCOMPLETE));
    assert!(px.as_chunks::<3>().0.iter().zip(whole.as_chunks::<3>().0).all(|(a, b)| *a == [b[0]; 3]));

    fs::write(&path, &data[..scans[0] + 12]).unwrap();
    assert_eq!(load(&path, PLENTY).err().unwrap().kind, ErrorKind::Damaged);
    let mut huge = data.clone();
    huge[7..11].fill(0xFF);
    fs::write(&path, &huge[..4000]).unwrap();
    let e = load(&path, PLENTY).err().unwrap();
    assert_eq!(e.reason, messages::png_size_claim(65535, 65535));
}

/// Restart markers: a hole in one run of rows leaves the others as they are.
#[test]
fn a_hole_ends_at_the_next_restart_marker() {
    let want = &own()["jls_dri.jls"].2;
    let mut data = fs::read(dir().join("jls_dri.jls")).unwrap();
    let marks: Vec<usize> = (0..data.len() - 1).filter(|&i| data[i] == 0xFF && (0xD0..0xD8).contains(&data[i + 1])).collect();
    // (Between the second and the third of the first scan: a code no error has.)
    data[marks[1] + 12..marks[1] + 30].fill(0);
    let path = temp("hole.jls");
    fs::write(&path, &data).unwrap();
    let (store, px, outcome) = load(&path, PLENTY).unwrap();
    assert!(outcome.warning.is_some());
    let row = store.header().width as usize * 3;
    let wrong: Vec<usize> = (0..store.header().height as usize).filter(|y| px[y * row..][..row] != want[y * row..][..row]).collect();
    println!("rows that differ: {wrong:?}");
    assert!(!wrong.is_empty() && wrong.iter().all(|y| (16..24).contains(y)));
}

/// The rich road: 9 bits and more as 16, 8 and fewer not at all.
#[test]
fn all_bits_are_kept() {
    let never = AtomicI32::new(0);
    let get = |name: &str| read(&dir().join(name), Kind::JpegLs, Default::default(), false, PLENTY, &never).unwrap();
    for name in ["jls_grey.jls", "jls_rgb7.jls", "jls_palette.jls"] {
        assert!(get(name).is_none(), "{name}");
    }
    for depth in 9..=16u32 {
        let name = format!("jls_ramp{depth}.jls");
        let got = get(&name).unwrap_or_else(|| panic!("{name}"));
        let Samples::U16(v) = &got.samples else { panic!("{name}") };
        let (n, most) = (got.width, (1 << depth) - 1);
        for (x, px) in v.as_chunks::<3>().0.iter().enumerate() {
            let value = x as u32 * most / (n - 1);
            assert_eq!(*px, [((value * 65535 + most / 2) / most) as u16; 3], "{name} at {x}");
        }
        // And as the plain road shows it.
        let (_, px, _) = load(&dir().join(&name), PLENTY).unwrap();
        let near = px.iter().zip(v).map(|(a, b)| a.abs_diff((b >> 8) as u8)).max();
        assert!(near <= Some(1), "{name}: {near:?}");
    }
    let got = get("jls_rgb16.jls").unwrap();
    let (_, px, _) = load(&dir().join("jls_rgb16.jls"), PLENTY).unwrap();
    let Samples::U16(v) = &got.samples else { panic!() };
    assert!(px.iter().zip(v).all(|(a, b)| *a == (b >> 8) as u8));
}

fn view(data: &[u8], w: u32, h: u32) -> View<'_> {
    View { data, stride: w as usize * 3, w, h }
}

fn written(page: &Page) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    (extra::of("jls").unwrap().write.unwrap())(page, &mut out).unwrap();
    out.into_inner()
}

/// Our files, of 8 bits and of 16, in colour and grey: the pixels, and the same
/// bytes on any number of threads. They stay in native/target/jls-tests with
/// their pixels: `check_extra.py` has CharLS read them.
#[test]
fn our_files_read_back() {
    let mut dice = Dice(0xD1CE);
    for (i, (w, h)) in [(1, 1), (2, 1), (1, 9), (7, 5), (640, 311), (2999, 401), (65_535, 2), (3, 2000)].into_iter().enumerate() {
        for grey in [false, true] {
            let grain = [1, 300, 9000, 65536][i % 4];
            let mut v = Vec::with_capacity(w * h * 3);
            for at in 0..w * h {
                let base = 20_000.0 + 15_000.0 * ((at % w) as f64 / 50.0).sin() * ((at / w) as f64 / 31.0).cos();
                let mut one = |part: usize| (base as usize + part * 3000 + dice.below(grain)).min(65535) as u16;
                let px = [one(0), one(1), one(2)];
                v.extend(if grey { [px[0]; 3] } else { px });
            }
            let small: Vec<u8> = v.iter().map(|v| (v >> 8) as u8).collect();
            let name = format!("{w}x{h}-{}", if grey { "grey" } else { "rgb" });
            let never = AtomicI32::new(0);

            let page = Page { threads: 1 + i % 4, ..Page::new(Pixels::Plain(view(&small, w as u32, h as u32))) };
            let file = written(&page);
            assert!(file == written(&Page { threads: 1, ..page }), "{name}");
            let path = temp(&format!("{name}-8.jls"));
            fs::write(&path, &file).unwrap();
            fs::write(path.with_extension("raw"), &small).unwrap();
            let (store, px, outcome) = load(&path, PLENTY).unwrap();
            assert_eq!((outcome.warning, store.header().grey, store.header().bits), (None, grey || (w, h) == (1, 1) && small[0] == small[1] && small[1] == small[2], 8), "{name}");
            assert!(px == small, "{name}");

            let samples = Samples::U16(v.clone());
            let deep = Picture { width: w as u32, height: h as u32, alpha: false, samples };
            let file = written(&Page { threads: 1 + i % 3, ..Page::new(Pixels::Rich(&deep)) });
            let path = temp(&format!("{name}-16.jls"));
            fs::write(&path, &file).unwrap();
            fs::write(path.with_extension("raw"), Vec::from_iter(v.iter().flat_map(|v| v.to_le_bytes()))).unwrap();
            assert_eq!(Store::open(&path, PLENTY).unwrap().header().bits, 16);
            let back = read(&path, Kind::JpegLs, Default::default(), false, PLENTY, &never).unwrap().unwrap();
            assert!(back == deep, "{name}");
        }
    }
}

/// Copies with bytes changed, cut out or missing at the end, and random bytes
/// behind a sound head: a picture or an error each time, never a crash or a wait,
/// or more memory than is told. A tenth of 4,000 here; DFV_JLS_DAMAGED: how many.
#[test]
fn damaged_files_end_in_a_picture_or_an_error() {
    #[cfg(windows)]
    let job = job::Job::of_this_process();
    #[cfg(windows)]
    job.set(Some(6 << 30));
    let many = std::env::var("DFV_JLS_DAMAGED").ok().and_then(|n| n.parse().ok()).unwrap_or(400usize);
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let list = fixture::named(&["jls_"]);
    let mut files: Vec<Vec<u8>> = list.iter().map(|(name, _)| fs::read(dir().join(name)).unwrap()).collect();
    // (With the longest codes and the most RESET.)
    files.extend(["up to 40000 near 250", "reset of 65535"].map(one_of_many));
    let budget = Budget { ram: 4 << 30, ..PLENTY };
    let path = temp("damaged.jls");
    let (mut opened, mut warned, mut refused, mut longest) = (0, 0, 0, (Duration::ZERO, 0));
    for i in 0..many {
        let whole = &files[i % files.len()];
        let mut data = whole.clone();
        let span = if dice.below(4) == 0 { data.len().min(60) } else { data.len() };
        match dice.below(5) {
            0 => data.truncate(1 + dice.below(whole.len() - 1)),
            1 => {
                let from = dice.below(span);
                data.drain(from..(from + 1 + dice.below(200)).min(whole.len()));
            }
            2 => {
                let from = data.windows(2).position(|two| two == [0xFF, 0xDA]).unwrap() + 8;
                data[from.min(whole.len() - 1)..].fill_with(|| dice.below(256) as u8);
            }
            _ => (0..1 + dice.below(8)).for_each(|_| data[dice.below(span)] = dice.below(256) as u8),
        }
        fs::write(&path, &data).unwrap();
        let started = Instant::now();
        match load(&path, budget) {
            Ok((_, _, outcome)) => {
                opened += 1;
                warned += outcome.warning.is_some() as usize;
            }
            Err(e) => {
                assert_ne!(e.kind, ErrorKind::Internal, "copy {i}: {e:?}");
                refused += 1;
            }
        }
        longest = longest.max((started.elapsed(), i));
    }
    println!("{many}: {opened} opened, {warned} of them with a warning, {refused} refused, the longest {longest:?}");
    assert!(refused > many / 20 && warned > many / 20 && opened > warned);
    assert!(longest.0 < Duration::from_secs(20), "{longest:?}");
}

/// A file of jls_many.bin, by its name there.
fn one_of_many(name: &str) -> Vec<u8> {
    let all = fs::read(dir().join("jls_many.bin")).unwrap();
    let mut rest = &all[..];
    while !rest.is_empty() {
        let [n, file, w, h, parts, _] = std::array::from_fn(|i| u32::from_le_bytes(rest[4 * i..][..4].try_into().unwrap()) as usize);
        let (its, more) = rest[24..].split_at(n);
        if its == name.as_bytes() {
            return more[..file].to_vec();
        }
        rest = &more[file + w * h * parts * 2..];
    }
    panic!("{name}: not there")
}

/// What is kept of holes and restart markers takes no memory to speak of, however
/// many a small file has: a row of one pixel and a hole in turns, 6 million of them,
/// and 10 million markers in a picture of 64 rows. (In a process of its own, to
/// count what it takes.)
#[cfg(windows)]
#[test]
fn a_file_of_markers_takes_no_more_than_its_picture() {
    let (name, many) = ("a_file_of_markers_takes_no_more_than_its_picture", "DFV_JLS_MARKERS");
    if let Some(path) = std::env::var_os(many) {
        let before = job::peak();
        let (store, _, outcome) = load(Path::new(&path), PLENTY).unwrap();
        assert!(outcome.warning.is_some());
        let picture = store.header().width as u64 * store.header().height as u64 * 3;
        let more = (job::peak() - before).saturating_sub(picture) >> 20;
        println!("{} x {}: {more} MB beside the picture's {}", store.header().width, store.header().height, picture >> 20);
        assert!(more < 40, "{more} MB");
        return;
    }
    let head = |w: u16, h: u16, sides: &[u8]| {
        let mut file = vec![0xFF, 0xD8, 0xFF, 0xF7, 0, 11, 8];
        file.extend([h.to_be_bytes(), w.to_be_bytes()].concat());
        file.extend([1, 1, 0x11, 0]);
        file.extend(sides);
        file.extend([0xFF, 0xDD, 0, 4, 0, 1, 0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0, 0]);
        file
    };
    let rows = 6_000_000u32;
    let mut tall = head(0, 0, &[&[0xFF, 0xF8, 0, 12, 4, 4][..], &rows.to_be_bytes(), &1u32.to_be_bytes()].concat());
    (0..rows / 2).for_each(|_| tall.extend([0x80, 0xFF, 0xD0, 0xFF, 0xD1]));
    let mut low = head(64, 64, &[]);
    (0..10_000_000).for_each(|_| low.extend([0xFF, 0xD0]));
    for (what, file) in [("tall", tall), ("low", low)] {
        let path = temp(&format!("markers-{what}.jls"));
        let mut file = file;
        if what == "low" {
            let at = file.len() - 20_000_000;
            // (The first row, black. The others have no data.)
            file.splice(at..at, [0xFF, 0x7F, 0xC0]);
        }
        fs::write(&path, &file).unwrap();
        let mut run = std::process::Command::new(std::env::current_exe().unwrap());
        let out = run.args([name, "--exact", "--nocapture"]).env(many, &path).output().unwrap();
        fs::remove_file(&path).unwrap();
        println!("{what}: {}", String::from_utf8_lossy(&out.stdout));
        assert!(out.status.success(), "{what}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

/// A photo-like picture of 12 megapixels in one scan and in three, and in grey of
/// 16 bits.
fn big() -> [PathBuf; 2] {
    static MADE: std::sync::OnceLock<[PathBuf; 2]> = std::sync::OnceLock::new();
    MADE.get_or_init(|| {
        let (w, h) = (4000usize, 3000usize);
        let mut dice = Dice(5);
        let mut v = Vec::with_capacity(w * h * 3);
        for at in 0..w * h {
            let base = 30_000.0 + 20_000.0 * ((at % w) as f64 / 190.0).sin() * ((at / w) as f64 / 131.0).cos();
            let grain = dice.below(1 << 20);
            v.extend([0, 1, 2].map(|part| (base as usize + part * 1500 + (grain >> (5 * part) & 1023)) as u16));
        }
        let small: Vec<u8> = v.iter().map(|v| (v >> 8) as u8).collect();
        let planes = temp("big-planes.jls");
        fs::write(&planes, written(&Page { threads: 4, ..Page::new(Pixels::Plain(view(&small, w as u32, h as u32))) })).unwrap();
        v.as_chunks_mut::<3>().0.iter_mut().for_each(|px| *px = [px[0]; 3]);
        let deep = Picture { width: w as u32, height: h as u32, alpha: false, samples: Samples::U16(v) };
        let grey = temp("big-grey.jls");
        fs::write(&grey, written(&Page { threads: 4, ..Page::new(Pixels::Rich(&deep)) })).unwrap();
        [planes, grey]
    })
    .clone()
}

#[test]
fn a_cancel_stops_it() {
    let mut stopped = 0;
    for path in big() {
        for (workers, after) in [(1, 5), (1, 60), (4, 5), (4, 40)] {
            let what = format!("{}: {workers} workers, asked after {after} ms", path.display());
            stopped += tries::tried(&what, workers, || cancelled(&path, workers, after)) as usize;
        }
    }
    assert!(stopped >= 6, "{stopped} of 8 in time");
}

fn cancelled(path: &Path, workers: usize, after: u64) -> Result<bool, String> {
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
    let Err(e) = got else { return Ok(false) };
    assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
    let took = ended.saturating_duration_since(asked);
    println!("{}: {workers} workers, asked after {after} ms: ended {took:?} later", path.display());
    if took < Duration::from_millis(50) { Ok(true) } else { Err(format!("{took:?}")) }
}

/// The rows are seen as they come, from the top, of one scan and of three.
#[test]
fn bands_land_one_by_one() {
    for path in big() {
        let some = (0..5).any(|_| {
            let store = Arc::new(Store::open(&path, Budget { workers: 2, ..PLENTY }).unwrap());
            let frame = Arc::new(store.frame().unwrap());
            let bands = store.status().bands();
            let loading = store.clone().start(frame.clone());
            let mut seen = Vec::new();
            while !loading.is_finished() {
                let done: Vec<bool> = (0..bands).map(|b| store.status().band_done(b)).collect();
                let n = done.iter().filter(|&&d| d).count();
                if seen.last() != Some(&n) {
                    seen.push(n);
                }
                std::thread::yield_now();
            }
            loading.join().unwrap();
            println!("{}: {} steps of {bands} bands", path.display(), seen.len());
            seen.len() > 5
        });
        assert!(some, "{}", path.display());
    }
}
