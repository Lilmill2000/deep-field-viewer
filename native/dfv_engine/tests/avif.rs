//! AVIF (PHASE5_DESIGN 4.3, P5-3) through `Store`, on make.py's `avif_*`
//! files:
//!
//! - every one against what Python made of it: within 2 levels, exact where
//!   no colour is made from others (grey, lossless, YCgCo); three files show
//!   more than Python on purpose (GATE1 1.4 item 33), each with its own check;
//! - the same pixels on any number of threads and with the CPU's newer
//!   instructions held back;
//! - damaged copies: opened or refused, never a crash or a hang;
//! - several pictures at once, a load cancelled, and one over the memory.
//!
//! The rows told of while a picture loads are checked in `src/avif/mod.rs`,
//! the pixels' arithmetic in `src/avif/yuv.rs`, and what stays behind after
//! many pictures in `avif_many.rs`.

mod common;
#[path = "common/tries.rs"]
mod tries;

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::fixture::{self, load, Want, PLENTY};
use common::sha256;
use dfv_engine::{Budget, ErrorKind, Kind, Store};

/// Further from Python than 2 levels, of another size, or in colours that Python
/// doesn't know of (P6-F23: those are in named_colours.rs), on purpose.
const OTHERWISE: [&str; 8] = [
    "avif_clap.avif", "avif_grain_420.avif", "avif_alpha_prem.avif", "avif_pq.avif", "avif_hlg.avif", "avif_p3.avif",
    "avif_2020.avif", "avif_derived.avif",
];

fn pixels(name: &str, budget: Budget) -> Vec<u8> {
    load(&fixture::dir().join(name), budget).unwrap_or_else(|e| panic!("{name}: {e}")).1
}

#[test]
fn every_avif_fixture_is_as_python_shows_it() {
    let list: Vec<_> = fixture::named(&["avif_"]).into_iter().filter(|(n, _)| !OTHERWISE.contains(&n.as_str())).collect();
    assert!(list.len() >= 46, "only {} fixtures", list.len());
    fixture::check_all(&list, Kind::Avif, |name| {
        let exact = ["avif_lossless", "avif_grey", "avif_ycgco"].iter().any(|p| name.starts_with(p));
        Want::Python { tolerance: if exact { 0 } else { 2 } }
    });
}

#[test]
fn a_crop_is_shown() {
    // avif_clap.avif is avif_420.avif with the crop and a quarter turn anticlockwise.
    let whole = pixels("avif_420.avif", PLENTY);
    let (store, got, _) = load(&fixture::dir().join("avif_clap.avif"), PLENTY).unwrap();
    let (w, h) = (store.header().width as usize, store.header().height as usize);
    assert_eq!((w, h), (80, 101));
    for y in 0..h {
        for x in 0..w {
            let from = ((32 + x) * 203 + 52 + 100 - y) * 3;
            assert_eq!(got[(y * w + x) * 3..][..3], whole[from..from + 3], "({x}, {y})");
        }
    }
    // One that starts between two pixels is left out.
    assert!(pixels("avif_clap_half.avif", PLENTY) == whole);
}

#[test]
fn grain_and_multiplied_colours_are_near_pythons() {
    // libyuv rounds the grain's colours up to 4.5 levels off, and Python
    // divides multiplied colours in 8 bits; what is over 2 levels is little.
    for (name, most, share) in [("avif_grain_420.avif", 5, 0.001), ("avif_alpha_prem.avif", 3, 0.01)] {
        let got = pixels(name, PLENTY);
        let want = fs::read(fixture::dir().join(format!("{name}.rgb"))).unwrap();
        assert_eq!(got.len(), want.len(), "{name}");
        let off: Vec<u8> = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).collect();
        assert!(off.iter().all(|&d| d <= most), "{name}: {:?}", off.iter().max());
        let over = off.iter().filter(|&&d| d > 2).count() as f64 / off.len() as f64;
        assert!(over <= share, "{name}: {over}");
    }
}

