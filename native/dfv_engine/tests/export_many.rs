//! Several pictures in one file (P6-F15): animations and pages through `export::anim`,
//! read back by this viewer's own readers. What Pillow, ffmpeg and libvips make of
//! them: tests_native/test_many_pictures.py.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py` first.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dfv_engine::anim::{self, Frames, Info};
use dfv_engine::export::anim::{export_many, moving, takes, Source};
use dfv_engine::export::pages::{List, Pages};
use dfv_engine::export::{formats, Lost, Refusal, Request, Saved};
use dfv_engine::{Budget, How, Kind, Store};

const ROOMY: Budget = Budget { ram: 8 << 30, workers: 8 };
static GO: AtomicI32 = AtomicI32::new(0);

/// A folder of its own for each test, gone with it.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("dfv-export-many-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures")
}

fn request(key: &str) -> Request {
    Request { lossless: key == "webp", threads: 6, ..Request::new(formats::save(key).unwrap()) }
}

fn film(from: &Path, out: &Path, req: &Request, stop: &AtomicI32) -> Result<Saved, Refusal> {
    let store = Store::open_to_save(from, ROOMY, How::default()).map_err(Refusal::Load)?;
    let mut frames = moving(&store, req.fmt.key, out, ROOMY)?.expect("it moves");
    export_many(Source::Frames(&store, &mut *frames), &|_| Ok(req.clone()), out, stop)
}

struct Film {
    info: Info,
    /// Each frame's time and canvas; what can't be seen is 0.
    frames: Vec<(u32, Vec<u8>)>,
}

fn all(mut from: Box<dyn Frames>) -> Film {
    let mut frames = Vec::new();
    while let Ok(Some(shown)) = from.next(&GO) {
        let mut px = from.canvas().to_vec();
        px.chunks_exact_mut(4).filter(|p| p[3] == 0).for_each(|p| p.fill(0));
        frames.push((shown.ms, px));
    }
    Film { info: from.info().clone(), frames }
}

fn kind(path: &Path) -> Kind {
    match path.extension().and_then(|e| e.to_str()) {
        Some("gif") => Kind::Gif,
        Some("png") => Kind::Png,
        Some("apng") => Kind::Apng,
        Some("jxl") => Kind::JpegXl,
        Some("avif") => Kind::Avif,
        _ => Kind::Webp,
    }
}

fn read(path: &Path) -> Film {
    all(anim::open(path, kind(path), ROOMY).unwrap().unwrap_or_else(|| panic!("{}: one picture", path.display())))
}

fn film_of(from: &Path, out: &Path, key: &str) -> Result<Saved, Refusal> {
    film(from, out, &request(key), &GO)
}

