//! TIFFs of several pages, and what a page can hold (PHASE6_DESIGN F6, F21), on
//! the files of fixtures/make_tiff.py: every page asked for comes as the
//! picture it was made of, on the plain road and on the rich one, on many
//! threads and on one with little memory, and held reduced. What is missing in
//! a file is told on every one of these roads.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicI32;
use std::time::{Duration, Instant};

use common::{fixture, Json, Parser};
use dfv_engine::how::{Count, How};
use dfv_engine::budget::LevelPlan;
use dfv_engine::rich::{read::read, Picture, Samples};
use dfv_engine::{Budget, Error, ErrorKind, Kind, Store};

static GO: AtomicI32 = AtomicI32::new(0);

fn folder() -> PathBuf {
    fixture::dir().join("pages")
}

/// Every file of make_tiff.py's list.
fn index() -> Vec<(String, Json)> {
    list_of("index.json")
}

fn list_of(name: &str) -> Vec<(String, Json)> {
    let at = folder().join(name);
    let text = fs::read_to_string(&at)
        .unwrap_or_else(|e| panic!(r"{} ({e}): run .venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make_tiff.py", at.display()));
    let Json::List(list) = Parser::parse(&text) else { panic!("{name}") };
    list.into_iter().map(|e| (e.at("name").str().unwrap().to_string(), e)).collect()
}

fn number(e: &Json, key: &str) -> u32 {
    e.at(key).num().unwrap() as u32
}

fn page(page: u32) -> How {
    How { page, ..How::default() }
}

fn plain(path: &Path, how: How, budget: Budget) -> Result<(Store, Vec<u8>, Option<String>), Error> {
    let store = Store::open_how(path, budget, how)?;
    let (mut frame, outcome) = store.load_frame()?;
    let px = frame.rows().to_vec();
    let said = outcome.warning.or_else(|| store.status().warning());
    Ok((store, px, said))
}

fn rich(path: &Path, how: How, budget: Budget) -> Result<Option<Picture>, Error> {
    read(path, Kind::Tiff, how, false, budget, &GO)
}

fn bytes_of(p: &Picture) -> Vec<u8> {
    match &p.samples {
        Samples::U8(s) => s.clone(),
        Samples::U16(s) => s.iter().flat_map(|v| v.to_ne_bytes()).collect(),
        Samples::F32(s) => s.iter().flat_map(|v| v.to_ne_bytes()).collect(),
    }
}

/// The largest difference of two pictures, None: they aren't of one size.
fn levels(a: &[u8], b: &[u8]) -> Option<u32> {
    (a.len() == b.len()).then(|| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0) as u32)
}

/// The largest difference of two rich pictures' samples, in 8-bit levels.
fn rich_levels(a: &[u8], b: &[u8], bits: u32) -> Option<f64> {
    let of = |s: &[u8]| -> Vec<f64> {
        match bits {
            8 => s.iter().map(|&v| v as f64).collect(),
            16 => s.chunks_exact(2).map(|v| u16::from_ne_bytes([v[0], v[1]]) as f64 / 257.0).collect(),
            _ => s.chunks_exact(4).map(|v| f32::from_ne_bytes(v.try_into().unwrap()) as f64 * 255.0).collect(),
        }
    };
    let (a, b) = (of(a), of(b));
    (a.len() == b.len()).then(|| a.iter().zip(&b).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max))
}