fn every_name() -> Vec<String> {
    fixture::named(&["avif_"]).into_iter().map(|(n, _)| n).collect()
}

#[test]
fn the_same_on_any_number_of_threads() {
    for name in every_name() {
        let one = pixels(&name, Budget { workers: 1, ..PLENTY });
        for workers in [2, 3, 32] {
            assert!(pixels(&name, Budget { workers, ..PLENTY }) == one, "{name}, {workers} workers");
        }
    }
}

const CHILD: &str = "DFV_TEST_AVIF_CHILD";

fn every_digest() -> String {
    every_name().iter().map(|n| format!("{n} {}\n", sha256(&pixels(n, PLENTY)))).collect()
}

/// Run only as the child of `the_same_on_an_older_cpu`: the digests go into the file it is told.
#[test]
fn older_cpu_child() {
    if let Some(to) = std::env::var_os(CHILD) {
        let _ = Budget::now(); // applies DFV_SIM_CPU
        fs::write(to, format!("level {}\n{}", dfv_core::api::cpu_level(), every_digest())).unwrap();
    }
}

#[test]
fn the_same_on_an_older_cpu() {
    let want = every_digest();
    for (cpu, level) in [("sse41", 2), ("sse2", 1)] {
        let level = level.min(dfv_core::api::cpu_level());      // (Arm knows one level only.)
        let to = std::env::temp_dir().join(format!("dfv-avif-{}-{cpu}.txt", std::process::id()));
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "older_cpu_child", "--test-threads=1"])
            .env(CHILD, &to)
            .env("DFV_SIM_CPU", cpu)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "{cpu}: {status}");
        let got = fs::read_to_string(&to).unwrap();
        let _ = fs::remove_file(&to);
        assert_eq!(got, format!("level {level}\n{want}"), "DFV_SIM_CPU={cpu}");
    }
}

/// `work` on a thread of its own, which must end within `seconds` (`tries::over`).
fn in_time(seconds: u64, what: &str, work: impl FnOnce() + Send + 'static) {
    let (done, wait) = mpsc::channel();
    let t = std::thread::spawn(move || {
        work();
        let _ = done.send(());
    });
    let began = Instant::now();
    while wait.recv_timeout(Duration::from_millis(200)) == Err(mpsc::RecvTimeoutError::Timeout) {
        assert!(!tries::over(began, Duration::from_secs(seconds)), "{what}: still running after {:?}, {seconds} s it has on a quiet PC", began.elapsed());
    }
    t.join().unwrap_or_else(|e| std::panic::resume_unwind(e));
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv-avif-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn damaged_copies_are_opened_or_refused() {
    let names = every_name();
    in_time(300, "400 damaged files", move || {
        let mut seed = 20_261_221u64;
        let mut random = |below: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % below
        };
        let (mut opened, mut refused) = (0, 0);
        for n in 0..400 {
            let name = &names[n % names.len()];
            let mut data = fs::read(fixture::dir().join(name)).unwrap();
            let len = data.len();
            // The coded pictures come last; the boxes are the first few hundred bytes.
            let boxes = 700.min(len);
            match n / names.len() % 4 {
                0 => data.truncate(1 + random(len - 1)),
                1 => (0..1 + random(4)).for_each(|_| data[random(boxes)] = random(256) as u8),
                2 => (0..1 + random(20)).for_each(|_| data[random(len)] ^= 1 << random(8)),
                _ => {
                    let from = random(len);
                    let to = len.min(from + 1 + random(200));
                    data[from..to].fill(random(256) as u8);
                }
            }
            let path = scratch("damaged.avif");
            fs::write(&path, &data).unwrap();
            // (Named .avif, so that a file whose first bytes are spoilt still comes here.)
            match load(&path, Budget { ram: 1 << 30, workers: 1 + n % 4 }) {
                Ok((store, px, _)) => {
                    let h = store.header();
                    assert_eq!(px.len(), h.width as usize * h.height as usize * 3, "copy {n} of {name}");
                    opened += 1;
                }
                Err(e) => {
                    if e.reason.contains("AVIF") {
                        assert!(e.final_, "copy {n} of {name}: {e:?}");
                    }
                    refused += 1;
                }
            }
        }
        println!("{opened} opened, {refused} refused");
        assert!(opened >= 40 && refused >= 100, "{opened} opened, {refused} refused");
    });
}

