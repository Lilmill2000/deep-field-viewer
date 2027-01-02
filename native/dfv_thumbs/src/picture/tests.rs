//! The limits. (The whole DLL as COM uses it: com_tests.rs.)

use std::sync::Mutex;

use windows::Win32::UI::Shell::SHCreateMemStream;

use super::*;

/// `AT_WORK` is everybody's.
static ALONE: Mutex<()> = Mutex::new(());

pub fn alone() -> std::sync::MutexGuard<'static, ()> {
    ALONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn ppm(w: usize, h: usize) -> Vec<u8> {
    let mut file = format!("P6\n{w} {h}\n255\n").into_bytes();
    file.extend((0..w * h).flat_map(|i| [(i % w * 255 / w) as u8, (i / w * 255 / h) as u8, 90]));
    file
}

fn stream(file: &[u8]) -> IStream {
    unsafe { SHCreateMemStream(Some(file)) }.unwrap()
}

fn about_of(ext: &str, file: &[u8]) -> About {
    About { ext: ext.into(), size: file.len() as u64, away: false }
}

fn code(made: Result<Pixels, Fault>) -> Code {
    made.map(|p| (p.width, p.height)).unwrap_err().code
}

/// No file of ours is left. (Those of other processes are.)
fn nothing_left() {
    let ours = format!("{}-", std::process::id());
    let left: Vec<_> = fs::read_dir(folder()).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with(&ours)).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_picture_within_its_side() {
    let _alone = alone();
    let file = ppm(600, 400);
    for (side, size) in [(256, (256, 171)), (96, (96, 64)), (1, (1, 1)), (1000, (600, 400))] {
        let p = make(&stream(&file), &about_of(".ppm", &file), side, &LIMITS).unwrap();
        assert_eq!((p.width, p.height), size, "{side}");
        assert!(p.rgba.chunks(4).all(|p| p[3] == 255));
    }
    nothing_left();
}

/// Every fixture that is read from memory is the picture that its file is, or is told to be
/// none, and then the file is asked.
#[test]
fn from_memory_as_from_a_file() {
    let _alone = alone();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
    let Ok(files) = fs::read_dir(&dir) else { return eprintln!("no fixtures in {}: skipped", dir.display()) };
    let (mut n, mut asks) = (0, std::collections::BTreeMap::<String, usize>::new());
    for file in files.map(|f| f.unwrap()).filter(|f| f.metadata().unwrap().len() <= IN_MEMORY) {
        let ext = sniff::extension(&file.path());
        if [".rgb", ".json", ".txt", ".py", ""].contains(&&*ext) || ext.len() > 8 {
            continue;
        }
        let of = |path: &Path| from_file(path, &ext, 96, &LIMITS, &AtomicI32::new(0));
        let lent = lend(&ext, fs::read(file.path()).unwrap());
        n += 1;
        match (of(&file.path()), of(lent.path())) {
            (Ok(a), Ok(b)) => assert!((a.width, a.height) == (b.width, b.height) && a.rgba == b.rgba, "{:?}", file.path()),
            (Ok(_), Err(why)) => {
                assert!(asks_the_file(&why), "{:?}: {why:?}", file.path());
                *asks.entry(ext).or_default() += 1;
            }
            (Err(a), Err(b)) => assert_eq!(a.code, b.code, "{:?}", file.path()),
            (Err(a), Ok(_)) => panic!("{:?}: {a:?} as a file only", file.path()),
        }
    }
    println!("{n} files; those that only open as files: {asks:?}");
}

/// What is too large for that is copied, and what only opens as a file as well.
#[test]
fn a_file_of_our_own() {
    let _alone = alone();
    let file = ppm(600, 400);
    // (An eighth of so much memory is less than the file.)
    let little = Limits { memory: 5 << 20, ..LIMITS };
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20" fill="red"/></svg>"#;
    let red = make(&stream(svg), &about_of(".svg", svg), 20, &LIMITS).unwrap();
    assert_eq!((red.width, red.height, &red.rgba[..4]), (20, 10, &[255, 0, 0, 255][..]));
    let (a, b) = (make(&stream(&file), &about_of(".ppm", &file), 96, &little).unwrap(), make(&stream(&file), &about_of(".ppm", &file), 96, &LIMITS).unwrap());
    assert!(a.rgba == b.rgba && (a.width, a.height) == (96, 64));
    assert_eq!(code(make(&stream(&file), &About { size: 700_000, ..about_of(".ppm", &file) }, 96, &little)), Code::Damaged);
    nothing_left();
}

