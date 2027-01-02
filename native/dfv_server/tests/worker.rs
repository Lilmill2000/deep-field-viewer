//! Pictures made in the server's own workers, with all that holds them in: the same bytes
//! as without (ENGINE_DESIGN 10). A system call that isn't on the list ends the worker here
//! (`DFV_SERVER_STRICT`), so that gaps in the list are seen.
#![cfg(target_os = "linux")]

use std::fs::{self, File};
use std::io::Read;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use dfv_engine::{Budget, How, Store};
use dfv_jobs::needs;
use dfv_jobs::options::{parse, Ask, Route};
use dfv_jobs::service::{self, Code, Fault, Grant, Limits, Made};
use dfv_server::config::Config;
use dfv_server::sandbox::Held;
use dfv_server::worker::{self, Worker, PROGRAM};

#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const MB: u64 = 1 << 20;
const LIMITS: Limits = Limits { pixels: 1_000_000_000, out_pixels: 100_000_000 };

fn config(name: &str) -> Config {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: every test comes by here before it does anything else, and they wait.
        unsafe { std::env::set_var("DFV_SERVER_STRICT", "1") };
        PROGRAM.set(env!("CARGO_BIN_EXE_dfv-server").into()).unwrap();
    });
    // (Not in memory, as /tmp is on some systems.)
    let work = Path::new("/var/tmp").join(format!("dfv-worker-{}-{name}", std::process::id()));
    fs::create_dir_all(&work).unwrap();
    Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        socket: None,
        token: None,
        no_token: false,
        max_body: 256 * MB,
        max_pixels: LIMITS.pixels,
        max_out_pixels: LIMITS.out_pixels,
        timeout: Duration::from_secs(60),
        convert_timeout: Duration::from_secs(300),
        queue_timeout: Duration::from_secs(50),
        spool: 2048 * MB,
        memory: 4096 * MB,
        jobs: 4,
        queue: 64,
        connections: 128,
        scratch: 4096 * MB,
        spare: 1,
        work,
        allow_weaker_sandbox: false,
    }
}

fn start(c: &Config) -> Worker {
    let one = worker::start(c).unwrap();
    // (A machine without Landlock can't say anything about it: then this is to fail.)
    assert_eq!(one.held(), &Held::Full);
    one
}

type Got = Result<(Made, Vec<u8>), Fault>;

/// What the gate would give: all that is free, and as many threads as were asked for.
fn free(threads: usize) -> Grant {
    Grant { memory: 2048 * MB, threads, beside: true }
}

/// In a worker. `grant`: in place of `free`.
fn inside(c: &Config, picture: &Path, ask: &Ask, grant: Option<Grant>) -> Got {
    let (here, _there) = UnixStream::pair().unwrap();
    let until = Instant::now() + Duration::from_secs(300);
    let mut one = start(c);
    one.others = 3;
    // (A link is made of it, which the fixtures may be too far away for.)
    static N: AtomicUsize = AtomicUsize::new(0);
    let spooled = c.work.join(format!("spooled-{}", N.fetch_add(1, Ordering::Relaxed)));
    fs::copy(picture, &spooled).unwrap();
    one.folder().put(&spooled, picture.extension().and_then(|e| e.to_str())).unwrap();
    fs::remove_file(&spooled).unwrap();
    let needs = one.look(&ask.to_line(), until, here.as_fd())?;
    let grant = grant.unwrap_or(free(needs.threads));
    let (made, mut file) = one.go(grant, until, here.as_fd())?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    Ok((made, bytes))
}

/// In this process.
fn outside(c: &Config, picture: &Path, ask: &Ask, grant: Option<Grant>) -> Got {
    static N: AtomicUsize = AtomicUsize::new(0);
    let out = c.work.join(format!("outside-{}", N.fetch_add(1, Ordering::Relaxed)));
    // (As a worker does it: how far a JPEG is read smaller goes by the threads.)
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let workers = needs::at_least(needs::cpus(cores, 4));
    let looked = service::look(picture, ask, &LIMITS, Budget { ram: c.memory, workers })?;
    let needs = looked.needs(cores, 3);
    let grant = grant.unwrap_or(free(needs.threads));
    let made = service::make(looked, &out, grant, &AtomicI32::new(0));
    let bytes = fs::read(&out);
    let _ = fs::remove_file(&out);
    Ok((made?, bytes.unwrap()))
}