/// One look of the index: what is wrong with it.
fn look(path: &Path, pages: u32, e: &Json) -> Result<(), String> {
    let n = number(e, "page");
    let (w, h, near) = (number(e, "width"), number(e, "height"), number(e, "near"));
    let want = fs::read(folder().join(e.at("rgb").str().unwrap())).unwrap();
    let (store, px, said) = plain(path, page(n), fixture::PLENTY).map_err(|e| e.to_string())?;
    let head = store.header();
    let count = store.count_pages(Duration::from_secs(60));
    if (head.width, head.height, count) != (w, h, Count { pages, more: false }) || head.pages > pages || head.pages <= n {
        return Err(format!("{} x {}, {count} pages, {} at first, for {w} x {h}, {pages}", head.width, head.height, head.pages));
    }
    if said.is_some() {
        return Err(format!("it warns: {said:?}"));
    }
    match levels(&px, &want) {
        Some(off) if off <= near => {}
        off => return Err(format!("{off:?} levels away, how {}", head.how)),
    }
    // One worker with memory for the picture and not much more.
    let few = Budget { ram: (w as u64 * h as u64 * 12 + fs::metadata(path).unwrap().len() * 2) * 2 + (96 << 20), workers: 1 };
    let (_, again, _) = plain(path, page(n), few).map_err(|e| format!("on one worker: {e}"))?;
    if again != px {
        return Err(format!("on one worker: {:?} levels away", levels(&again, &px)));
    }
    let got = rich(path, page(n), fixture::PLENTY).map_err(|e| format!("rich: {e}"))?;
    let want = e.at("rich");
    let got = match (&got, want.is_null()) {
        (None, true) => return Ok(()),
        (Some(got), false) => got,
        _ => return Err(format!("rich: {} for {want:?}", if got.is_some() { "a picture" } else { "None" })),
    };
    let bits = number(want, "bits");
    if (got.width, got.height, got.bits() as u32, Json::Bool(got.alpha)) != (w, h, bits, want.at("alpha").clone()) {
        return Err(format!("rich: {} x {}, {} bits, alpha {} for {want:?}", got.width, got.height, got.bits(), got.alpha));
    }
    let samples = fs::read(folder().join(want.at("file").str().unwrap())).unwrap();
    let have = bytes_of(got);
    match rich_levels(&have, &samples, bits) {
        // (Colours that are worked out: as the plain ones, within a level. Any other sample is as it was put in.)
        Some(off) if off == 0.0 || e.at("rich").at("near").num().is_some_and(|near| off <= near) => {}
        off => return Err(format!("rich: {off:?} levels away")),
    }
    match rich(path, page(n), few) {
        Ok(Some(again)) if bytes_of(&again) == have => Ok(()),
        other => Err(format!("rich on one worker: {:?}", other.map(|p| p.is_some()))),
    }
}

#[test]
fn every_page_comes_as_the_picture_it_was_made_of() {
    let (mut wrong, mut looks) = (Vec::new(), 0);
    for (name, e) in index() {
        let (path, pages) = (folder().join(&name), number(&e, "pages"));
        let Json::List(list) = e.at("looks") else { panic!("looks") };
        for l in list {
            looks += 1;
            if let Err(why) = look(&path, pages, l) {
                wrong.push(format!("{name}, page {}: {why}", number(l, "page")));
            }
        }
        // One page further than there is.
        for past in [pages, u32::MAX] {
            let refused = plain(&path, page(past), fixture::PLENTY).err();
            if refused.as_ref().is_none_or(|e| !e.reason.contains("This file has no page")) {
                wrong.push(format!("{name}, page {past}: {refused:?}"));
            }
            if !matches!(rich(&path, page(past), fixture::PLENTY), Ok(None) | Err(_)) {
                wrong.push(format!("{name}, page {past}: a rich picture"));
            }
        }
    }
    println!("{looks} pages looked at");
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
    assert!(looks > 300);
}

