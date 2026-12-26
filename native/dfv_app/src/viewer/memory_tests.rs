//! P6-W5: the viewer while there is too little memory. Twenty pictures of many
//! kinds, one after the other, under a limit that some of them fit in: each is
//! shown right or its box says that the memory ran out, the picture before it
//! stays, the next one opens, and the window is there at the end. On the null
//! window, in child processes, as the end of the program would end the test.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicI32;
use std::sync::Arc;
use std::time::Duration;

use dfv_engine::export::{self, formats, Request};
use dfv_engine::sys::spare;
use dfv_engine::{Budget, Store};

use super::app_start::{tiff, Viewer};
use super::opener::Trigger;
use super::os::Ask;

#[cfg_attr(windows, path = "../../../dfv_engine/tests/common/job.rs")]
#[cfg_attr(not(windows), path = "../../../dfv_engine/tests/common/job_linux.rs")]
pub(in crate::viewer) mod job;

/// "folder MB": what a child has beside what the viewer holds with the first
/// picture on screen.
const CHILD: &str = "DFV_TEST_VIEWER_MEMORY";

/// The pictures: format, width, height; from 0.7 MB in memory to 432 MB.
const PICTURES: [(&str, u32, u32); 20] = [
    ("jpeg", 600, 400), ("png", 3000, 2000), ("tiff", 12000, 9000), ("webp", 2400, 1600), ("png", 800, 600),
    ("gif", 5000, 4000), ("jpeg", 12000, 9000), ("bmp", 700, 700), ("jxl", 3000, 2000), ("jp2", 1200, 900),
    ("jpeg", 6000, 4000), ("qoi", 4000, 3000), ("avif", 1200, 900), ("tga", 8000, 6000), ("png", 12000, 12000),
    ("jpeg", 1000, 800), ("webp", 9000, 7000), ("ppm", 900, 900), ("tiff", 5000, 4000), ("png", 640, 480),
];

fn colour(i: usize) -> [u8; 3] {
    [(40 + i * 53 % 200) as u8, (60 + i * 71 % 180) as u8, (30 + i * 29 % 210) as u8]
}

fn name(i: usize) -> String {
    let ext = formats::save(PICTURES[i].0).unwrap().ext;
    format!("{i:02}{ext}")
}

fn make(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for (i, &(key, w, h)) in PICTURES.iter().enumerate() {
        let small = dir.join(format!("small{i}.tif"));
        std::fs::write(&small, tiff(w / 50, h / 50, |_, _| colour(i))).unwrap();
        let store = Arc::new(Store::open(&small, Budget { ram: 4 << 30, workers: 4 }).unwrap());
        let req = Request { out_size: Some((w, h)), threads: 4, ..Request::new(formats::save(key).unwrap()) };
        export::save(&store, &req, &dir.join(name(i)), &AtomicI32::new(0)).unwrap();
        drop(store);
        std::fs::remove_file(small).unwrap();
    }
}

/// Runs only when a parent asks for it.
#[test]
fn child() {
    let Ok(told) = std::env::var(CHILD) else { return };
    let (mb, dir) = told.split_once(' ').unwrap();
    let dir = PathBuf::from(dir);
    let job = job::Job::of_this_process();
    // (As `main` does.)
    assert!(dfv_engine::sys::guard());
    let v = Viewer::open(Some(dir.join(name(0))), (900, 641));
    v.until_shown(&name(0));
    let middle = (450, 320);
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 6);
    assert!(near(v.colour_at(middle.0, middle.1), colour(0)));
    job.set(Some(job::committed() + (mb.parse::<u64>().unwrap() << 20)));
    // (Else nothing would wait for the memory of the picture before.)
    #[cfg(target_os = "linux")]
    assert!(dfv_engine::sys::addresses().is_some());
    let (mut shown, mut line) = (0, String::new());
    let mb_of = |i: usize| PICTURES[i].1 as u64 * PICTURES[i].2 as u64 * 3 >> 20;
    let mut on_screen = 0;
    // (The first again at the end: it fits.)
    let open = |i: usize| {
        v.app(|a| a.open_path(dir.join(name(i)), Trigger::Open));
        v.until("the answer", |a| a.pending_path.is_none() && a.loaded.is_some() && a.pending_boxes.is_empty() && a.late_boxes.is_empty());
        let win = v.win;
        assert!(win.run(Duration::from_secs(20), || win.seen(|s| s.posted.is_empty() && s.invalid.is_empty())), "{}: never quiet", name(i));
        let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
        let here = v.app(|a| super::base_name(&a.picture.as_ref().expect("a picture stays").store.header().path));
        (asked, here, v.colour_at(middle.0, middle.1))
    };
    for i in (1..PICTURES.len()).chain([0]) {
        let (mut asked, mut here, mut sees) = open(i);
        // Where there is room for the picture before and for all a reader needs (JPEG
        // XL's some 20 bytes a pixel, others' far less), there is no excuse.
        let fits = mb_of(on_screen) + 8 * mb_of(i) + 60 <= mb.parse::<u64>().unwrap();
        // (But that macOS has what a C library gave back up to two seconds later on an Apple chip,
        // four on an Intel one, and counts it as ours until then: 46 MB of libjxl's, and OpenJPEG's
        // reader, which leaves 64 MB to others, refused a small picture with 71 left (run
        // 51901126476). Then it opens a little later, or it is a fault.)
        if cfg!(target_os = "macos") && fits && !asked.is_empty() {
            line += &format!(" (no {})", job::committed() >> 20);
            std::thread::sleep(Duration::from_secs(4));
            job::settle();
            (asked, here, sees) = open(i);
        }
        assert!(!fits || asked.is_empty(), "{} with {} MB:{line}; {asked:?}", name(i), job::committed() >> 20);
        if here == name(i) {
            on_screen = i;
        }
        match &asked[..] {
            [] => {
                assert!(here == name(i) && near(sees, colour(i)), "{}: {here} in {sees:?} for {:?}", name(i), colour(i));
                shown += 1;
                line += " well";
            }
            [Ask::Message { text, .. }] => {
                assert!(text.contains("memory"), "{}: {text}", name(i));
                // The one before stays, or as much of this one as came.
                assert!(here == name(i) || line.is_empty() || !here.is_empty(), "{here}");
                line += if here == name(i) { " part" } else { " no" };
            }
            more => panic!("{}: {more:?}", name(i)),
        }
        assert!(v.win.seen(|s| !s.closed && s.shown.is_some()));
        // (What is taken then: something kept too long shows there.)
        line += &format!(" {}", job::committed() >> 20);
    }
    job.set(None);
    println!();
    println!("viewer: {shown} of {} shown with {mb} MB; {} KB of what is held back used;{line}", PICTURES.len(), spare::used().1 >> 10);
    drop(v);
}

