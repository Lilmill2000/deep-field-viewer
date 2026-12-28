//! P6-W5: running out of memory when several pictures are opened at once, as the
//! viewer does it and a batch: each is right, or there are words for it. And a C
//! library that is refused memory: that is no fault of the file, for which another
//! reader would be asked, who shows some pictures otherwise.
//!
//! What ends the program would end the test, so all of it runs in child processes,
//! each under a limit of its own (`common/job.rs`).
//!
//! And what is done beside another picture, or after one that was refused (P6-W5c): neither
//! takes from the other what is there for both.
//!
//! And what is drawn, pages of PDFs and SVGs, alone and at once: no page is another picture for
//! having been drawn in parts, or in another font (P6-L11).
//!
//! `DFV_NO_MEMORY_SECONDS=20`: so long for each child of the first two tests, not 2.

#![cfg(any(windows, target_os = "linux"))]

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use dfv_engine::sys::spare;
use dfv_engine::{Budget, Error, ErrorKind, Store};

#[path = "common/drawings.rs"]
mod drawings;
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
#[cfg_attr(windows, path = "common/job.rs")]
mod job;
#[path = "common/pages.rs"]
mod pages;
#[path = "common/raws.rs"]
mod raws;

/// As `dfv_app` has it (main.rs).
#[cfg(target_os = "linux")]
#[used]
#[unsafe(link_section = ".init_array")]
static BEFORE_RUST: extern "C" fn() = dfv_engine::sys::before_rust;

#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const CHILD: &str = "DFV_TEST_NO_MEMORY_MANY";
const BUDGET: Budget = Budget { ram: 4 << 30, workers: 8 };

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures").join(name)
}

/// The pixels, who read them, and the warning.
type Shown = (Vec<u8>, String, Option<String>);

fn load(name: &str) -> Result<Shown, Error> {
    let store = Store::open(&fixture(name), BUDGET)?;
    let (frame, outcome) = store.load_frame()?;
    // (Not copied: a request of 6 MB that is refused would end the program here.)
    Ok((frame.into_vec(), outcome.how, outcome.warning))
}

/// What is wrong with `got`, if anything.
fn wrong(name: &str, got: &Result<Shown, Error>, want: &Shown) -> Option<String> {
    match got {
        Ok(got) if got == want => None,
        Ok(got) => {
            let n = got.0.iter().zip(&want.0).filter(|(a, b)| a != b).count();
            Some(format!("{name}: another picture, {n} values differ, by {} and not {}, with {:?}", got.1, want.1, got.2))
        }
        Err(e) if e.kind == ErrorKind::Memory => None,
        Err(e) => Some(format!("{name}: {e:?}")),
    }
}

fn run(what: &str) {
    let mut run = Command::new(std::env::current_exe().unwrap());
    run.args(["--exact", "child", "--nocapture", "--test-threads=1"]).env(CHILD, what);
    let Some(out) = job::limited(&mut run, what) else { return };
    let said = String::from_utf8_lossy(&out.stdout);
    println!("{what}: {}", said.lines().filter(|l| l.contains("child ok")).collect::<String>());
    assert!(out.status.success() && said.contains("child ok"), "{what}: {}\n{said}\n{}", out.status, String::from_utf8_lossy(&out.stderr));
}

#[test]
fn child() {
    let Ok(what) = std::env::var(CHILD) else { return };
    println!();
    dfv_engine::sys::guard();
    let what: Vec<&str> = what.split(' ').collect();
    match what[0] {
        "many" => many(&FILES.map(String::from), what[1].parse().unwrap(), what[2].parse().unwrap()),
        "drawn" => many(&all_drawn(), what[1].parse().unwrap(), what[2].parse().unwrap()),
        "parts" => in_parts(),
        "opened" => opened_beside(),
        "refused" => refused_before(),
        #[cfg(target_os = "linux")]
        "late" => told_late(),
        _ => library(what[1]),
    }
}