/// `path` opened with memory for a sixth of its levels (one level down at least)
/// and loaded: how, and what it warns of. The held level and some regions, asked
/// for in every order, are compared with `px`, the picture's `w` x `h` pixels.
fn held(path: &Path, (w, h): (u32, u32), px: &[u8]) -> Result<(String, Option<String>), String> {
    let ram = (LevelPlan::new(w, h, u64::MAX, false).held_bytes() / 6) as u64;
    let store = Store::open_held(path, Budget { ram, workers: 3 }).map_err(|e| format!("held: {e}"))?;
    let how = format!("{} at level {}", store.header().how, store.header().top);
    assert!(store.header().top > 0, "{how}");
    let reader = store.region_reader().map_err(|e| format!("{how}: {e}"))?;
    let mut frame = store.frame().unwrap();
    store.load(&frame).map_err(|e| format!("held: {e}"))?;
    let k = 1usize << store.header().top;
    let (fw, n) = ((w as usize) / k, (k * k) as u32);
    let mean = |x: usize, y: usize, c: usize| (0..k * k).map(|i| px[((y * k + i / k) * w as usize + x * k + i % k) * 3 + c] as u32).sum::<u32>();
    let bad = frame.rows().iter().enumerate().position(|(i, &v)| (v as u32 * n).abs_diff(mean(i / 3 % fw, i / 3 / fw, i % 3)) > n);
    if let Some(at) = bad {
        return Err(format!("the held level is wrong at {} of row {}", at / 3 % fw, at / 3 / fw));
    }
    let m = h / 2;
    let down = [(0, 0, w, 700.min(m)), (w / 3, m + 1, w / 2, m + 90), (0, h - 5, w, h), (7, 0, 9, h)];
    // (From the bottom up: each begins above where the one before it ended.)
    let up = [(0, h - 300, w, h - 200), (3, m, w - 3, m + 60), (0, m - 40, 50, m - 1), (w / 2, 10, w, 20)];
    for (x0, y0, x1, y1) in down.into_iter().chain(up) {
        let got = reader.read(x0, y0, x1, y1, &GO, 2).map_err(|e| format!("region {x0} {y0} {x1} {y1}: {e}"))?;
        let want: Vec<u8> = (y0..y1).flat_map(|y| &px[(y as usize * w as usize + x0 as usize) * 3..][..(x1 - x0) as usize * 3]).copied().collect();
        if got != want {
            return Err(format!("region {x0} {y0} {x1} {y1}: {:?} levels away", levels(&got, &want)));
        }
    }
    Ok((how, store.status().warning()))
}

/// Too big for the memory told: held reduced, and its regions read again.
#[test]
fn a_page_too_big_for_memory_is_held_reduced() {
    let (mut wrong, mut hows) = (Vec::new(), Vec::new());
    for (name, e) in index() {
        if !name.starts_with("held_") {
            continue;
        }
        let path = folder().join(&name);
        let Json::List(list) = e.at("looks") else { panic!("looks") };
        let size = (number(&list[0], "width"), number(&list[0], "height"));
        let (_, px, _) = plain(&path, page(0), fixture::PLENTY).unwrap();
        match held(&path, size, &px) {
            Ok((how, None)) => hows.push(format!("{name}: {how}")),
            Ok((_, said)) => wrong.push(format!("{name}: it warns: {said:?}")),
            Err(why) => wrong.push(format!("{name}: {why}")),
        }
    }
    println!("{}", hows.join("\n"));
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
    assert!(hows.len() > 12);
}

/// A strip without its length, a lost or a short one, changed bytes: the same is
/// to be seen, and the same said, whether the picture is read whole, on one
/// worker or held reduced. Nothing is said of a strip that was left out.
#[test]
fn what_is_missing_is_told_however_a_page_is_read() {
    let (mut wrong, mut looks) = (Vec::new(), 0);
    for (name, e) in list_of("odd.json") {
        let path = folder().join(&name);
        let (w, h) = (number(&e, "width"), number(&e, "height"));
        let (told, refused) = (e.at("said").str(), *e.at("refused") == Json::Bool(true));
        let mut want = e.at("rgb").str().map(|file| fs::read(folder().join(file)).unwrap());
        // (Room for the picture and not much more: `Tall` with one strip at a time, or `InTurn`.)
        let few = Budget { ram: w as u64 * h as u64 * 12 + (24 << 20), workers: 1 };
        for (way, budget) in [("plenty", fixture::PLENTY), ("one worker", few)] {
            looks += 1;
            match plain(&path, page(0), budget) {
                Err(e) if refused && e.reason.contains("damaged") => {}
                Ok((store, px, said)) if !refused => {
                    if said.is_some() != told.is_some() || told.is_some_and(|told| !said.as_ref().unwrap().contains(told)) {
                        wrong.push(format!("{name}, {way}, {}: {said:?} for {told:?}", store.header().how));
                    }
                    let off = levels(&px, want.get_or_insert_with(|| px.clone()));
                    if off != Some(0) {
                        wrong.push(format!("{name}, {way}, {}: {off:?} levels away", store.header().how));
                    }
                }
                got => wrong.push(format!("{name}, {way}: {:?}", got.map(|_| "read"))),
            }
        }
        looks += 1;
        if refused {
            let ram = (LevelPlan::new(w, h, u64::MAX, false).held_bytes() / 6) as u64;
            let got = Store::open_held(&path, Budget { ram, workers: 3 }).and_then(|store| store.load(&store.frame()?).map(|_| ()));
            if !got.as_ref().is_err_and(|e| e.reason.contains("damaged")) {
                wrong.push(format!("{name}, held: {got:?}"));
            }
            continue;
        }
        match held(&path, (w, h), want.as_deref().unwrap()) {
            Ok((how, said)) => {
                if said.is_some() != told.is_some() || told.is_some_and(|told| !said.as_ref().unwrap().contains(told)) {
                    wrong.push(format!("{name}, {how}: {said:?} for {told:?}"));
                }
            }
            got => wrong.push(format!("{name}, held: {got:?}")),
        }
    }
    println!("{looks} looks");
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
    assert!(looks > 90);
}

