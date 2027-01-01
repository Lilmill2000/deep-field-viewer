//! Damaged TIFFs of several pages and of every compression (PHASE6_DESIGN F6),
//! made from make_tiff.py's: each ends in a picture or an error, soon, within
//! the memory told, on the plain road and on the rich one.
//!
//! A test binary of its own, for the memory of the whole process is looked at.
//! `DFV_DAMAGED=8000 DFV_SEED=2` makes more of them, and others.

mod common;

#[cfg(windows)]
#[path = "common/job.rs"]
mod job;
#[cfg(not(windows))]
#[path = "common/job_linux.rs"]
mod job;

use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use common::fixture;
use dfv_engine::how::How;
use dfv_engine::tiff::pages::sizes;
use dfv_engine::{rich, Budget, Error, ErrorKind, Kind, Store};

static GO: AtomicI32 = AtomicI32::new(0);

struct Any(u64);

impl Any {
    fn of(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n.max(1)
    }
    fn pick(&mut self, from: &[u64]) -> u64 {
        from[self.of(from.len())]
    }
}

/// A TIFF's directories, to be changed by what they mean.
struct Tiff {
    data: Vec<u8>,
    big: bool,
    little: bool,
    /// Of every directory its entries, and where the next one's place is told.
    entries: Vec<usize>,
    nexts: Vec<usize>,
}

impl Tiff {
    fn of(data: &[u8]) -> Tiff {
        let mut t = Tiff { data: data.to_vec(), big: data[2..4].contains(&43), little: data[0] == b'I', entries: Vec::new(), nexts: Vec::new() };
        let (word, head, each) = if t.big { (8, 8, 20) } else { (4, 2, 12) };
        let mut at = t.get(if t.big { 8 } else { 4 }, word) as usize;
        while at != 0 && at + head <= t.data.len() && t.nexts.len() < 8 {
            let n = t.get(at, head) as usize;
            t.entries.extend((0..n).map(|i| at + head + i * each));
            let next = at + head + n * each;
            t.nexts.push(next);
            at = t.get(next, word) as usize;
        }
        t
    }

    fn get(&self, at: usize, n: usize) -> u64 {
        let b = self.data.get(at..at + n).unwrap_or(&[]);
        let add = |v: u64, b: &u8| v << 8 | *b as u64;
        if self.little { b.iter().rev().fold(0, add) } else { b.iter().fold(0, add) }
    }

    fn put(&mut self, at: usize, n: usize, v: u64) {
        let little = self.little;
        if let Some(b) = self.data.get_mut(at..at + n) {
            b.iter_mut().enumerate().for_each(|(i, b)| *b = (v >> (8 * if little { i } else { n - 1 - i })) as u8);
        }
    }

    /// Of an entry: its tag, and where one of its values lies, and of how many bytes.
    fn value(&self, entry: usize, any: &mut Any) -> (u64, usize, usize) {
        let (word, field) = if self.big { (8, 12) } else { (4, 8) };
        let one = match self.get(entry + 2, 2) {
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 | 16 | 17 | 18 => 8,
            _ => 1,
        };
        let count = self.get(entry + 4, word) as usize;
        let from = if count * one <= word { entry + field } else { self.get(entry + field, word) as usize };
        (self.get(entry, 2), from + any.of(count.min(1000)) * one, one)
    }

    fn damage(&mut self, any: &mut Any) {
        let size = self.data.len() as u64;
        let entry = self.entries[any.of(self.entries.len())];
        match any.of(16) {
            // A tag's value: another that it may have, or one near it, or a huge one.
            0..=6 => {
                let (tag, at, n) = self.value(entry, any);
                let v = self.get(at, n);
                let other = match tag {
                    254 => any.pick(&[0, 1, 2, 4, 5]),
                    258 => any.pick(&[1, 2, 4, 8, 12, 16, 24, 32, 64, 0]),
                    259 => any.pick(&[1, 2, 3, 4, 5, 7, 8, 32771, 32773, 34712, 33003, 33005, 34925, 50000, 50001, 34927, 50002, 34887]),
                    262 => any.pick(&[0, 1, 2, 3, 4, 5, 6, 8, 9, 10]),
                    266 | 284 | 317 | 338 | 339 => any.pick(&[0, 1, 2, 3, 4]),
                    277 => any.pick(&[0, 1, 2, 3, 4, 5, 257, 65535]),
                    292 | 293 => any.pick(&[0, 1, 2, 4, 5, 7]),
                    _ => v ^ 1,
                };
                let huge = any.pick(&[0, 1, size - 1, size, 4097, 65536, 100_000, 1 << 20, (1 << 31) - 1, (1 << 32) - 1, u64::MAX]);
                let near = v.wrapping_add(any.of(33) as u64).wrapping_sub(16);
                let v = [other, near, v * 2, v / 2, huge][any.of(5)];
                self.put(at, n, v);
            }
            // How it is told.
            7 => {
                let field = any.of(3);
                let v = any.pick(&[0, 1, 2, 3, 4, 5, 16, 257, 65535, (1 << 32) - 1]);
                self.put(entry + [0, 2, 4][field], [2, 2, if self.big { 8 } else { 4 }][field], v);
            }
            // Where the next page lies.
            8 => {
                let at = self.nexts[any.of(self.nexts.len())];
                let v = any.pick(&[0, 8, 9, at as u64, size - 1, size, size + 5, self.nexts[0] as u64, (1 << 32) - 1, u64::MAX]);
                self.put(at, if self.big { 8 } else { 4 }, v);
            }
            9 => {
                let n = 1 + any.of(self.data.len());
                self.data.truncate(n.max(16));
            }
            // Bytes: anywhere, mostly pixels.
            _ => {
                let most = [1, 4, 60][any.of(3)];
                let (at, n) = (any.of(self.data.len()), 1 + any.of(most));
                let v = [0, 255, any.of(256) as u8][any.of(3)];
                for (i, b) in self.data[at..].iter_mut().take(n).enumerate() {
                    *b = if n > 8 && v > 0 { b.wrapping_mul(167).wrapping_add(i as u8) } else { *b ^ v.max(1) };
                }
            }
        }
    }
}