/// Every animation there is, into GIF, WebP and APNG: the same frames, times and plays.
#[test]
fn every_animation_there_and_back() {
    let dir = Dir::new("there");
    let mut names = dir_of("moving_");
    // (Those that don't move, or are too damaged for it, are saved as one picture.)
    names.retain(|n| Store::open(&fixtures().join(n), ROOMY).is_ok_and(|s| s.header().moves));
    names.push("gif_animated_cut.gif".into());
    assert!(names.len() > 60);
    let (mut exact, mut cut) = (0, 0);
    for name in names {
        let from = fixtures().join(&name);
        let source = read(&from);
        if source.frames.is_empty() {
            continue;
        }
        let whole = source.info.frames.is_some_and(|n| n as usize == source.frames.len());
        for key in ["webp", "gif", "png"] {
            let what = format!("{name} to {key}");
            let out = dir.0.join(format!("x.{key}"));
            let saved = film(&from, &out, &request(key), &GO).unwrap_or_else(|e| panic!("{what}: {e:?}"));
            assert_eq!(saved.pictures as usize, source.frames.len(), "{what}");
            cut += saved.lost.contains(&Lost::Frames(saved.pictures)) as u32;
            assert!(whole || saved.lost.contains(&Lost::Frames(saved.pictures)), "{what}: {:?}", saved.lost);
            if source.frames.len() == 1 {
                continue;
            }
            let made = read(&out);
            assert_eq!(made.frames.len(), source.frames.len(), "{what}");
            assert_eq!(made.info.loops, source.info.loops, "{what}");
            let (w, h) = (source.info.width as usize, source.info.height as usize);
            let turned = source.info.turn > 1;
            assert!(turned || (made.info.width as usize, made.info.height as usize) == (w, h), "{what}");
            let mut late = 0i64;
            for (i, ((ms, px), (want_ms, want))) in made.frames.iter().zip(&source.frames).enumerate() {
                if key == "png" && *want_ms > 0xFFFF {
                    // (An APNG has a time as a fraction of two numbers of 16 bits.)
                    assert!(ms <= want_ms && want_ms - ms < 1000, "{what}, frame {i}: {ms} for {want_ms}");
                } else if key != "gif" {
                    // (A WebP has 24 bits for it: 4.6 hours.)
                    assert_eq!(*ms, (*want_ms).min(0xFF_FFFF), "{what}, frame {i}");
                } else if source.frames.iter().all(|(ms, _)| (20..=600_000).contains(ms)) {
                    late += *ms as i64 - *want_ms as i64;
                    assert!(late.abs() <= 5, "{what}, frame {i}: {ms} for {want_ms}, {late} off");
                }
                if turned {
                    continue;
                }
                if key != "gif" || kind(&from) == Kind::Gif {
                    let off = px.chunks_exact(4).zip(want.chunks_exact(4)).position(|(a, b)| a != b);
                    assert_eq!(off, None, "{what}, frame {i}");
                    exact += 1;
                } else {
                    assert!(px.chunks_exact(4).zip(want.chunks_exact(4)).all(|(a, b)| (a[3] == 0) == (b[3] < 128)), "{what}, frame {i}");
                }
            }
        }
    }
    println!("{exact} frames exact, {cut} files cut");
    assert!(exact > 700 && cut > 0);
}

fn dir_of(start: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(fixtures())
        .expect("run make.py first")
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with(start) && [".gif", ".webp", ".png", ".apng", ".jxl", ".avif"].iter().any(|e| n.ends_with(e)))
        .collect();
    names.sort();
    names
}

/// The same bytes on any number of threads and with little memory, also over itself.
#[test]
fn threads_and_memory_make_no_other_file() {
    let dir = Dir::new("threads");
    for (name, key) in [("moving_parts.gif", "webp"), ("moving_mixed.webp", "gif"), ("moving_200.webp", "png"), ("moving_200.webp", "webp")] {
        let from = fixtures().join(name);
        let mut first = None;
        for (threads, ram) in [(1, None), (2, None), (16, None), (16, Some(64 << 20))] {
            let out = dir.0.join(format!("x.{key}"));
            film(&from, &out, &Request { threads, ram, ..request(key) }, &GO).unwrap();
            let made = fs::read(&out).unwrap();
            assert!(*first.get_or_insert_with(|| made.clone()) == made, "{name} to {key}: {threads}, {ram:?}");
        }
    }
    for (name, key) in [("moving_lossless.webp", "webp"), ("moving_parts.png", "png")] {
        let itself = dir.0.join(format!("itself.{key}"));
        fs::copy(fixtures().join(name), &itself).unwrap();
        let before = read(&itself);
        film(&itself, &itself, &request(key), &GO).unwrap();
        assert!(read(&itself).frames == before.frames, "{name}");
    }
    // One whose still picture is none of its frames stays as it is.
    for name in ["moving_default.png", "moving_still.avif"] {
        let still = dir.0.join(name);
        fs::copy(fixtures().join(name), &still).unwrap();
        let store = Store::open_to_save(&still, ROOMY, How::default()).unwrap();
        for key in ["gif", "webp", "png"] {
            assert!(store.header().moves && matches!(moving(&store, key, &still, ROOMY), Err(Refusal::Words(_))), "{name} to {key}");
            assert!(moving(&store, key, &dir.0.join("other"), ROOMY).unwrap().is_some(), "{name} to {key}");
        }
    }
    // One that is damaged stays as it is.
    let broken = dir.0.join("broken.gif");
    fs::copy(fixtures().join("gif_animated_cut.gif"), &broken).unwrap();
    let before = fs::read(&broken).unwrap();
    assert!(matches!(film(&broken, &broken, &request("gif"), &GO), Err(Refusal::Load(_))));
    assert!(fs::read(&broken).unwrap() == before);
}