/// The pages are found by their directories' heads alone.
#[test]
fn a_page_far_down_is_found_soon() {
    let path = folder().join("stack_70000.tif");
    let took = (0..5).map(|_| {
        let from = Instant::now();
        let store = Store::open_how(&path, fixture::PLENTY, page(69_999)).unwrap();
        let took = from.elapsed();
        assert_eq!(store.count_pages(Duration::from_secs(60)), Count { pages: 70_000, more: false });
        took
    });
    let took = took.min().unwrap();
    assert!(took < Duration::from_millis(250), "{took:?}");
}

/// A page and behind it `n` directories of nothing, each a jump away from the last.
fn scattered(n: usize) -> Vec<u8> {
    const EACH: usize = 4200;
    // The page: 2 x 2 grey pixels, as they are.
    let tags: [(u16, u16, u32); 9] = [(256, 4, 2), (257, 4, 2), (258, 3, 8), (259, 3, 1), (262, 3, 1), (273, 4, 8 + 118), (277, 3, 1), (278, 4, 2), (279, 4, 4)];
    let place = |i: usize| 200 + (i * 7919 % n) * EACH; // (7,919 is prime)
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    out.extend((tags.len() as u16).to_le_bytes());
    for (tag, typ, v) in tags {
        out.extend([&tag.to_le_bytes()[..], &typ.to_le_bytes(), &1u32.to_le_bytes(), &v.to_le_bytes()].concat());
    }
    out.extend((place(0) as u32).to_le_bytes());
    out.resize(8 + 118, 0);
    out.extend([10, 60, 120, 240]);
    out.resize(200 + n * EACH, 0);
    for i in 0..n - 1 {
        let at = place(i) + 2;
        out[at..at + 4].copy_from_slice(&(place(i + 1) as u32).to_le_bytes());
    }
    out
}