/// The bytes of the box `kind` whose body is `body`.
fn boxed(kind: &[u8], body: &[u8]) -> Vec<u8> {
    [&(8 + body.len() as u32).to_be_bytes(), kind, body].concat()
}

/// Boxes `b`, each of them but those that hold others with the body that `of` makes of it.
fn remade(b: &[u8], of: &dyn Fn(&[u8]) -> Option<Vec<u8>>) -> Vec<u8> {
    let (mut out, mut at) = (Vec::new(), 0);
    while at < b.len() {
        let len = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
        let (kind, body) = (&b[at + 4..at + 8], &b[at + 8..at + len]);
        let body = match kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" => remade(body, of),
            _ => of(kind).unwrap_or_else(|| body.to_vec()),
        };
        out.extend(boxed(kind, &body));
        at += len;
    }
    out
}

/// A track may name the same bytes over and over, and a file may hold many tracks: whether
/// the still picture is one of the frames is asked with no more work than the file is long.
#[test]
fn frames_over_the_same_bytes_do_not_hold_up_the_open() {
    let words = |n: &[u32]| n.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>();
    let place = |d: &[u8], kind: &[u8]| d.windows(4).position(|w| w == kind).unwrap();
    // The file with another `moov` behind it, and `tail` behind that; the old one is skipped.
    let with = |d: &[u8], brand: &[u8], moov: Vec<u8>, tail: &[u8]| {
        let mut new = [d, &boxed(b"moov", &moov), &boxed(b"mdat", tail)].concat();
        let old = place(d, b"moov");
        new[old..old + 4].copy_from_slice(b"free");
        new[8..12].copy_from_slice(brand);
        new
    };
    let inside = |d: &[u8]| {
        let at = place(d, b"moov");
        d[at + 4..at - 4 + u32::from_be_bytes(d[at - 4..at].try_into().unwrap()) as usize].to_vec()
    };
    let mut files = Vec::new();

    // A long still picture, and 700,000 frames that are all the same other one: its last byte is another.
    let mut d = fs::read(fixture::dir().join("moving_beside.avif")).unwrap();
    let (stsz, stco) = (place(&d, b"stsz") + 16, place(&d, b"stco") + 12);
    let still = [&d[stco..stco + 4], &d[stsz..stsz + 4]].concat();
    let [from, len] = [0, 4].map(|k| u32::from_be_bytes(still[k..k + 4].try_into().unwrap()) as usize);
    let (n, long) = (700_000, 2_000_000);
    let mut data = d[from..from + len].to_vec();
    data.resize(long, 0);
    let mut other = data.clone();
    other[long - 1] = 1;
    // (All but the places is as long as it will be.)
    let tables = |at: u32| {
        remade(&inside(&fs::read(fixture::dir().join("moving_beside.avif")).unwrap()), &|kind| match kind {
            b"stsz" => Some(words(&[0, long as u32, n])),
            b"stsc" => Some(words(&[0, 1, 1, 1, 1])),
            b"stco" => Some([words(&[0, n]), at.to_be_bytes().repeat(n as usize)].concat()),
            b"stts" => Some(words(&[0, 1, n, 10])),
            _ => None,
        })
    };
    let behind = (d.len() + 8 + tables(0).len() + 8) as u32;
    let meta = place(&d, b"meta");
    let iloc = meta + d[meta..].windows(8).position(|w| w == still).expect("the still picture is the first frame's data");
    d[iloc..iloc + 8].copy_from_slice(&words(&[behind, long as u32]));
    let moov = tables(behind + long as u32);
    let tail = [data, other].concat();
    files.extend([b"avif", b"avis"].map(|brand| with(&d, brand, moov.clone(), &tail)));

    // A thousand tracks more, each with a frame for every byte of the file.
    let d = fs::read(fixture::dir().join("moving_still.avif")).unwrap();
    let (long, behind) = (3_000_000, d.len() as u32);
    let moov = inside(&d);
    let one = remade(&moov, &|kind| match kind {
        b"stsz" => Some(words(&[0, 1, long])),
        b"stsc" => Some(words(&[0, 1, 1, long, 1])),
        b"stco" => Some(words(&[0, 1, behind])),
        b"stts" => Some(words(&[0, 1, long, 10])),
        _ => None,
    });
    let trak = place(&one, b"trak") - 4;
    files.push(with(&d, b"avis", [moov, one[trak..].repeat(1000)].concat(), &vec![0; long as usize]));

    for (k, file) in files.into_iter().enumerate() {
        let path = scratch(&format!("same_bytes_{k}.avif"));
        fs::write(&path, &file).unwrap();
        drop(file);
        in_time(1, &format!("file {k}"), move || {
            let began = Instant::now();
            let store = Store::open(&path, PLENTY).unwrap();
            println!("file {k}: {:?}", began.elapsed());
            assert!(store.header().apart == Some(dfv_engine::store::Beside::Still) || k == 0, "file {k}");
            drop(store);
            fs::remove_file(&path).unwrap();
        });
    }
}