#[test]
fn the_window_outlives_pictures_that_do_not_fit() {
    let dir = std::env::temp_dir().join(format!("dfv-viewer-memory-{}", std::process::id()));
    make(&dir);
    let mut shown = Vec::new();
    for mb in [4, 12, 25, 45, 80, 140, 250, 400, 700, 1500] {
        let me = std::env::current_exe().unwrap();
        let mut run = Command::new(me);
        run.args(["--exact", "viewer::memory_tests::child", "--nocapture", "--test-threads=1"]).env(CHILD, format!("{mb} {}", dir.display()));
        let Some(out) = job::limited(&mut run, &format!("with {mb} MB")) else { continue };
        let (said, errors) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let line = said.lines().find(|l| l.starts_with("viewer: "));
        let Some(line) = line.filter(|_| out.status.success()) else { panic!("with {mb} MB: {}: {said}\n{errors}", out.status) };
        println!("{line}");
        shown.push(line.split(' ').nth(1).unwrap().parse::<usize>().unwrap());
    }
    std::fs::remove_dir_all(&dir).unwrap();
    // Some fit and some don't; with more memory more do, in the end all.
    assert!(shown[0] >= 1 && shown[0] < 15 && shown.last() == Some(&PICTURES.len()), "{shown:?}");
}

/// "case|dir", of a child of `memory_about_to_come_free_is_waited_for`.
const LEAVES: &str = "DFV_TEST_VIEWER_LEAVES";

/// A frame of `mb` whose memory takes `slow` to go back, once it is let go of: what a busy PC
/// does with the last of a large picture, whose preview was still being written.
fn slow_to_go(mb: usize, slow: Duration) -> dfv_engine::Frame {
    struct Slow(Vec<u8>, Duration);
    impl Drop for Slow {
        fn drop(&mut self) {
            std::thread::sleep(self.1);
        }
    }
    let (w, h) = (1024, (mb << 20) as u32 / 3072);
    let mut keep = Box::new(Slow(vec![1; w * h as usize * 3], slow));
    let at = std::ptr::NonNull::new(keep.0.as_mut_ptr()).unwrap();
    // SAFETY: the bytes are `keep`'s, which goes with the frame; nobody else has them.
    unsafe { dfv_engine::Frame::over(at, w as u32, h, keep) }.unwrap()
}