const FILES: [&str; 32] = [
    "jpeg_cmyk_press.jpg", "jpeg_420.jpg", "jpeg_progressive.jpg", "jpeg_12bit.jpg", "png_rgb16.png", "gif_photo.gif", "webp_lossy.webp",
    "tif_strip_lzw_p2.tif", "tif_jpeg_ycbcr.tif", "exr_comp_piz.exr", "jxl_lossy.jxl", "jp2_rgb.jp2", "psd_cmyk8.psd", "bmp_embedded_jpeg.bmp",
    "jls_rgb16.jls", "jls_planes.jls", "dds_all_bc7.dds", "more/xcf_tiles.xcf", "more/xcf_zlib.xcf", "more/dicom_deflated.dcm",
    "more/pict_jpeg.pict", "more/dpx_10.dpx", "avif_alpha_10.avif", "jxl_lossless_16.jxl", "webp_lossless_alpha.webp",
    "pdf/drawing.pdf", "pdf/text_embedded.pdf", "pdf/scan_ccitt.pdf", "pdf/one_flate.pdf", "more/dicom_jls_rgb16.dcm", "avif_pq.avif",
    "../../dfv_engine/tests/named_colours/pq_lossy.jxl",
];

/// Every PDF there is a fixture of that opens without a password, some pages with much on them
/// (first: one of them is drawn half of the time), and every drawing of `common/drawings.rs`.
fn all_drawn() -> Vec<String> {
    let name = |file: PathBuf| file.into_os_string().into_string().unwrap();
    let busy = [(3, 4000), (8, 1500), (19, 0)].map(|(seed, curves)| name(made(&format!("page{seed}.pdf"), &pages::page(seed, &pages::curves(curves)))));
    let fixtures = std::fs::read_dir(fixture("pdf")).unwrap().map(|e| name(e.unwrap().path()));
    let pdfs = fixtures.filter(|f| f.ends_with(".pdf") && !f.ends_with("locked.pdf"));
    let inside = |file: &str| std::fs::read(fixture(file)).unwrap();
    let pictures = drawings::Pictures { png: inside("png_rgba8.png"), jpeg: inside("jpeg_420.jpg") };
    let svgs = drawings::all(&pictures).into_iter().map(|(file, data)| {
        let ext = if data.starts_with(b"\x1f\x8b") { "svgz" } else { "svg" };
        name(made(&format!("{file}.{ext}"), &data))
    });
    let mut all: Vec<String> = busy.into_iter().chain(pdfs).chain(svgs).collect();
    all.sort_by_key(|f| !f.contains("page3.pdf"));
    all
}