#[test]
fn what_is_refused_unread() {
    let _alone = alone();
    let file = ppm(60, 40);
    let of = |about: About, limits: Limits| code(make(&stream(&file), &about, 96, &limits));
    assert_eq!(of(About { away: true, ..about_of(".ppm", &file) }, LIMITS), Code::NotAvailable);
    for ext in ["", ".", ".a b", r".a\b", "ppm", ".averylongone"] {
        assert_eq!(of(about_of(ext, &file), LIMITS), Code::Unsupported, "{ext}");
    }
    assert_eq!(of(About { size: 0, ..about_of(".ppm", &file) }, LIMITS), Code::TooLarge);
    assert_eq!(of(about_of(".ppm", &file), Limits { file: 100, ..LIMITS }), Code::TooLarge);
    assert_eq!(of(about_of(".ppm", &file), Limits { time: Duration::ZERO, ..LIMITS }), Code::Timeout);
    assert_eq!(of(about_of(".ppm", &file), Limits { pixels: 2399, ..LIMITS }), Code::TooManyPixels);
    assert!(make(&stream(&file), &about_of(".ppm", &file), 96, &Limits { pixels: 2400, ..LIMITS }).is_ok());
    // (Longer than its stream says: a stream of another's may be wrong, or have no end.)
    assert_eq!(of(About { size: 1000, ..about_of(".ppm", &file) }, LIMITS), Code::Damaged);
    // An installer's patch.
    let patch = [&b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"[..], &[0; 5000]].concat();
    assert_eq!(code(make(&stream(&patch), &about_of(".msp", &patch), 96, &LIMITS)), Code::Unsupported);
    nothing_left();
}

/// What doesn't come to an end is left behind, and only so many of those.
#[test]
fn time_is_up() {
    let _alone = alone();
    let soon = || Instant::now() + Duration::from_millis(50);
    // One that listens.
    let listens = |stop: &AtomicI32| {
        while stop.load(Ordering::Acquire) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        Err::<(), _>(fault(Code::Unsupported, "stopped"))
    };
    assert_eq!(with_time(soon(), listens).unwrap_err().code, Code::Unsupported);
    // Those that don't.
    let (let_go, held) = (Arc::new(AtomicI32::new(0)), Instant::now());
    for n in 0..LOST {
        assert_eq!(AT_WORK.load(Ordering::Acquire), n);
        let go = let_go.clone();
        let deaf = move |_: &AtomicI32| {
            while go.load(Ordering::Acquire) == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        };
        assert_eq!(with_time(soon(), deaf).unwrap_err().code, Code::Timeout);
    }
    assert!(held.elapsed() < Duration::from_secs(4), "{:?}", held.elapsed());
    let file = ppm(60, 40);
    let again = || make(&stream(&file), &about_of(".ppm", &file), 96, &LIMITS);
    assert_eq!(code(again()), Code::Busy);
    let_go.store(1, Ordering::Release);
    let until = Instant::now() + Duration::from_secs(20);
    while AT_WORK.load(Ordering::Acquire) > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(again().is_ok());
    nothing_left();
}

#[test]
fn a_fault_of_ours_is_an_error() {
    let _alone = alone();
    let made = with_time(Instant::now() + Duration::from_secs(20), |_| -> Result<(), Fault> { panic!("a test") });
    assert_eq!(made.unwrap_err().code, Code::Crashed);
    assert_eq!(AT_WORK.load(Ordering::Acquire), 0);
}

/// Files that a host left when it was ended, and those of one at work.
#[test]
fn old_files_go() {
    let _alone = alone();
    let folder = std::env::temp_dir().join(format!("dfv-sweep-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let (old, new) = (folder.join("1-1.psd"), folder.join("1-2.psd"));
    for file in [&old, &new] {
        fs::write(file, "x").unwrap();
    }
    File::options().write(true).open(&old).unwrap().set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
    sweep(&folder);
    assert!(!old.exists() && new.exists());
    fs::remove_dir_all(folder).unwrap();
}