/// Runs only when a parent asks for it.
#[test]
fn child_that_waits() {
    let Ok(told) = std::env::var(LEAVES) else { return };
    let (case, dir) = told.split_once('|').unwrap();
    let dir = PathBuf::from(dir);
    // The picture before, what is left beside it, and the picture asked for.
    let (before, left, next, opened) = match case {
        // Paged on twice, quickly: its opening waits for the picture before the last.
        "passed" => (300, 60, "08.jxl", 1),
        // Its load waits for the one before, which was on screen till then.
        "replaced" => (300, 70, "08.jxl", 1),
        // So much is left that it doesn't, and then isn't enough: loaded once more.
        "loaded again" => (300, 100, "08.jxl", 2),
        // The same when it is opened: opened once more.
        "opened again" => (300, 100, "16.webp", 2),
        // It never goes, and another picture is asked for meanwhile: that one alone is opened.
        "given up" => (300, 60, "07.bmp", 1),
        _ => unreachable!(),
    };
    let before_last = !["replaced", "loaded again"].contains(&case);
    let i = (0..PICTURES.len()).find(|&i| name(i) == next).unwrap();
    let job = job::Job::of_this_process();
    assert!(dfv_engine::sys::guard());
    let v = Viewer::open(Some(dir.join(name(0))), (900, 641));
    v.until_shown(&name(0));
    let frame = Arc::new(slow_to_go(before, Duration::from_millis(if case == "given up" { 60_000 } else { 400 })));
    let gone = frame.gone();
    v.app(|a| {
        let bytes = (before as u64) << 20;
        if before_last {
            // (Told to be small, or the first opening would wait for it.)
            return a.opener.leaves(frame.gone(), if case == "opened again" { 1 } else { bytes });
        }
        a.picture.as_mut().unwrap().frame = frame.clone();
        a.opener.set_held(bytes);
    });
    let writer = std::thread::spawn(move || {
        while Arc::strong_count(&frame) > 1 {
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(frame);
    });
    job.set(Some(job::committed() + (left << 20)));
    let opens = v.app(|a| a.opener.counts().opens);
    let asked_at = std::time::Instant::now();
    if case == "given up" {
        v.app(|a| a.open_path(dir.join("08.jxl"), Trigger::Open));
        v.win.run(Duration::from_millis(100), || false);
    }
    v.app(|a| a.open_path(dir.join(next), Trigger::Open));
    v.until("the answer", |a| a.pending_path.is_none() && a.loaded.is_some() && a.complete && a.pending_boxes.is_empty() && a.late_boxes.is_empty());
    let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
    let here = v.app(|a| super::base_name(&a.picture.as_ref().unwrap().store.header().path));
    let opens = v.app(|a| a.opener.counts().opens) - opens;
    println!();
    println!("viewer: {case}: {here} after {} ms, {opens} opened, {asked:?}", asked_at.elapsed().as_millis());
    let sees = v.colour_at(450, 320);
    assert!(asked.is_empty() && here == next, "{case}: {here}, {asked:?}");
    assert!(sees.iter().zip(colour(i)).all(|(a, b)| a.abs_diff(b) <= 6), "{sees:?}");
    // (What a reader takes before it is refused, and whether what is left looks like little, is
    // another matter on each system: elsewhere the first go may do.)
    assert!(opens == opened || !cfg!(windows) && opens == 1, "{case}: opened {opens} times, not {opened}");
    if case == "given up" {
        assert!(gone.strong_count() > 0, "it was waited for to the end");
    } else {
        writer.join().unwrap();
    }
    job.set(None);
    drop(v);
}

/// A picture is asked for while the large one before it is on its way out of the memory:
/// it comes, without a box, where there is room for it by then (P6-L9).
#[test]
fn memory_about_to_come_free_is_waited_for() {
    let dir = std::env::temp_dir().join(format!("dfv-viewer-leaves-{}", std::process::id()));
    make(&dir);
    for case in ["passed", "replaced", "loaded again", "opened again", "given up"] {
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "viewer::memory_tests::child_that_waits", "--nocapture", "--test-threads=1"]).env(LEAVES, format!("{case}|{}", dir.display()));
        let Some(out) = job::limited(&mut run, case) else { continue };
        let (said, errors) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{case}: {}: {said}\n{errors}", out.status);
        println!("{}", said.lines().find(|l| l.starts_with("viewer: ")).unwrap());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// How long the twenty pictures take without a limit: each opened by its path, and turned to
/// with the key, with pictures read ahead. (`DFV_PICTURES`: a folder that has them.)
#[test]
#[ignore = "prints times"]
fn what_opening_and_paging_take() {
    use super::app_events::key;
    use super::os::{Key, Mods};
    let given = std::env::var_os("DFV_PICTURES").map(PathBuf::from);
    let dir = given.clone().unwrap_or_else(|| std::env::temp_dir().join(format!("dfv-viewer-times-{}", std::process::id())));
    if given.is_none() {
        make(&dir);
    }
    let timed = |f: &dyn Fn()| {
        let begun = std::time::Instant::now();
        f();
        begun.elapsed().as_secs_f64() * 1e3
    };
    let v = Viewer::open(Some(dir.join(name(0))), (900, 641));
    v.until_shown(&name(0));
    let mut opened = 0.0;
    for i in (1..PICTURES.len()).chain([0]) {
        opened += timed(&|| {
            v.app(|a| a.open_path(dir.join(name(i)), Trigger::Open));
            v.until_shown(&name(i));
        });
    }
    drop(v);
    let v = Viewer::open_ahead(dir.join(name(0)), (900, 641));
    v.until_shown(&name(0));
    let none = Mods::default();
    let turned = timed(&|| {
        for i in 1..PICTURES.len() {
            assert!(key(v.win, Key::PageDown, none, false));
            v.until_shown(&name(i));
        }
    });
    println!("times: opened {opened:.1} ms, turned {turned:.1} ms");
    drop(v);
    if given.is_none() {
        std::fs::remove_dir_all(dir).unwrap();
    }
}