/// What is wrong with `inside`, if it isn't as `outside`.
fn differs(inside: &Got, outside: &Got) -> Option<String> {
    match (inside, outside) {
        (Ok(a), Ok(b)) if a.0.width == b.0.width && a.0.height == b.0.height && a.0.mime == b.0.mime && a.0.note == b.0.note && a.1 == b.1 => None,
        (Err(a), Err(b)) if a.code == b.code => None,
        (a, b) => {
            let words = |got: &Got| match got {
                Ok((made, bytes)) => format!("{} x {} {} of {} bytes ({:?})", made.width, made.height, made.mime, bytes.len(), made.note),
                Err(f) => format!("{:?}: {}", f.code, f.message),
            };
            Some(format!("inside {}; outside {}", words(a), words(b)))
        }
    }
}

fn fixtures() -> PathBuf {
    std::env::var_os("DFV_FIXTURES").map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures"), PathBuf::from)
}

/// What lies beside the fixtures and is none: what they are to look like, and their parts.
const NONE: [&str; 11] = ["json", "rgb", "rgb8", "rgb16", "bin", "rich", "icc", "full", "raw", "lzw", "in"];

fn pictures(folder: &Path, all: &mut Vec<PathBuf>) {
    for one in fs::read_dir(folder).expect("the fixtures: dfv_engine/tests/fixtures/make.py") {
        let path = one.unwrap().path();
        if path.is_dir() {
            pictures(&path, all);
        } else if !NONE.iter().any(|none| path.extension().is_some_and(|ext| ext == *none)) {
            all.push(path);
        }
    }
}