/// `threads` open one of `files` after the other, while the process may have up to
/// `most` MB more than at the beginning, or nothing more, by turns.
fn many(files: &[String], threads: usize, most: u64) {
    let want: HashMap<&str, Shown> = files.iter().map(|f| (&f[..], load(f).unwrap_or_else(|e| panic!("{f}: {e:?}")))).collect();
    let seconds = std::env::var("DFV_NO_MEMORY_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);
    let (stop, bad) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let (well, words, longest) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let job = job::Job::of_this_process();
    let base = job::committed() + floor();
    std::thread::scope(|s| {
        for t in 0..threads {
            let (want, stop, bad, well, words, longest) = (&want, &stop, &bad, &well, &words, &longest);
            s.spawn(move || {
                let mut n = t as u32 * 7919 + 1;
                while !stop.load(Ordering::Acquire) {
                    n = n.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    // (Every other one is the kind that another reader shows otherwise.)
                    let name = &files[if n >> 16 & 1 == 0 { 0 } else { (n >> 17) as usize % files.len() }][..];
                    let from = Instant::now();
                    let got = load(name);
                    longest.fetch_max(from.elapsed().as_millis() as usize, Ordering::Relaxed);
                    if got.is_ok() { well } else { words }.fetch_add(1, Ordering::Relaxed);
                    if let Some(wrong) = wrong(name, &got, &want[name]) {
                        bad.lock().unwrap().push(wrong);
                    }
                }
            });
        }
        let end = Instant::now() + Duration::from_secs(seconds);
        for k in 0u64.. {
            if Instant::now() > end {
                break;
            }
            job.set(Some(base + (most << 20) * (k * 37 % 101) / 100));
            std::thread::sleep(Duration::from_millis(60));
        }
        stop.store(true, Ordering::Release);
    });
    job.set(None);
    let bad = bad.into_inner().unwrap();
    assert!(bad.is_empty(), "{} wrong: {:?}", bad.len(), &bad[..bad.len().min(5)]);
    // (With memory again all is as before.)
    for f in files {
        assert_eq!(wrong(f, &load(f), &want[&f[..]]), None);
    }
    println!(
        "child ok: {} right, {} in words, {} ms at most, {} KB of what is held back",
        well.into_inner(), words.into_inner(), longest.into_inner(), spare::used().1 >> 10
    );
}

/// `name` is opened again and again while the C heap finds nothing, and the
/// process may have a little more each time.
fn library(name: &str) {
    let want = load(name).unwrap();
    let job = job::Job::of_this_process();
    let (mut well, mut words) = (0, 0);
    for turn in 0..200u64 {
        // (By 8 KB at first, up to 40 MB: enough for each of them. A page of a PDF wants 64 MB to be there.)
        let more = ((turn * 8 + turn.pow(3) / 200) << 10) * if name.ends_with(".pdf") { 4 } else { 1 };
        let blocks = fill(&job);
        job.set(Some(job::committed() + floor() + more));
        let got = load(name);
        job.set(None);
        drop(blocks);
        assert_eq!(wrong(name, &got, &want), None, "with {} KB", more >> 10);
        if got.is_ok() { well += 1 } else { words += 1 }
    }
    assert!(well > 0, "{words} in words");
    println!("child ok: {well} right, {words} in words");
}

/// Threads use what they have to drop at their end for the first time when there is no
/// memory: each drops it all the same. (glibc ended the program there: `sys/at_end.rs`.)
#[cfg(target_os = "linux")]
fn told_late() {
    use std::sync::Barrier;
    struct Drops(#[allow(dead_code)] u8);
    static DROPPED: AtomicUsize = AtomicUsize::new(0);
    impl Drop for Drops {
        fn drop(&mut self) {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    macro_rules! uses {
        ($($name:ident)*) => {{ thread_local! { $(static $name: Drops = const { Drops(1) };)* } $($name.with(|d| { std::hint::black_box(d); });)* }};
    }
    const THREADS: usize = 8;
    let job = job::Job::of_this_process();
    let (begun, full) = (Barrier::new(THREADS + 1), Barrier::new(THREADS + 1));
    std::thread::scope(|s| {
        for _ in 0..THREADS {
            s.spawn(|| {
                begun.wait();
                full.wait();
                // (What the C library has left for this thread, down to its smallest blocks.)
                let mut kept = std::ptr::null_mut::<*mut std::ffi::c_void>();
                // SAFETY: blocks of 24 bytes, each holding the place of the one before, given back.
                unsafe {
                    loop {
                        let p = libc::malloc(24) as *mut *mut std::ffi::c_void;
                        if p.is_null() {
                            break;
                        }
                        p.write(kept.cast());
                        kept = p;
                    }
                    uses!(A B C D E F G H I J);
                    while !kept.is_null() {
                        let next = kept.read();
                        libc::free(kept.cast());
                        kept = next.cast();
                    }
                }
            });
        }
        begun.wait();
        let blocks = fill(&job);
        full.wait();
        while DROPPED.load(Ordering::Relaxed) < 10 * THREADS {
            std::thread::sleep(Duration::from_millis(1));
        }
        job.set(None);
        drop(blocks);
    });
    println!("child ok: {} dropped", DROPPED.load(Ordering::Relaxed));
}

/// What the process may have in any case, beyond what a test gives it: on Windows on
/// Arm a little for its translator (`job::limited`), or hardly a run would end by itself.
fn floor() -> u64 {
    if job::is_translated() { 32 << 20 } else { 0 }
}

/// A file made here, for one child.
fn made(name: &str, data: &[u8]) -> PathBuf {
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(folder).unwrap();
    let file = folder.join(format!("no_memory_many_{name}"));
    std::fs::write(&file, data).unwrap();
    file
}

/// A camera RAW is developed under a limit that is enough for it, while another is opened
/// again and again: both succeed each time. (What the first had taken was counted twice,
/// and the second's refusal was taken for one of the first's.)
fn opened_beside() {
    let (one, other) = (made("one.dng", &raws::dng(4800, 3200, 1, false)), made("other.dng", &raws::dng(4800, 3200, 1, false)));
    let load = || Store::open(&one, BUDGET).and_then(|s| s.load_frame()).map(|(mut f, _)| f.rows().to_vec());
    let job = job::Job::of_this_process();
    let want = load().unwrap();
    job::settle();
    let base = job::committed();
    // What it takes: the least limit under which it is developed, by steps of 8 MB.
    let alone = |more: u64| {
        job.set(Some(base + more));
        let done = load();
        job.set(None);
        assert!(done.as_ref().map_or_else(|e| e.kind == ErrorKind::Memory, |px| *px == want), "with {} MB", more >> 20);
        done.is_ok()
    };
    let least = (0..).map(|k| (64 + 8 * k) << 20).find(|&more| alone(more)).unwrap();
    let opens = AtomicUsize::new(0);
    for tenths in [12, 14, 16] {
        job.set(Some(base + least * tenths / 10));
        let stop = AtomicBool::new(false);
        let bad = std::thread::scope(|s| {
            let opening = s.spawn(|| {
                let mut bad = Vec::new();
                while !stop.load(Ordering::Acquire) {
                    match Store::open(&other, BUDGET) {
                        Ok(_) => _ = opens.fetch_add(1, Ordering::Relaxed),
                        Err(e) => bad.push(format!("opened beside: {:?} {}", e.kind, e.reason)),
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                bad
            });
            let mut bad: Vec<String> = (0..4).filter_map(|_| load().err().map(|e| format!("developed: {:?} {}", e.kind, e.reason))).collect();
            stop.store(true, Ordering::Release);
            bad.extend(opening.join().unwrap());
            bad
        });
        job.set(None);
        assert!(bad.is_empty(), "{} MB, {tenths} tenths of it: {} failed: {:?}", least >> 20, bad.len(), &bad[..bad.len().min(4)]);
    }
    println!("child ok: {} opened beside, {} MB needed", opens.into_inner(), least >> 20);
}

/// A PDF of one page of `n` lines of text, which hayro writes down itself, or curves, which
/// vello does.
fn a_page(n: usize, curves: bool) -> Vec<u8> {
    let line = |i: usize| format!("BT /F 6 Tf {} {} Td (The quick brown fox {i} jumps) Tj ET\n", 20 + i % 4 * 145, 780 - i / 4 * 7 % 770);
    let curve = |i: usize| {
        let [a, b, c, d] = [37, 11, 29, 71].map(|n| i * n % 612);
        let [e, f, g, h] = [53, 17, 31, 91].map(|n| i * n % 792);
        format!("{a} {e} m {b} {f} {c} {g} {d} {h} c S\n")
    };
    let text: String = (0..n).map(|i| if curves { curve(i) } else { line(i) }).collect();
    let objects = [
        "<</Type/Catalog/Pages 2 0 R>>".into(),
        "<</Type/Pages/Kids[3 0 R]/Count 1>>".into(),
        "<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R/Resources<</Font<</F<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>>>>>>>".into(),
        format!("<</Length {}>>\nstream\n{text}\nendstream", text.len()),
    ];
    let (mut out, mut places) = (String::from("%PDF-1.4\n"), String::new());
    for (i, said) in objects.iter().enumerate() {
        places += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{said}\nendobj\n", i + 1);
    }
    let table = out.len();
    out += &format!("xref\n0 5\n0000000000 65535 f \n{places}trailer\n<</Size 5/Root 1 0 R>>\nstartxref\n{table}\n%%EOF\n");
    out.into_bytes()
}

/// A page that is refused, at whatever moment, has given back what it held soon after: a
/// thread of hayro's that waited for more kept it for good, and what had opened before was
/// refused from then on.
fn refused_before() {
    let job = job::Job::of_this_process();
    for (name, data) in [("text", a_page(24_000, false)), ("curves", a_page(6_000, true))] {
        let page = made(&format!("{name}.pdf"), &data);
        let load = || Store::open(&page, BUDGET).and_then(|s| s.load_frame()).map(drop);
        // (A document is kept open for its next page only when its file is over two seconds old,
        // `Stamp::settled`: so it has its thread, whose stack is 32 MB, in every round's `base`,
        // or in none. In between that was "32 MB not given back": run 51901126476, on ARM.)
        std::thread::sleep(Duration::from_millis(2100));
        load().unwrap();
        let (mut well, mut words, mut longest) = (0, 0, Duration::ZERO);
        // (From nothing but what a page has to have, until some are right.)
        for more in (66u64..).step_by(6) {
            job::settle();
            let base = job::committed();
            job.set(Some(base + (more << 20)));
            match load() {
                Ok(()) => well += 1,
                Err(e) if e.kind == ErrorKind::Memory => words += 1,
                Err(e) => panic!("{name}, {more} MB: {:?} {}", e.kind, e.reason),
            }
            // All but 24 MB: the document stays open, with its fonts and letters.
            let (from, most) = (Instant::now(), (more as usize - 24) << 20);
            while Vec::<u8>::new().try_reserve_exact(most).is_err() {
                assert!(from.elapsed() < Duration::from_secs(5), "{name}, {more} MB: {} MB not given back", (job::committed() - base) >> 20);
                std::thread::sleep(Duration::from_millis(5));
            }
            longest = longest.max(from.elapsed());
            job.set(None);
            if well == 3 {
                break;
            }
        }
        assert!(words > 5, "{name}: {well} right, {words} in words");
        print!("{name}: {well} right, {words} in words, all given back within {} ms; ", longest.as_millis());
    }
    println!("child ok");
}

/// A page that takes twice as much memory at once (270 MB) as in parts (140), under limits from
/// what is too little for either to what is enough for both: the same page each time, or words.
fn in_parts() {
    let job = job::Job::of_this_process();
    let page = made("in_parts.pdf", &pages::page(3, &pages::curves(6000))).into_os_string().into_string().unwrap();
    // (`refused_before` says why.)
    std::thread::sleep(Duration::from_millis(2100));
    let want = load(&page).unwrap();
    let (mut well, mut words, mut bad) = (0, 0, Vec::new());
    for more in [72, 108, 150, 170, 190, 210, 230, 250, 420] {
        job::settle();
        job.set(Some(job::committed() + floor() + (more << 20)));
        let got = load(&page);
        job.set(None);
        if got.is_ok() { well += 1 } else { words += 1 }
        bad.extend(wrong(&page, &got, &want).map(|said| format!("with {more} MB {said}")));
    }
    assert!(bad.is_empty(), "{} wrong: {bad:#?}", bad.len());
    assert!(well > 0 && words > 0, "{well} right, {words} in words");
    println!("child ok: {well} right, {words} in words");
}

struct Blocks(Vec<*mut u8>);

const BLOCK: std::alloc::Layout = std::alloc::Layout::new::<[u64; 1 << 10]>();

/// The process gets no more, and all that its heap still has is taken.
fn fill(job: &job::Job) -> Blocks {
    use std::alloc::{GlobalAlloc, System};
    let mut all = Blocks(Vec::with_capacity(200_000));
    job.set(Some(job::committed()));
    while all.0.len() < all.0.capacity() {
        // SAFETY: a plain request; given back in `drop`.
        let p = unsafe { System.alloc(BLOCK) };
        if p.is_null() {
            break;
        }
        all.0.push(p);
    }
    all
}

impl Drop for Blocks {
    fn drop(&mut self) {
        use std::alloc::{GlobalAlloc, System};
        // SAFETY: `System`'s, of this size, and nobody's any more.
        self.0.drain(..).for_each(|p| unsafe { System.dealloc(p, BLOCK) });
    }
}

#[test]
fn several_at_once_are_right_or_in_words() {
    for (threads, most) in [(2, 0), (2, 8), (6, 24), (16, 60)] {
        run(&format!("many {threads} {most}"));
    }
}

#[test]
fn what_is_drawn_at_once_is_right_or_in_words() {
    // (With so much a page is drawn in parts now and then, while others hold the rest.)
    for (threads, most) in [(3, 90), (6, 600), (16, 1000)] {
        run(&format!("drawn {threads} {most}"));
    }
}

#[test]
fn a_page_in_parts_is_the_same_page() {
    run("parts");
}

#[cfg(target_os = "linux")]
#[test]
fn a_thread_drops_what_it_used_first_without_memory() {
    run("late");
}

#[test]
fn a_raw_is_developed_and_another_opened() {
    run("opened");
}

#[test]
fn a_page_that_is_refused_gives_back_what_it_held() {
    run("refused");
}

#[test]
fn a_library_without_memory_is_no_damaged_file() {
    for name in ["jpeg_cmyk_press.jpg", "jpeg_lossless.jpg", "tif_jpeg_ycbcr.tif", "bmp_embedded_jpeg.bmp", "old_blp.blp", "more/dicom_jpeg.dcm", "more/pict_jpeg.pict", "webp_lossy_alpha.webp", "pdf/scan_jpeg.pdf"] {
        run(&format!("library {name}"));
    }
}