/// A still picture and a film in one file: what is saved lacks one of the two, and says
/// so; of all others nothing is said.
#[test]
fn what_is_beside_is_told() {
    use dfv_engine::export::{loses, save};
    use dfv_engine::store::Beside;
    let dir = Dir::new("beside");
    let told = |lost: &[Lost]| Vec::from_iter(lost.iter().copied().filter(|l| matches!(l, Lost::Still | Lost::Film)));
    let (mut films, mut stills) = (0, 0);
    for name in dir_of("") {
        let from = fixtures().join(&name);
        let Ok(store) = Store::open(&from, ROOMY) else { continue };
        let h = store.header();
        let film = h.moves && ["moving_default.png", "moving_still.avif"].contains(&&*name);
        let still = !h.moves && ["moving_1.apng", "moving_beside.avif"].contains(&&*name);
        // (Some PNGs tell of frames and have none.)
        assert_eq!(h.apart, if film { Some(Beside::Still) } else { still.then_some(Beside::Film) }, "{name}");
        (films, stills) = (films + film as u32, stills + still as u32);
        for key in ["gif", "webp", "png", "jpeg", "avif"] {
            let fmt = formats::save(key).unwrap();
            let want = if film && takes(key) { vec![Lost::Still] } else if still { vec![Lost::Film] } else { vec![] };
            assert_eq!(told(&loses(h, fmt, false)), want, "{name} to {key}");
            if name.starts_with("moving_") && h.width < 200 && (h.kind != Kind::JpegXl || key == "webp") {
                let out = dir.0.join(format!("x.{key}"));
                let saved = match h.moves && takes(key) {
                    true => film_of(&from, &out, key),
                    false => save(&std::sync::Arc::new(Store::open(&from, ROOMY).unwrap()), &request(key), &out, &GO),
                };
                let Ok(saved) = saved else { continue };
                assert_eq!(told(&saved.lost), want, "{name} to {key}");
            }
        }
    }
    assert_eq!((films, stills), (2, 2));
    // An AVIF sequence of one frame, which is what is opened and saved, and a still picture.
    let mut one = fs::read(fixtures().join("moving_still.avif")).unwrap();
    let count = one.windows(4).position(|w| w == b"stsz").unwrap() + 12;
    one[count..count + 4].copy_from_slice(&1u32.to_be_bytes());
    // Neither is lost for good.
    let beside = fs::read(fixtures().join("moving_beside.avif")).unwrap();
    for (before, lost, why) in [
        (beside, Lost::Film, "The file holds an animation beside this picture, and it would be lost."),
        (one, Lost::Still, "The file holds a still picture beside its animation, and it would be lost."),
    ] {
        let itself = dir.0.join("itself.avif");
        fs::write(&itself, &before).unwrap();
        for key in ["avif", "webp", "jpeg"] {
            let open = || std::sync::Arc::new(Store::open_to_save(&itself, ROOMY, How::default()).unwrap());
            let store = open();
            assert!(!store.header().moves);
            assert_eq!(told(&loses(store.header(), formats::save(key).unwrap(), false)), [lost]);
            assert_eq!(told(&save(&store, &request(key), &dir.0.join("other"), &GO).unwrap().lost), [lost]);
            let Err(Refusal::Words(e)) = save(&open(), &request(key), &itself, &GO) else { panic!("it was saved over") };
            assert!(e.reason.starts_with(why), "{}", e.reason);
            assert!(fs::read(&itself).unwrap() == before);
        }
    }
}

/// Pages of noise: `(w, h)` of the first, each other's a little more.
fn paged(dir: &Dir, pages: u32, w: u32, h: u32) -> PathBuf {
    let files: Vec<Pages> = (0..pages)
        .map(|n| {
            let (w, h) = (w + n, h + n % 7);
            let mut x = n as u64 * 77 + 1;
            let mut px = format!("P6 {w} {h} 255\n").into_bytes();
            px.extend((0..w * h * 3).map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (x >> 56) as u8
            }));
            let path = dir.0.join(format!("page{n:03}.ppm"));
            fs::write(&path, px).unwrap();
            Pages { path, how: How::default(), one: false }
        })
        .collect();
    let out = dir.0.join("made.tif");
    let saved = book(&files, &out, &request("tiff"), &GO, &|_| ()).unwrap();
    assert_eq!(saved.pictures, pages);
    for f in files {
        fs::remove_file(f.path).unwrap();
    }
    out
}