/// On four threads.
fn each(all: &[(PathBuf, Ask, Option<Grant>)], c: &Config) -> Vec<Code> {
    let (next, wrong, codes) = (AtomicUsize::new(0), Mutex::new(Vec::new()), Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some((path, ask, grant)) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let (a, b) = (inside(c, path, ask, *grant), outside(c, path, ask, *grant));
                    if let Some(words) = differs(&a, &b) {
                        wrong.lock().unwrap().push(format!("{} {}: {words}", path.display(), ask.to_line()));
                    }
                    codes.lock().unwrap().extend(a.err().map(|f| f.code));
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{} of {}:\n{}", wrong.len(), all.len(), wrong.join("\n"));
    codes.into_inner().unwrap()
}

fn clean(c: &Config) {
    assert!(fs::read_dir(&c.work).unwrap().all(|one| one.unwrap().file_name().to_str().unwrap().starts_with("own")), "something is left");
    fs::remove_dir_all(&c.work).unwrap();
}

#[test]
fn every_fixture_inside_as_outside() {
    let c = config("all");
    let mut files = Vec::new();
    pictures(&fixtures(), &mut files);
    files.sort();
    let asks = [(Route::Thumbnail, "width=256&height=256"), (Route::Convert, "format=png"), (Route::Info, "")].map(|(route, query)| parse(route, query).unwrap());
    let all: Vec<_> = files.iter().flat_map(|path| asks.iter().map(|ask| (path.clone(), ask.clone(), None))).collect();
    let codes = each(&all, &c);
    println!("{} files, {} tries, {} of them refused: {:?}", files.len(), all.len(), codes.len(), counted(&codes));
    assert!(files.len() > 1000 && codes.len() < all.len() / 5);
    clean(&c);
}

fn counted(codes: &[Code]) -> Vec<(&'static str, usize)> {
    Code::ALL.iter().map(|code| (code.name(), codes.iter().filter(|c| *c == code).count())).filter(|(_, n)| *n > 0).collect()
}

/// A picture of 24 megapixels, made of a small one.
fn large(c: &Config, format: &str) -> PathBuf {
    let ask = parse(Route::Convert, &format!("width=6000&height=4000&fit=stretch&enlarge=true&format={format}")).unwrap();
    let (_, bytes) = outside(c, &fixtures().join(SMALL), &ask, None).unwrap();
    let path = c.work.join(format!("own.{format}"));
    fs::write(&path, bytes).unwrap();
    path
}

const SMALL: &str = "jpeg_420.jpg";

/// Each encoder, and the readers on several threads.
#[test]
fn every_format_written_inside_as_outside() {
    let c = config("formats");
    let picture = large(&c, "jpeg");
    let mut all = Vec::new();
    for format in dfv_engine::kinds::KINDS.iter().flat_map(|kind| kind.saves) {
        for (more, threads) in [("width=300", 1), ("width=1500", 4)] {
            if let Ok(ask) = parse(Route::Convert, &format!("format={format}&{more}")) {
                all.push((picture.clone(), ask, Some(Grant { memory: 2000 * MB, threads, beside: false })));
            }
        }
    }
    assert!(all.len() > 20);
    let codes = each(&all, &c);
    println!("{} tries, refused: {:?}", all.len(), counted(&codes));
    clean(&c);
}

/// With so little memory that the picture has to go through the disk.
#[test]
fn scratch_files_inside() {
    let c = config("scratch");
    let mut all = Vec::new();
    for format in ["jpeg", "png", "tiff", "webp"] {
        let picture = large(&c, format);
        for memory in [60 * MB, 90 * MB, 120 * MB] {
            let on_disk = Store::open_to_save(&picture, Budget { ram: memory, workers: 1 }, How::default()).is_ok_and(|store| store.on_disk());
            println!("{format} in {} MB: through the disk: {on_disk}", memory / MB);
            if on_disk {
                for query in ["format=png", "format=jpeg&width=2000"] {
                    all.push((picture.clone(), parse(Route::Convert, query).unwrap(), Some(Grant { memory, threads: 1, beside: false })));
                }
            }
        }
    }
    assert!(all.len() > 4, "nothing went through the disk");
    let codes = each(&all, &c);
    println!("{} tries, refused: {:?}", all.len(), counted(&codes));
    assert!(codes.len() < all.len() / 2);
    clean(&c);
}

/// A drawing's letters come from the fonts of the system, which are looked for inside.
#[test]
fn fonts_inside() {
    let c = config("fonts");
    let picture = c.work.join("own.svg");
    let text = |words: &str| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="100"><text x="9" y="60" font-size="40" font-family="sans-serif">{words}</text></svg>"#);
    let ask = parse(Route::Convert, "format=png").unwrap();
    let drawn = |words| {
        fs::write(&picture, text(words)).unwrap();
        let (a, b) = (inside(&c, &picture, &ask, None), outside(&c, &picture, &ask, None));
        assert_eq!(differs(&a, &b), None);
        a.unwrap().1
    };
    if drawn("Hello") == drawn("") {
        println!("no fonts on this machine: nothing was tried");
    }
    clean(&c);
}

#[test]
fn lists_and_what_a_picture_is() {
    let c = config("lists");
    let until = || Instant::now() + Duration::from_secs(20);
    assert_eq!(start(&c).formats(until()).unwrap(), dfv_jobs::list::for_programs());
    let ask = parse(Route::Info, "").unwrap();
    let (made, json) = inside(&c, &fixtures().join(SMALL), &ask, None).unwrap();
    assert_eq!(made.mime, "application/json");
    assert_eq!(String::from_utf8(json).unwrap(), service::info(&fixtures().join(SMALL), None).unwrap());
    clean(&c);
}

/// The second try of one that there was no memory for, in a new worker, of the same file.
#[test]
fn too_little_then_enough() {
    let c = config("again");
    let picture = large(&c, "png");
    let ask = parse(Route::Convert, "format=jpeg").unwrap();
    let first = inside(&c, &picture, &ask, Some(Grant { memory: MB, threads: 1, beside: true }));
    assert_eq!(first.unwrap_err().code, Code::NoMemory);
    inside(&c, &picture, &ask, None).unwrap();
    clean(&c);
}

/// A worker that is killed while it writes leaves nothing behind.
#[test]
fn given_up_while_it_is_made() {
    let c = config("up");
    let picture = large(&c, "png");
    let ask = parse(Route::Convert, "format=avif").unwrap();
    for after in [1, 20, 60, 150] {
        let (here, _there) = UnixStream::pair().unwrap();
        let mut one = start(&c);
        one.folder().put(&picture, Some("png")).unwrap();
        let needs = one.look(&ask.to_line(), Instant::now() + Duration::from_secs(20), here.as_fd()).unwrap();
        let until = Instant::now() + Duration::from_millis(after);
        let f = one.go(Grant { memory: needs.share.sees, threads: 4, beside: false }, until, here.as_fd()).unwrap_err();
        assert_eq!(f.code, Code::Timeout);
        println!("given up after {after} ms: gone {} ms later", until.elapsed().as_millis());
        assert_eq!(fs::read_dir(&c.work).unwrap().count(), 1);
    }
    assert!(File::open(&picture).is_ok());
    clean(&c);
}
