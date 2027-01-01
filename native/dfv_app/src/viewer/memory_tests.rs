//! P6-W5: the viewer while there is too little memory. Twenty pictures of many
//! kinds, one after the other, under a limit that some of them fit in: each is
//! shown right or its box says that the memory ran out, the picture before it
//! stays, the next one opens, and the window is there at the end. On the null
//! window, in child processes, as the end of the program would end the test.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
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

/// What a job leaves is all that the PC has free, for the opener's budget too, which on
/// Windows goes by the physical memory (elsewhere it is so anyway).
pub static FREE_TOO: AtomicBool = AtomicBool::new(false);

/// 4000 x 3000, with an opacity, squeezed (as libjxl writes one that is progressive without
/// loss): it is unpacked whole, which takes 355 MB. Of one colour.
const SQUEEZED: (&str, &[u8], [u8; 3]) = ("squeezed.jxl", include_bytes!("../../tests/data/squeezed.jxl"), [143, 60, 88]);

/// "case|dir", of a child of `memory_about_to_come_free_is_waited_for`.
const LEAVES: &str = "DFV_TEST_VIEWER_LEAVES";
/// What is left there, in MB, if not what stands there.
const LEFT: &str = "DFV_TEST_VIEWER_LEFT";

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
        // So much is left that it doesn't, and then isn't enough: loaded once more. (From 86 or 88
        // MB on it doesn't wait, and it fits in 102 with 4 CPUs, 108 with 8 and 124 with 16: measured
        // on x86-64. On an Arm PC with 4 it fitted in the 100 that stood here: P6-N3g.)
        "loaded again" => (300, 93, "08.jxl", 2),
        // The window is so late (on a busy PC) that the load is refused while the picture
        // before is still on screen.
        "loaded again, late" => (300, 93, "08.jxl", 2),
        // The same when it is opened: opened once more.
        "opened again" => (300, 100, "16.webp", 2),
        // It never goes, and another picture is asked for meanwhile, a small one that fits:
        // that one alone is opened, and at once.
        "given up" => (300, 60, "07.bmp", 1),
        // It never goes, and no other is asked for: one box, after one wait in all, whoever
        // of the opening and the load finds no memory; no second go, as nothing came.
        "passed, for good" => (300, 60, "08.jxl", 1),
        "replaced, for good" => (300, 70, "08.jxl", 1),
        // Its size alone looks as if it fitted, and then it is too big for what is free:
        // it waits as well (P6-L10).
        "passed, squeezed" => (300, 330, SQUEEZED.0, 1),
        // Where nobody knew that so much was leaving, the refusal ("too big") comes: loaded once more.
        "too big at first" => (300, 330, SQUEEZED.0, 2),
        _ => unreachable!(),
    };
    let left = std::env::var(LEFT).map_or(left, |l| l.parse().unwrap());
    let before_last = !["replaced", "loaded again", "loaded again, late", "replaced, for good"].contains(&case);
    let never = case == "given up" || case.ends_with("for good");
    let is = (0..PICTURES.len()).find(|&i| name(i) == next).map_or(SQUEEZED.2, colour);
    let job = job::Job::of_this_process();
    assert!(dfv_engine::sys::guard());
    let v = Viewer::open(Some(dir.join(name(0))), (900, 641));
    v.until_shown(&name(0));
    let frame = Arc::new(slow_to_go(before, Duration::from_millis(if never { 60_000 } else { 400 })));
    let gone = frame.gone();
    v.app(|a| {
        let bytes = (before as u64) << 20;
        if before_last {
            // (Told to be small, or the first opening would wait for it.)
            return a.opener.leaves(frame.gone(), if ["opened again", "too big at first"].contains(&case) { 1 } else { bytes });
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
    FREE_TOO.store(next == SQUEEZED.0, Ordering::Relaxed);
    let opens = v.app(|a| a.opener.counts().opens);
    let asked_at = std::time::Instant::now();
    if case == "given up" {
        v.app(|a| a.open_path(dir.join("08.jxl"), Trigger::Open));
        v.win.run(Duration::from_millis(100), || false);
    }
    v.app(|a| a.open_path(dir.join(next), Trigger::Open));
    if case.ends_with("late") {
        std::thread::sleep(Duration::from_millis(800));
    }
    v.until("the answer", |a| a.pending_path.is_none() && a.loaded.is_some() && a.complete && a.pending_boxes.is_empty() && a.late_boxes.is_empty());
    let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
    let here = v.app(|a| super::base_name(&a.picture.as_ref().unwrap().store.header().path));
    let opens = v.app(|a| a.opener.counts().opens) - opens;
    let took = asked_at.elapsed();
    println!();
    println!("viewer: {case}: {here} after {} ms, {opens} opened, {asked:?}", took.as_millis());
    if case.ends_with("for good") {
        let took = took.as_secs_f64();
        // (On Linux JPEG XL's reader makes do with what is left.)
        let one_box = matches!(&asked[..], [Ask::Message { text, .. }] if text.contains("memory"));
        assert!(one_box || !cfg!(windows) && asked.is_empty(), "{case}: {asked:?}");
        // (Each had its own 3 s before: 6 and 9 s.)
        assert!(cfg!(not(windows)) || opens == opened && took > 2.5, "{case}: opened {opens} times, {took:.1} s");
        // (On Linux a reader that has used the last byte, what is held back too, waits two seconds
        // for more, `spare::instead`; each time it asked, before P6-L10: a load that ended so took 6.)
        assert!(took < if cfg!(windows) { 5.0 } else { 7.0 }, "{case}: the box after {took:.1} s");
        // (Its frame isn't waited for.)
        std::process::exit(0);
    }
    let sees = v.colour_at(450, 320);
    assert!(asked.is_empty() && here == next, "{case}: {here}, {asked:?}");
    assert!(sees.iter().zip(is).all(|(a, b)| a.abs_diff(b) <= 6), "{sees:?}");
    // (What a reader takes before it is refused, and whether what is left looks like little, is
    // another matter on each system: elsewhere the first go may do.)
    // (Nor on a PC so busy that the memory was there before the first go asked for it.)
    let first_go = opens == 1 && (!cfg!(windows) || took >= Duration::from_millis(500));
    assert!(opens == opened || first_go, "{case}: opened {opens} times, not {opened}, and it came after {} ms{}", took.as_millis(),
        if opens < opened && took < Duration::from_millis(300) { format!(": it fitted in the {left} MB left beside the one before, so nothing was tried") } else { String::new() });
    if case == "given up" {
        assert!(gone.strong_count() > 0, "it was waited for to the end");
        // (It fits beside that, and waited its 3 s nevertheless: P6-L10.)
        assert!(took < Duration::from_millis(1500), "a picture that fits after {} ms", took.as_millis());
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
    std::fs::write(dir.join(SQUEEZED.0), SQUEEZED.1).unwrap();
    let ended = ["given up", "passed, for good", "replaced, for good"];
    for case in ["passed", "replaced", "loaded again", "loaded again, late", "opened again", "passed, squeezed", "too big at first"].into_iter().chain(ended) {
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "viewer::memory_tests::child_that_waits", "--nocapture", "--test-threads=1"]).env(LEAVES, format!("{case}|{}", dir.display()));
        let Some(mut out) = job::limited(&mut run, case) else { continue };
        // (Another PC's reader may take a little less.)
        if String::from_utf8_lossy(&out.stderr).contains("so nothing was tried") {
            let Some(again) = job::limited(run.env(LEFT, "89"), case) else { continue };
            println!("{case}: it fitted; and with 89 MB:");
            out = again;
        }
        let (said, errors) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{case}: {}: {said}\n{errors}", out.status);
        println!("{}", said.lines().find(|l| l.starts_with("viewer: ")).unwrap());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// "case|dir", of a child of `one_told_to_stop_holds_up_no_other`.
const STOPPED: &str = "DFV_TEST_VIEWER_STOPPED";

/// Runs only when a parent asks for it.
#[test]
fn child_that_pages_on() {
    let Ok(told) = std::env::var(STOPPED) else { return };
    let (case, dir) = told.split_once('|').unwrap();
    let dir = PathBuf::from(dir);
    let job = job::Job::of_this_process();
    assert!(dfv_engine::sys::guard());
    if case == "read ahead" {
        return read_ahead_leaves_too(&dir, &job);
    }
    let v = Viewer::open(Some(dir.join(name(0))), (900, 641));
    v.until_shown(&name(0));
    let on_screen = |i: usize| {
        v.until("the picture", |a| a.pending_path.is_none() && a.picture.as_ref().is_some_and(|p| super::base_name(&p.store.header().path) == name(i)));
    };
    // (A reader that hears nothing for so long.)
    let deaf = if case.starts_with("deaf") { 1500 } else { 100 };
    // The first is 69 MB: there is room for it, and little for another like it. And one
    // that can be opened then, but not read. (That is so from 66 MB on, and up to 100 with 4
    // CPUs, more with more: an Arm PC with 4 read it in the 100 that stood here, P6-N3g.)
    let (one, left) = if case == "refused" { (8, 82) } else { (10, 200) };
    if case != "deaf" {
        job.set(Some(job::committed() + (left << 20)));
    }
    v.app(|a| a.opener.set_linger(deaf, 0));
    v.app(|a| a.open_path(dir.join(name(one)), Trigger::Open));
    on_screen(one);
    let first = v.app(|a| a.picture.as_ref().unwrap().store.clone());
    v.app(|a| a.opener.set_linger(0, 0));
    // Asked for before that one's load begins, which then has no word of having been taken.
    v.app(|a| a.opener.set_hold(case == "refused"));
    v.app(|a| a.open_path(dir.join(name(7)), Trigger::Open));
    if case == "refused" {
        // What comes of the first while the second is on its way: no box.
        v.until("its end", |_| first.status().done());
        let came = first.status().error();
        assert!(came.as_ref().is_some_and(|e| e.kind == dfv_engine::ErrorKind::Memory) || !cfg!(windows), "with {left} MB left its load was to be refused: {came:?} (None: it fitted)");
        v.win.run(Duration::from_millis(100), || false);
        v.app(|a| a.opener.set_hold(false));
    }
    on_screen(7);
    // (A small one, which no PC takes long to read, and which fits.)
    let third = 0;
    let asked_at = std::time::Instant::now();
    v.app(|a| a.open_path(dir.join(name(third)), Trigger::Open));
    v.until_shown(&name(third));
    let took = asked_at.elapsed().as_millis();
    let (done, problems) = (first.status().done(), v.app(|a| a.opener.counts().problems));
    println!();
    println!("viewer: {case}: the next but one after {took} ms, the first has ended: {done}");
    assert!(problems.is_empty() && v.win.seen(|s| s.asked.is_empty()), "{problems:?}");
    match case {
        // Its load waited a second for a word that had passed.
        "waits" | "refused" => assert!(took < 600, "{took} ms"),
        // Nobody can stop it: the next is opened beside it.
        "deaf" => assert!(!done && took < 1000, "{took} ms"),
        // But where memory is short its own is waited for.
        _ => assert!(done || !cfg!(windows)),
    }
    drop(first);
    v.until("its end", |a| a.opener.counts().retiring == 0);
    job.set(None);
    drop(v);
}

/// The picture asked for is the one being read ahead: 138 MB, of which its reader has what
/// its opening took. That is told to stop and lets go 0.4 s later.
fn read_ahead_leaves_too(dir: &Path, job: &job::Job) {
    // (Linux' limit is on addresses, of which glibc takes 64 MB for each thread that asks: how
    // much is left beside what is read ahead can't be set there. The code is the same.)
    if !cfg!(windows) {
        return println!("\nviewer: read ahead: only on Windows is the limit fine enough: skipped");
    }
    // (What is read ahead at all goes by the PC's own memory.)
    if super::cache::weak_pc() || dfv_engine::budget::available_ram() < 3 << 30 {
        return println!("\nviewer: read ahead: too little memory here for that: skipped");
    }
    let v = Viewer::open_ahead(dir.join(name(0)), (900, 641));
    v.until_shown(&name(0));
    v.app(|a| a.cache.set_delay(400));
    let before = job::committed();
    v.app(|a| a.open_path(dir.join(name(12)), Trigger::Open));
    v.until_shown(&name(12));
    v.until("reading ahead", |a| a.cache.report().inflight.is_some_and(|f| f.0.ends_with(&name(13))));
    let holds = job::committed().saturating_sub(before) >> 20;
    // (Too little beside that, enough once it is gone.)
    job.set(Some(job::committed() + (80 << 20)));
    v.app(|a| a.open_path(dir.join(name(13)), Trigger::Open));
    v.app(|a| a.cache.set_delay(0));
    v.until("the answer", |a| a.pending_path.is_none() && a.loaded.is_some() && a.pending_boxes.is_empty() && a.late_boxes.is_empty());
    let asked = v.win.seen(|s| std::mem::take(&mut s.asked));
    println!("\nviewer: read ahead: {holds} MB held, {asked:?}");
    assert!(asked.is_empty(), "{asked:?}");
    v.until_shown(&name(13));
    job.set(None);
}

/// Paged on twice while the first picture still loads: the third doesn't wait for more of
/// that load than its memory, where that is short.
#[test]
fn one_told_to_stop_holds_up_no_other() {
    let dir = std::env::temp_dir().join(format!("dfv-viewer-stopped-{}", std::process::id()));
    make(&dir);
    for case in ["waits", "deaf", "deaf, short", "refused", "read ahead"] {
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "viewer::memory_tests::child_that_pages_on", "--nocapture", "--test-threads=1"]).env(STOPPED, format!("{case}|{}", dir.display()));
        let Some(out) = job::limited(&mut run, case) else { continue };
        let (said, errors) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{case}: {}: {said}\n{errors}", out.status);
        println!("{}", said.lines().find(|l| l.starts_with("viewer: ")).unwrap());
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// For the record: opened and turned to at random, 150 times the same, reading ahead, with `DFV_MB` to
/// spend: how long the last asked for takes, and the boxes. (`DFV_PICTURES`: see below.)
#[test]
#[ignore = "takes a minute and prints"]
fn paging_at_random() {
    use super::app_events::key;
    use super::os::{Key, Mods};
    let dir = PathBuf::from(std::env::var_os("DFV_PICTURES").unwrap());
    let mb: u64 = std::env::var("DFV_MB").unwrap().parse().unwrap();
    let job = job::Job::of_this_process();
    assert!(dfv_engine::sys::guard());
    let v = Viewer::open_ahead(dir.join(name(0)), (900, 641));
    v.until_shown(&name(0));
    job.set(Some(job::committed() + (mb << 20)));
    let mut n = 1u64;
    let mut dice = |of: u64| {
        n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (n >> 33) % of
    };
    let (mut times, mut boxes) = (Vec::new(), std::collections::BTreeMap::new());
    // (What was asked while the PC itself had too little for one of these says nothing.)
    let least = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
    let (look, mut short, mut of_last) = (Arc::downgrade(&least), 0, 0);
    std::thread::spawn(move || {
        while let Some(least) = look.upgrade() {
            least.fetch_min(dfv_engine::budget::available_ram(), std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    for _ in 0..150 {
        least.store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
        let (mut asked_at, mut last) = (std::time::Instant::now(), None);
        for _ in 0..=dice(5) {
            asked_at = std::time::Instant::now();
            match dice(4) {
                0 => {
                    let to = dir.join(name(dice(PICTURES.len() as u64) as usize));
                    v.app(|a| a.open_path(to, Trigger::Open));
                }
                1 => drop(key(v.win, Key::PageUp, Mods::default(), false)),
                _ => drop(key(v.win, Key::PageDown, Mods::default(), false)),
            }
            last = v.app(|a| a.pending_path.as_deref().map(super::base_name));
            v.win.run(Duration::from_millis(dice(90)), || false);
        }
        v.until("the answer", |a| a.pending_path.is_none() && a.loaded.is_some() && a.pending_boxes.is_empty() && a.late_boxes.is_empty());
        let (took, asked) = (asked_at.elapsed().as_millis(), v.win.seen(|s| std::mem::take(&mut s.asked)));
        if least.load(std::sync::atomic::Ordering::Relaxed) < 800 << 20 {
            short += 1;
            continue;
        }
        times.push(took);
        // (Those between are opened or passed over as the last one is asked for sooner or later.)
        of_last += i32::from(last.is_some_and(|name| asked.iter().any(|a| format!("{a:?}").contains(&name))));
        for asked in asked {
            *boxes.entry(format!("{asked:?}")).or_insert(0) += 1;
        }
    }
    times.sort_unstable();
    println!();
    println!("random: {mb} MB, {} taken at the end, {short} left out, {} answers, middle {} ms, slowest {:?}, {} boxes, {of_last} for the last asked for", job::committed() >> 20, times.len(), times[times.len() / 2], &times[times.len().saturating_sub(8)..], boxes.values().sum::<i32>());
    boxes.iter().for_each(|(b, n)| println!("  {n} x {b}"));
    job.set(None);
    drop(v);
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