fn book(files: &[Pages], out: &Path, req: &Request, stop: &AtomicI32, written: &(dyn Fn(usize) + Sync)) -> Result<Saved, Refusal> {
    let list = List { files, budget: ROOMY, written: &|i, _, _| written(i), refused: &|_, _| () };
    export_many(Source::Pages(list), &|_| Ok(req.clone()), out, stop)
}

fn of(path: &Path) -> [Pages; 1] {
    [Pages { path: path.into(), how: How::default(), one: false }]
}

fn page(path: &Path, page: u32) -> Vec<u8> {
    let store = Store::open_how(path, ROOMY, How { page, ..How::default() }).unwrap();
    store.load_frame().unwrap().0.into_vec()
}

/// An ordinary TIFF until it is too long for one; then a BigTIFF, whole all the same.
#[test]
fn a_long_tiff_is_a_bigtiff() {
    let dir = Dir::new("long");
    let from = paged(&dir, 24, 90, 40);
    let size = fs::metadata(&from).unwrap().len();
    assert_eq!(fs::read(&from).unwrap()[2], 42);
    for (limit, big, most) in [(size + 100, false, 24), (size - 100, true, 48), (size / 3, true, 30)] {
        let out = dir.0.join("out.tif");
        let begun = AtomicUsize::new(0);
        let req = Request { bigtiff_from: limit, ..request("tiff") };
        let saved = book(&of(&from), &out, &req, &GO, &|_| _ = begun.fetch_add(1, Ordering::Relaxed)).unwrap();
        assert_eq!((saved.pictures, saved.bytes), (24, fs::metadata(&out).unwrap().len()));
        assert_eq!(fs::read(&out).unwrap()[2], if big { 43 } else { 42 }, "{limit}");
        // (It is known early when it will be far too long.)
        assert!(begun.into_inner() <= most, "{limit}");
        let store = Store::open(&out, ROOMY).unwrap();
        assert_eq!(store.count_pages(Duration::MAX).pages, 24);
        for n in [0, 1, 11, 23] {
            assert!(page(&out, n) == page(&from, n), "{limit}, page {n}");
        }
    }
    dir.has(&["made.tif", "out.tif"]);
}

impl Dir {
    fn has(&self, names: &[&str]) {
        assert_eq!(self.names(), names);
    }
}

/// A stop, a page that can't be read, and a file that is there: nothing half written
/// is left, and the old file is as it was.
#[test]
fn nothing_is_left_of_what_ends_early() {
    let dir = Dir::new("early");
    let from = paged(&dir, 12, 200, 100);
    for key in ["tiff", "pdf"] {
        for old in [false, true] {
            let out = dir.0.join(format!("out.{key}"));
            if old {
                fs::write(&out, "old").unwrap();
            }
            for at in [1, 7] {
                let (stop, seen) = (AtomicI32::new(0), AtomicI32::new(0));
                let r = book(&of(&from), &out, &request(key), &stop, &|_| {
                    if seen.fetch_add(1, Ordering::Relaxed) + 1 == at {
                        stop.store(1, Ordering::Release);
                    }
                });
                assert!(matches!(r, Err(Refusal::Cancelled)), "{key}: {r:?}");
            }
            // A second file that is none.
            let bad = dir.0.join("bad.tif");
            fs::write(&bad, b"II*\0nothing here").unwrap();
            let [first] = of(&from);
            let r = book(&[first, Pages { path: bad.clone(), how: How::default(), one: false }], &out, &request(key), &GO, &|_| ());
            assert!(matches!(r, Err(Refusal::Load(_))), "{key}: {r:?}");
            fs::remove_file(&bad).unwrap();
            if old {
                assert_eq!(fs::read(&out).unwrap(), b"old");
                fs::remove_file(&out).unwrap();
            }
            dir.has(&["made.tif"]);
        }
    }
    // One page alone, of a file that keeps the others.
    let out = dir.0.join("one.tif");
    let [mut only] = of(&from);
    (only.one, only.how.page) = (true, 5);
    assert_eq!(book(&[only.clone()], &out, &request("tiff"), &GO, &|_| ()).unwrap().pictures, 1);
    assert!(page(&out, 0) == page(&from, 5));
    let before = fs::read(&from).unwrap();
    assert!(matches!(book(&[only], &from, &request("tiff"), &GO, &|_| ()), Err(Refusal::Words(_))));
    assert!(fs::read(&from).unwrap() == before);
}