fn open(path: &std::path::Path, how: How, budget: Budget) -> Result<(), Error> {
    let store = Store::open_how(path, budget, how)?;
    store.load_frame().map(|_| ())
}

#[test]
fn damaged_files_end_well() {
    /// What the whole program may take besides what is told to one opening: the
    /// allocators' own, threads' stacks, the file.
    const BESIDES: u64 = 48 << 20;
    // (`committed` counts addresses on Linux, and glibc takes 64 MB of them for each thread that
    // asks while another does: 353 MB for a file that takes 26, in 1 of 200 runs and in run
    // 51989763066. With one such stretch for all only what is asked for counts.)
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: only sets a number.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 1);
    }
    let told = |name: &str, or: u64| std::env::var(name).ok().map_or(or, |v| v.parse().unwrap());
    let ram = told("DFV_RAM_MB", 256) << 20;
    let budget = Budget { ram, workers: 2 };
    let mut files: Vec<_> = fs::read_dir(fixture::dir().join("pages"))
        .expect("make_tiff.py makes them")
        .map(|f| f.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "tif") && p.metadata().unwrap().len() < 400_000)
        .collect();
    files.sort();
    assert!(files.len() > 200);
    let at = std::env::temp_dir().join(format!("dfv-tiff-damaged-{}.tif", std::process::id()));
    let mut any = Any(0x2545_F491_4F6C_DD1D ^ (told("DFV_SEED", 0) << 32));
    let mut ends = BTreeMap::new();
    let mut words: BTreeMap<String, usize> = BTreeMap::new();
    let (mut slowest, mut largest, mut wrong) = (Vec::new(), Vec::new(), Vec::new());
    let (peak, done) = (AtomicU64::new(0), AtomicBool::new(false));
    std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                peak.fetch_max(job::committed(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_micros(500));
            }
        });
        for i in 0..told("DFV_DAMAGED", 1500) as usize {
            let from = &files[any.of(files.len())];
            let mut tiff = Tiff::of(&fs::read(from).unwrap());
            let pages = tiff.nexts.len();
            (0..=any.of(3)).for_each(|_| tiff.damage(&mut any));
            fs::write(&at, &tiff.data).unwrap();
            // (Seldom one that isn't there.)
            let past = (any.of(9) == 0) as usize;
            let how = How { page: any.of(pages + past) as u32, ..How::default() };
            let name = format!("{i} ({}, page {})", from.file_name().unwrap().to_string_lossy(), how.page);
            for road in ["plain", "rich", "sizes"] {
                let before = job::committed();
                peak.store(before, Ordering::Relaxed);
                let start = Instant::now();
                let end = std::panic::catch_unwind(|| match road {
                    "plain" => open(&at, how, budget).map(|()| "a picture"),
                    "rich" => rich::read::read(&at, Kind::Tiff, how, i % 2 == 0, budget, &GO).map(|p| if p.is_some() { "a picture" } else { "None" }),
                    _ => Ok(sizes(&at, Duration::from_secs(2)).map_or("no pages", |_| "pages")),
                });
                let took = start.elapsed();
                let more = peak.load(Ordering::Relaxed).max(job::committed()).saturating_sub(before);
                slowest.push((took, format!("{road} {name}")));
                largest.push((more, format!("{road} {name}")));
                let end = match end {
                    Err(_) => "a panic".to_string(),
                    Ok(Ok(end)) => end.to_string(),
                    // (A panic of the engine's own threads comes as one.)
                    Ok(Err(e)) if e.kind == ErrorKind::Internal => format!("a panic: {e}"),
                    Ok(Err(e)) => {
                        let mut said = format!("{road} {:?} {} {}", e.kind, e.reason.replace('\n', " "), e.said.join(" "));
                        said.retain(|c| !c.is_ascii_digit());
                        *words.entry(said.chars().take(330).collect()).or_insert(0) += 1;
                        format!("{:?}", e.kind)
                    }
                };
                if end.starts_with("a panic") || took > Duration::from_secs(3) || more > ram + BESIDES {
                    let kept = at.with_file_name(format!("dfv-tiff-damaged-{}-{i}.tif", std::process::id()));
                    let _ = fs::copy(&at, &kept);
                    wrong.push(format!("{road} {name}: {end}, {took:?}, {:.0} MB; {}", more as f64 / 1e6, kept.display()));
                }
                *ends.entry(format!("{road}: {}", end.split(':').next().unwrap())).or_insert(0) += 1;
            }
        }
        done.store(true, Ordering::Relaxed);
    });
    let _ = fs::remove_file(&at);
    slowest.sort();
    largest.sort();
    if std::env::var_os("DFV_SEED").is_some() {
        words.iter().filter(|w| *w.1 > 4).for_each(|(w, n)| println!("{n} {w}"));
    }
    println!("{ends:?}\nthe slowest: {:?}\nthe most memory: {:?}", &slowest[slowest.len() - 3..], &largest[largest.len() - 3..]);
    assert!(wrong.is_empty(), "{} are wrong:\n{}", wrong.len(), wrong.join("\n"));
    assert!(ends["plain: a picture"] > 100 && ends["rich: a picture"] > 50 && ends["plain: Damaged"] > 20);
}
