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