/// Pages over their own file, which is read where it lies when it isn't packed.
#[test]
fn plain_pages_over_themselves() {
    let dir = Dir::new("itself");
    let (w, h, pages) = (30u32, 20u32, 3u32);
    // Directory after directory, each with its pixels before it.
    let mut file = b"II*\0\0\0\0\0".to_vec();
    let mut link = 4;
    for n in 0..pages {
        let at = file.len() as u32;
        file.extend((0..w * h * 3).map(|i| (i * 7 + n) as u8));
        let bits = file.len() as u32;
        file.extend([8, 0, 8, 0, 8, 0]);
        let directory = file.len() as u32;
        file[link..link + 4].copy_from_slice(&directory.to_le_bytes());
        let entries = [(256u16, 4u16, 1u32, w), (257, 4, 1, h), (258, 3, 3, bits), (259, 3, 1, 1), (262, 3, 1, 2), (273, 4, 1, at), (277, 3, 1, 3), (278, 4, 1, h), (279, 4, 1, w * h * 3)];
        file.extend((entries.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in entries {
            file.extend([&tag.to_le_bytes()[..], &kind.to_le_bytes(), &count.to_le_bytes(), &value.to_le_bytes()].concat());
        }
        link = file.len();
        file.extend([0; 4]);
    }
    let path = dir.0.join("itself.tif");
    fs::write(&path, file).unwrap();
    let was: Vec<_> = (0..pages).map(|n| page(&path, n)).collect();
    let saved = book(&of(&path), &path, &request("tiff"), &GO, &|_| ()).unwrap();
    assert_eq!(saved.pictures, pages);
    assert!((0..pages).all(|n| page(&path, n) == was[n as usize]));
    dir.has(&["itself.tif"]);
}

/// Two pages of which the second is small: a TIFF written here says that it is a page.
#[test]
fn a_small_second_page_stays_one() {
    let dir = Dir::new("small");
    let files: Vec<Pages> = [(400u32, 300u32), (40, 30)]
        .iter()
        .map(|(w, h)| {
            let path = dir.0.join(format!("{w}.ppm"));
            fs::write(&path, [format!("P6 {w} {h} 255\n").as_bytes(), &vec![90; (w * h * 3) as usize]].concat()).unwrap();
            Pages { path, how: How::default(), one: false }
        })
        .collect();
    let out = dir.0.join("two.tif");
    book(&files, &out, &request("tiff"), &GO, &|_| ()).unwrap();
    assert_eq!(Store::open(&out, ROOMY).unwrap().count_pages(Duration::MAX).pages, 2);
}

/// A stop while an animation is written: how long it takes, and nothing is left.
#[test]
fn a_stop_is_quick() {
    let dir = Dir::new("stop");
    let from = fixtures().join("moving_big.webp");
    for key in ["gif", "webp", "png"] {
        let out = dir.0.join(format!("out.{key}"));
        let mut slowest = Duration::ZERO;
        for wait in [0, 5, 20, 60] {
            let stop = AtomicI32::new(0);
            let mut asked = None;
            let r = std::thread::scope(|s| {
                let work = s.spawn(|| (film(&from, &out, &Request { lossless: false, ..request(key) }, &stop), Instant::now()));
                std::thread::sleep(Duration::from_millis(wait));
                asked = Some(Instant::now());
                stop.store(1, Ordering::Release);
                work.join().unwrap()
            });
            match r {
                (Err(Refusal::Cancelled), at) => slowest = slowest.max(at - asked.unwrap()),
                (Ok(_), _) => fs::remove_file(&out).unwrap(),
                (r, _) => panic!("{key}: {r:?}"),
            }
            dir.has(&[]);
        }
        println!("{key}: stopped within {slowest:.1?}");
        assert!(slowest < Duration::from_millis(1000), "{key}: {slowest:?}");
    }
}