#[test]
fn pictures_loading_at_once_do_not_wait_for_each_other() {
    // As the viewer does it: the picture shown and its neighbours, each load
    // on a thread of its own, all of them on the one pool.
    let names = ["avif_grid_alpha.avif", "avif_grid_10.avif", "avif_444.avif", "avif_seq_alpha.avif"];
    let want: Vec<_> = names.map(|n| pixels(n, PLENTY)).into();
    in_time(120, "4 x 60 loads at once", move || {
        std::thread::scope(|s| {
            for (k, name) in names.into_iter().enumerate() {
                let want = &want[k];
                s.spawn(move || {
                    for i in 0..60 {
                        assert!(pixels(name, Budget { workers: 1 + (i * 5 + k) % 32, ..PLENTY }) == *want, "{name}");
                    }
                });
            }
        });
    });
}

#[test]
fn a_layer_that_is_not_there_is_refused() {
    let mut data = fs::read(fixture::dir().join("avif_layer1.avif")).unwrap();
    let at = data.windows(4).position(|w| w == b"lsel").unwrap() + 4;
    data[at..at + 2].copy_from_slice(&[0, 3]);
    let path = scratch("no_layer.avif");
    fs::write(&path, &data).unwrap();
    let e = load(&path, PLENTY).err().unwrap();
    assert!(e.said.concat().contains("layer 3") && e.final_, "{e:?}");
}

#[test]
fn a_cancelled_load_ends() {
    let path = fixture::dir().join("avif_grid_alpha.avif");
    let store = Store::open(&path, PLENTY).unwrap();
    store.status().cancel();
    assert_eq!(store.load_frame().err().unwrap().kind, ErrorKind::Cancelled);
    in_time(60, "loads cancelled while they run", move || {
        for i in 0..80u64 {
            let store = Store::open(&path, PLENTY).unwrap();
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(Duration::from_micros(40 * i));
                    store.status().cancel();
                });
                if let Err(e) = store.load_frame() {
                    assert_eq!(e.kind, ErrorKind::Cancelled, "{e}");
                }
            });
        }
    });
}

#[test]
fn a_picture_over_the_memory_is_pythons_too_big() {
    let path = fixture::dir().join("avif_grid.avif");
    let e = Store::open(&path, Budget { ram: 100_000, workers: 8 }).err().unwrap();
    assert_eq!(e.kind, ErrorKind::TooBig, "{e}");
}