/// A page is there as soon as it is found: what comes behind it is counted
/// later, no longer than whoever asks will wait, and a stop is heard.
#[test]
fn a_page_does_not_wait_for_the_count() {
    let path = std::env::temp_dir().join(format!("dfv-scattered-{}.tif", std::process::id()));
    fs::write(&path, scattered(60_000)).unwrap();
    let soon = |took: Duration, what: &str| assert!(took < Duration::from_millis(100), "{what}: {took:?}");
    let least = |f: &dyn Fn()| (0..5).map(|_| { let from = Instant::now(); f(); from.elapsed() }).min().unwrap();
    let store = Store::open_how(&path, fixture::PLENTY, page(0)).unwrap();
    assert_eq!((store.header().pages, store.header().more_pages), (1, true));
    soon(least(&|| drop(Store::open_how(&path, fixture::PLENTY, page(0)).unwrap())), "the open");
    soon(least(&|| drop(rich(&path, page(0), fixture::PLENTY))), "the rich road");
    // Not to the end: at least so many.
    let few = Duration::from_millis(5);
    soon(least(&|| assert!(Store::open_how(&path, fixture::PLENTY, page(0)).unwrap().count_pages(few).more)), "a count of 5 ms");
    let (sizes, count) = dfv_engine::tiff::pages::sizes(&path, few).unwrap();
    assert_eq!((sizes.len(), count), (1, Count { pages: 1, more: true }));
    // To the end; or until the load is told to stop.
    let stopped = Store::open_how(&path, fixture::PLENTY, page(0)).unwrap();
    let from = Instant::now();
    assert_eq!(store.count_pages(Duration::from_secs(60)), Count { pages: 1, more: false });
    let all = from.elapsed();
    stopped.status().cancel();
    let from = Instant::now();
    assert!(stopped.count_pages(Duration::from_secs(60)).more);
    assert!(from.elapsed() < all / 2, "stopped after {:?} of {all:?}", from.elapsed());
    // A page that isn't there is looked for to the end, but for a stop.
    assert!(Store::open_how(&path, fixture::PLENTY, page(1)).is_err_and(|e| e.reason.contains("it ends with page 1")));
    let stop = AtomicI32::new(1);
    let from = Instant::now();
    assert!(read(&path, Kind::Tiff, page(1), false, fixture::PLENTY, &stop).is_err_and(|e| e.kind == ErrorKind::Cancelled));
    assert!(from.elapsed() < all / 2, "stopped after {:?} of {all:?}", from.elapsed());
    fs::remove_file(&path).unwrap();
}

/// Large TIFFs in the folder `DFV_BIG_TIFFS`: how long each road takes, and how
/// late a stop is heard on it.
#[test]
#[ignore = "a measurement, on files named by DFV_BIG_TIFFS"]
fn a_stop_is_heard_soon() {
    let mut files: Vec<PathBuf> = fs::read_dir(std::env::var_os("DFV_BIG_TIFFS").expect("DFV_BIG_TIFFS")).unwrap().map(|f| f.unwrap().path()).collect();
    files.sort();
    let budget = Budget { ram: 8 << 30, workers: std::env::var("DFV_WORKERS").map_or(4, |n| n.parse().unwrap()) };
    let mut slow = Vec::new();
    for path in files.iter().filter(|p| p.extension().is_some_and(|x| x == "tif")) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let start = Instant::now();
        let store = Store::open_how(path, budget, page(0)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let opened = start.elapsed();
        store.load_frame().unwrap_or_else(|e| panic!("{name}: {e}"));
        let whole = start.elapsed();
        let start = Instant::now();
        let some = rich(path, page(0), budget).unwrap_or_else(|e| panic!("{name}: {e}")).is_some();
        let deep = start.elapsed();
        let mut late = Vec::new();
        for part in [0.1, 0.3, 0.5, 0.7, 0.9] {
            let store = Store::open_how(path, budget, page(0)).unwrap();
            late.push(std::thread::scope(|s| {
                let load = s.spawn(|| (store.load_frame().is_err(), Instant::now()));
                std::thread::sleep((whole - opened).mul_f64(part));
                let at = Instant::now();
                store.status().cancel();
                let (stopped, end) = load.join().unwrap();
                if stopped { end - at } else { Duration::ZERO }
            }));
            if some {
                let stop = AtomicI32::new(0);
                late.push(std::thread::scope(|s| {
                    let load = s.spawn(|| (read(path, Kind::Tiff, page(0), false, budget, &stop).is_err(), Instant::now()));
                    std::thread::sleep(deep.mul_f64(part));
                    let at = Instant::now();
                    stop.store(1, std::sync::atomic::Ordering::SeqCst);
                    let (stopped, end) = load.join().unwrap();
                    if stopped { end - at } else { Duration::ZERO }
                }));
            }
        }
        let worst = late.iter().max().unwrap();
        println!("{name}: {}, open {opened:.1?}, all {whole:.1?}, rich {} {deep:.1?}; a stop heard after {worst:.1?}", store.header().how, if some { "" } else { "(None)" });
        if *worst > Duration::from_millis(100) || opened > Duration::from_millis(150) {
            slow.push(format!("{name}: open {opened:?}, a stop {late:?}"));
        }
    }
    assert!(slow.is_empty(), "{}", slow.join("\n"));
}
