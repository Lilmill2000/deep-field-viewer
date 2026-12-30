//! A big JPEG saved as a JPEG while it is read (P6-R5x, `export/through.rs`):
//! - its pixels are exactly those of the other road and its size is within 1 % of that one's,
//!   whatever is in the picture and wherever; the same bytes on any number of threads
//!   and at every level of the processor;
//! - below the size from which that is allowed the bytes are the same on both roads;
//! - what can't go this way goes the other: progressive, turned, damaged half-way;
//! - a cancel, and whatever else ends it, leaves nothing; the file may be saved over itself.

use std::ffi::{c_int, c_void};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::Arc;

use dfv_engine::budget::set_cpu_level_cap;
use dfv_engine::export::geometry::View;
use dfv_engine::export::{self, formats, jpeg, Refusal, Request, Road, Saved};
use dfv_engine::{Budget, Store};
use turbojpeg_sys as tj;

#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

/// A little above the size from which this road is taken, and a little below.
const W: usize = 8201;
const H: usize = 6203;
const LESS: usize = 6090;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("dfv-through-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&d).unwrap();
        Folder(d)
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What is in a picture.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Of {
    /// Soft colours, edges and a little noise, all over.
    Photo,
    /// Black with a little noise, and stars.
    Night,
    /// Black on white, in lines, with margins.
    Text,
    /// Nothing above, noise below.
    PlainAbove,
    Noise,
    /// A page of text with one photo.
    PageWithPhoto,
    /// Something on paper that is nearly white, which gets darker outwards.
    Product,
    /// A dark sky with noise, and one busy corner.
    SkyAndCorner,
    /// Stripes as high as each other, plain and busy in turn.
    Bands,
    /// Plain fields of strong colours with black edges, dots on half of them.
    Comic,
    /// Windows side by side, light and dark, with coloured bars and lines of text.
    Screens,
}

fn picture(of: Of, h: usize) -> Vec<u8> {
    let mut px = vec![0u8; W * h * 3];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut chance = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        (x >> 24) as u32
    };
    for (y, row) in px.chunks_exact_mut(W * 3).enumerate() {
        for (x, p) in row.chunks_exact_mut(3).enumerate() {
            let r = chance();
            let soft = |n: usize, by: usize| ((x * by / 16 + y * n / 8) % 510).abs_diff(255) as i32;
            let noise = (r % 9) as i32 - 4;
            let rgb = match of {
                Of::Photo => {
                    let edge = if (x / 97 + y / 61) % 7 == 0 { 60 } else { 0 };
                    [soft(3, 5) + noise - edge, soft(5, 2) + noise, soft(1, 7) + noise + edge]
                }
                Of::Night if r % 5000 == 0 => [230; 3],
                Of::Night => [6 + noise, 5 + noise, 9 + noise],
                Of::Text => {
                    let line = y % 40 < 24 && (300..W - 900).contains(&x) && y > 400 && y + 500 < h;
                    [if line && (x / 5 + (y % 40) / 6 * 7 + (x / 160) * 3) % 4 == 0 { 20 } else { 250 }; 3]
                }
                Of::PlainAbove if y < h / 2 => [120, 160, 210],
                Of::PlainAbove => [soft(3, 5) + (r % 90) as i32, soft(1, 2) + (r / 90 % 90) as i32, 90],
                Of::PageWithPhoto if (1500..4500).contains(&x) && (900..2900).contains(&y) => [soft(3, 5) + noise, soft(5, 2) + noise, soft(1, 7) + noise],
                Of::PageWithPhoto => {
                    let line = y % 90 < 50 && (500..W - 500 - (y / 90 * 677) % 2500).contains(&x) && y > 400 && y + 500 < h && y / 90 % 9 != 0;
                    [if line && (x / 9 + (y % 90) / 12 * 7 + (x / 230) * 3) % 4 == 0 { 15 } else { 255 }; 3]
                }
                Of::Product => {
                    let (dx, dy) = (x.abs_diff(W / 2) as f64 / W as f64, y.abs_diff(h / 2) as f64 / h as f64);
                    let far = dx * dx + dy * dy;
                    if far < 0.03 { [soft(3, 5) + noise, soft(5, 2) + noise, soft(1, 7) + noise] } else { [248 - (22.0 * far) as i32 + (r % 3) as i32; 3] }
                }
                Of::SkyAndCorner if x > 3 * W / 4 && y > 3 * h / 4 => [soft(3, 5) + 4 * noise, soft(5, 2) + 4 * noise, soft(1, 7) + 4 * noise],
                Of::SkyAndCorner => [9 + noise, 8 + noise, 9 + (r / 9 % 9) as i32 - 4],
                Of::Bands if y / 64 % 2 == 0 => [200, 210, 220],
                Of::Bands => [soft(3, 5) + 2 * noise, soft(5, 2) + 2 * noise, soft(1, 7) + 2 * noise],
                Of::Comic => {
                    let (cx, cy) = (x / 430, y / 390);
                    let of = [[250, 210, 20], [220, 30, 40], [20, 90, 200], [255, 255, 255], [40, 170, 80], [245, 150, 170], [20, 20, 30]][(cx * 5 + cy * 3 + cx * cy) % 7];
                    let round = (x % 430).abs_diff(215).pow(2) + (y % 390).abs_diff(195).pow(2);
                    if x % 430 < 7 || y % 390 < 7 || (150 * 150..157 * 157).contains(&round) {
                        [0; 3]
                    } else if (cx + cy) % 2 == 0 && (x % 12).abs_diff(6).pow(2) + (y % 12).abs_diff(6).pow(2) < 11 {
                        of.map(|v| v * 6 / 10)
                    } else {
                        of
                    }
                }
                Of::Screens => {
                    let (wx, wy, dark) = (x % 2050, y % 1550, (x / 2050 + y / 1550) % 3 == 1);
                    let (paper, ink) = if dark { ([30; 3], [212; 3]) } else { ([250, 250, 252], [20; 3]) };
                    let text = (380..1700).contains(&wx) && (100..1400).contains(&wy) && wy % 36 < 20 && (wx / 3 + (wy % 36) / 4 * 5 + (wx / 90) * 3) % 5 < 2;
                    match () {
                        _ if wx < 40 || wy < 40 => [32, 34, 38],
                        _ if wy < 90 => if dark { [50, 50, 52] } else { [0, 103, 192] },
                        _ if wx < 330 && wy % 80 < 60 => if dark { [45, 48, 55] } else { [225, 232, 240] },
                        _ => if text { ink } else { paper },
                    }
                }
                Of::Noise => [(r & 255) as i32, (r >> 8 & 255) as i32, (r >> 16 & 255) as i32],
            };
            for (p, v) in p.iter_mut().zip(rgb) {
                *p = v.clamp(0, 255) as u8;
            }
        }
    }
    px
}

/// A JPEG as others write it: without restart markers, but for `restart`: so many MCUs.
fn others_jpeg(px: &[u8], sampling: tj::TJSAMP, quality: i32, restart: i32, progressive: bool) -> Vec<u8> {
    extern "C" {
        fn tj3Compress8(handle: *mut c_void, from: *const u8, w: c_int, pitch: c_int, h: c_int, format: c_int, to: *mut *mut u8, size: *mut usize) -> c_int;
    }
    // SAFETY: a compressor of its own, rows of `W` pixels, and the buffer TurboJPEG makes, copied and freed.
    unsafe {
        let handle = tj::tj3Init(tj::TJINIT_TJINIT_COMPRESS as c_int);
        for (name, value) in [
            (tj::TJPARAM_TJPARAM_QUALITY, quality),
            (tj::TJPARAM_TJPARAM_SUBSAMP, sampling as c_int),
            (tj::TJPARAM_TJPARAM_RESTARTBLOCKS, restart),
            (tj::TJPARAM_TJPARAM_PROGRESSIVE, progressive as c_int),
        ] {
            assert_eq!(tj::tj3Set(handle, name as c_int, value), 0);
        }
        let (mut out, mut size) = (std::ptr::null_mut(), 0usize);
        let done = tj3Compress8(handle, px.as_ptr(), W as c_int, 0, (px.len() / 3 / W) as c_int, tj::TJPF_TJPF_RGB as c_int, &mut out, &mut size);
        assert_eq!(done, 0);
        let file = std::slice::from_raw_parts(out, size).to_vec();
        tj::tj3Free(out.cast());
        tj::tj3Destroy(handle);
        file
    }
}

fn save(from: &Path, to: &Path, overlap: bool, threads: usize, sampling: (u8, u8), cancel: &AtomicI32) -> Result<Saved, Refusal> {
    save_at(90, from, to, overlap, threads, sampling, cancel)
}

fn save_at(quality: u8, from: &Path, to: &Path, overlap: bool, threads: usize, sampling: (u8, u8), cancel: &AtomicI32) -> Result<Saved, Refusal> {
    let store = Arc::new(Store::open(from, Budget { ram: 64 << 30, workers: threads.max(2) }).unwrap());
    let req = Request { threads, overlap, subsampling: sampling, quality: Some(quality), ..Request::new(formats::save("jpeg").unwrap()) };
    export::save(&store, &req, to, cancel)
}

fn saved(from: &Path, to: &Path, overlap: bool, threads: usize, sampling: (u8, u8)) -> (Road, Vec<u8>) {
    saved_at(90, from, to, overlap, threads, sampling)
}

fn saved_at(quality: u8, from: &Path, to: &Path, overlap: bool, threads: usize, sampling: (u8, u8)) -> (Road, Vec<u8>) {
    let done = save_at(quality, from, to, overlap, threads, sampling, &AtomicI32::new(0)).unwrap();
    let file = fs::read(to).unwrap();
    assert_eq!(done.bytes, file.len() as u64);
    fs::remove_file(to).unwrap();
    (done.phases.road, file)
}

fn pixels(folder: &Folder, file: &[u8]) -> Vec<u8> {
    let path = folder.at("look.jpg");
    fs::write(&path, file).unwrap();
    let store = Arc::new(Store::open(&path, Budget { ram: 64 << 30, workers: 8 }).unwrap());
    let (frame, _) = store.load_frame().unwrap();
    assert_eq!(store.status().warning(), None);
    // SAFETY: the load has ended.
    let all = unsafe { frame.rows_shared() }.to_vec();
    drop((frame, store));
    fs::remove_file(&path).unwrap();
    all
}

/// Both roads, from `file`.
fn both(folder: &Folder, what: &str, file: &[u8], sampling: (u8, u8)) -> Vec<u8> {
    let (road, new) = both_at(90, folder, what, file, sampling);
    assert_eq!(road, Road::Parts, "{what}");
    new
}

/// The same at any quality, and whatever the pieces say. Which road it was, too.
fn both_at(quality: u8, folder: &Folder, what: &str, file: &[u8], sampling: (u8, u8)) -> (Road, Vec<u8>) {
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    fs::write(&from, file).unwrap();
    let (road, old) = saved_at(quality, &from, &to, false, 8, sampling);
    assert_eq!(road, Road::Memory, "{what}");
    let (road, new) = saved_at(quality, &from, &to, true, 2, sampling);
    println!("{what}, {quality}: {} -> {} bytes, {:+.3} %, {road:?}", old.len(), new.len(), 100.0 * (new.len() as f64 / old.len() as f64 - 1.0));
    // (Where the pieces tell too little, every byte is as ever.)
    assert!(road == Road::Parts || (road == Road::Memory && new == old), "{what}, {quality}: {road:?}");
    assert!(new.len() as f64 <= 1.01 * old.len() as f64, "{what}, {quality}: {} bytes, {} on the other road", new.len(), old.len());
    assert!(new == old || pixels(folder, &new) == pixels(folder, &old), "{what}, {quality}: other pixels");
    assert_eq!(folder.names(), ["from.jpg"], "{what}");
    (road, new)
}

#[test]
fn the_same_pixels_and_as_small_whatever_is_in_the_picture() {
    let folder = Folder::new();
    for of in [Of::Photo, Of::Night, Of::Text, Of::PlainAbove, Of::Noise] {
        let px = picture(of, H);
        for (quality, what) in [(92, "fine"), (45, "coarse")] {
            both_at(90, &folder, &format!("{of:?}, {what}"), &others_jpeg(&px, tj::TJSAMP_TJSAMP_420, quality, 0, false), (2, 2));
        }
    }
}

/// Those of which the pieces once told wrongly how much is plain (up to 7 % larger), at every
/// quality, and from the file with most in it and the least.
#[test]
fn as_small_where_plain_and_busy_lie_side_by_side() {
    let folder = Folder::new();
    let mut parts = 0;
    for (of, sampling) in [(Of::PageWithPhoto, (2, 2)), (Of::Product, (2, 2)), (Of::SkyAndCorner, (2, 1)), (Of::Bands, (1, 1))] {
        let px = picture(of, H);
        let file = others_jpeg(&px, tj::TJSAMP_TJSAMP_420, 92, 0, false);
        for quality in [60, 70, 80, 90, 95] {
            parts += usize::from(both_at(quality, &folder, &format!("{of:?}"), &file, sampling).0 == Road::Parts);
        }
    }
    assert!(parts >= 8, "only {parts} of 20 went the new road: it is of little use");
}

/// Strong colours and hard edges, of which much is cut off at black and white: how much, the pieces
/// don't know (up to 2.3 % larger, until what is counted while it is coded had the last word).
#[test]
fn as_small_in_strong_colours() {
    let folder = Folder::new();
    for of in [Of::Comic, Of::Screens] {
        let px = picture(of, H);
        let file = others_jpeg(&px, tj::TJSAMP_TJSAMP_444, 90, 0, false);
        for (quality, sampling) in [(80, (1, 1)), (95, (2, 2)), (95, (2, 1)), (95, (1, 1))] {
            both_at(quality, &folder, &format!("{of:?}, {sampling:?}"), &file, sampling);
        }
    }
}

/// The same on any number of threads where the pieces tell too little, however early they say so.
#[test]
fn what_is_kept_is_written_as_ever_on_any_threads() {
    let folder = Folder::new();
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    // (Of one first saved coarsely the pieces tell too little. The one with restart markers is read by runs.)
    for (of, was, restart) in [(Of::Noise, 45, 0), (Of::Photo, 20, 0), (Of::Photo, 92, 77)] {
        fs::write(&from, others_jpeg(&picture(of, H), tj::TJSAMP_TJSAMP_420, was, restart, false)).unwrap();
        let quality = if restart > 0 { 97 } else { 90 };
        for sampling in [(2, 2), (1, 1)] {
            let (_, old) = saved_at(quality, &from, &to, false, 8, sampling);
            let roads: Vec<Road> = [1, 2, 3, 5, 16].iter().map(|&threads| {
                let (road, new) = saved_at(quality, &from, &to, true, threads, sampling);
                assert!(road == Road::Parts || new == old, "{of:?} of {was}, {sampling:?}, {threads} threads: other bytes");
                road
            }).collect();
            println!("{of:?} of {was}, {sampling:?}: {roads:?}");
            assert!(roads.iter().all(|road| *road == roads[0]));
            assert!(restart == 0 || roads[0] == Road::Memory);
        }
    }
}

/// Another large picture behind the first, as a camera's file with two has it: the tables are the first one's.
#[test]
fn a_second_picture_behind_the_first_changes_nothing() {
    let folder = Folder::new();
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    let one = others_jpeg(&picture(Of::Text, H), tj::TJSAMP_TJSAMP_420, 92, 0, false);
    fs::write(&from, &one).unwrap();
    let alone = saved(&from, &to, true, 4, (2, 2));
    let mut two = one[..2].to_vec();
    two.extend(b"\xFF\xE2\0\x06MPF\0");
    two.extend(&one[2..]);
    two.extend(others_jpeg(&picture(Of::Noise, H), tj::TJSAMP_TJSAMP_420, 92, 0, false));
    fs::write(&from, &two).unwrap();
    let both = saved(&from, &to, true, 4, (2, 2));
    assert_eq!(alone.0, both.0);
    assert!(both.1.len().abs_diff(alone.1.len()) < 1000, "{} bytes, alone {}", both.1.len(), alone.1.len());
}

/// The same where the header says nothing of the second: then the pieces are of both, and by what lies behind
/// them the file was up to 2.8 times as large.
#[test]
fn a_second_picture_that_nothing_tells_of_doesnt_make_it_larger() {
    let folder = Folder::new();
    for (one, was, behind) in [(Of::Product, 20, Of::Photo), (Of::Night, 20, Of::Text), (Of::Photo, 75, Of::Text)] {
        let mut two = others_jpeg(&picture(one, H), tj::TJSAMP_TJSAMP_420, was, 0, false);
        two.extend(others_jpeg(&picture(behind, H), tj::TJSAMP_TJSAMP_420, 95, 0, false));
        let (road, _) = both_at(90, &folder, &format!("{one:?} before {behind:?}"), &two, (2, 2));
        // (Of the others the pieces themselves tell too little.)
        assert!(one != Of::Night || road == Road::Parts, "the pieces are believed no more: another pair is needed here");
    }
}

/// What is counted at the end says that the pieces' tables are wrong, and the picture is coded once more with
/// the old road's: on any threads, with little memory too, and a cancel leaves nothing.
#[test]
fn tables_that_prove_wrong_are_made_anew() {
    let folder = Folder::new();
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    fs::write(&from, others_jpeg(&picture(Of::Comic, H), tj::TJSAMP_TJSAMP_444, 90, 0, false)).unwrap();
    let (_, old) = saved_at(95, &from, &to, false, 8, (1, 1));
    for (ram, threads) in [(64 << 30, 1), (64 << 30, 2), (64 << 30, 5), (64 << 30, 16), (90 << 20, 2), (90 << 20, 8)] {
        let save = |cancel: &AtomicI32| {
            let store = Arc::new(Store::open_to_save(&from, Budget { ram, workers: 8 }, Default::default()).unwrap());
            let req = Request { threads, subsampling: (1, 1), quality: Some(95), ..Request::new(formats::save("jpeg").unwrap()) };
            export::save(&store, &req, &to, cancel)
        };
        let begun = std::time::Instant::now();
        let done = save(&AtomicI32::new(0)).unwrap();
        let took = begun.elapsed();
        assert_eq!((done.phases.road, done.phases.reads), (Road::Parts, 2), "{threads} threads");
        assert!(done.phases.pieces.as_ref().is_some_and(|said| said.starts_with("wrong, ")), "{:?}", done.phases.pieces);
        assert!(fs::read(&to).unwrap() == old, "{threads} threads: other bytes than ever");
        fs::remove_file(&to).unwrap();
        for tenth in [3, 5, 6, 7, 8, 9] {
            let cancel = AtomicI32::new(0);
            let stopped = std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(took * tenth / 10);
                    cancel.store(1, Ordering::Release);
                });
                save(&cancel)
            });
            // (It may have been faster this time.)
            assert!(matches!(stopped, Err(Refusal::Cancelled)) || fs::read(&to).unwrap() == old, "{threads} threads: {stopped:?}");
            let _ = fs::remove_file(&to);
            assert_eq!(folder.names(), ["from.jpg"]);
        }
    }
}

/// Many threads keep what they find while the pieces are asked. Where there is no memory for that, two
/// ask first and keep nothing. (They once gave up, and the old road, which needs more, failed.)
#[test]
fn many_threads_with_little_memory_do_as_two_do() {
    const CHILD: &str = "DFV_THROUGH_LITTLE";
    if let Some(from) = std::env::var_os(CHILD) {
        let from = PathBuf::from(from);
        let job = job::Job::of_this_process();
        job.set(Some(job::committed() + (70 << 20)));
        let done = save(&from, &from.with_file_name("to.jpg"), true, 8, (2, 2), &AtomicI32::new(0));
        job.set(None);
        assert_eq!(done.unwrap().phases.road, Road::Parts);
        return;
    }
    let folder = Folder::new();
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    fs::write(&from, others_jpeg(&picture(Of::Photo, H), tj::TJSAMP_TJSAMP_420, 92, 0, false)).unwrap();
    let mut run = std::process::Command::new(std::env::current_exe().unwrap());
    run.args(["--exact", "many_threads_with_little_memory_do_as_two_do", "--nocapture"]).env(CHILD, &from);
    let Some(out) = job::limited(job::felt(&mut run), "a big JPEG saved with 70 MB") else { return };
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let new = fs::read(&to).unwrap();
    fs::remove_file(&to).unwrap();
    assert!(new == saved(&from, &to, true, 2, (2, 2)).1);
}

#[test]
fn every_kind_of_file_and_the_same_bytes_on_any_threads_at_any_level() {
    let folder = Folder::new();
    let px = picture(Of::Photo, H);
    // (As our own writer has it: a restart marker after each row of MCUs.)
    let ours = folder.at("ours.jpg");
    let view = View { data: &px, stride: W * 3, w: W as u32, h: H as u32 };
    jpeg::write_timed(&ours, &view, 92, (2, 2), None, 300.0, 8, &AtomicI32::new(0), &mut jpeg::Times::default()).unwrap();
    let own = fs::read(&ours).unwrap();
    fs::remove_file(&ours).unwrap();
    let kinds = [
        ("4:2:0", others_jpeg(&px, tj::TJSAMP_TJSAMP_420, 92, 0, false), (2, 2)),
        ("4:2:2 to 4:4:4", others_jpeg(&px, tj::TJSAMP_TJSAMP_422, 90, 0, false), (1, 1)),
        ("4:4:4 to 4:2:2", others_jpeg(&px, tj::TJSAMP_TJSAMP_444, 85, 0, false), (2, 1)),
        ("4:4:0", others_jpeg(&px, tj::TJSAMP_TJSAMP_440, 85, 0, false), (2, 2)),
        ("grey", others_jpeg(&px, tj::TJSAMP_TJSAMP_GRAY, 90, 0, false), (2, 2)),
        ("restarts", others_jpeg(&px, tj::TJSAMP_TJSAMP_420, 90, 77, false), (2, 2)),
        ("ours", own, (2, 2)),
    ];
    for (what, file, sampling) in &kinds {
        let two = both(&folder, what, file, *sampling);
        let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
        for threads in [1, 3, 8, 16] {
            let (road, bytes) = saved(&from, &to, true, threads, *sampling);
            assert_eq!(road, Road::Parts, "{what}, {threads} threads");
            assert!(bytes == two, "{what}: other bytes on {threads} threads");
        }
        for level in 1..=3 {
            let was = set_cpu_level_cap(level);
            let (_, bytes) = saved(&from, &to, true, 2, *sampling);
            set_cpu_level_cap(was);
            assert!(bytes == two, "{what}: other bytes at level {level}");
        }
    }
}

#[test]
fn below_the_size_the_bytes_are_as_ever_and_others_keep_their_road() {
    let folder = Folder::new();
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    let px = picture(Of::Photo, LESS);
    fs::write(&from, others_jpeg(&px, tj::TJSAMP_TJSAMP_420, 92, 0, false)).unwrap();
    let (old, new) = (saved(&from, &to, false, 8, (2, 2)), saved(&from, &to, true, 4, (2, 2)));
    assert_eq!((old.0, new.0), (Road::Memory, Road::Memory));
    assert!(old.1 == new.1);

    let px = picture(Of::Photo, H);
    let plain = others_jpeg(&px, tj::TJSAMP_TJSAMP_420, 92, 0, false);
    let mut turned = plain[..2].to_vec();
    turned.extend(b"\xFF\xE1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
    turned.extend(&plain[2..]);
    for file in [turned, others_jpeg(&px, tj::TJSAMP_TJSAMP_420, 92, 0, true)] {
        fs::write(&from, file).unwrap();
        let (old, new) = (saved(&from, &to, false, 8, (2, 2)), saved(&from, &to, true, 4, (2, 2)));
        assert_ne!(new.0, Road::Parts);
        assert!(old.1 == new.1);
    }
}

/// Where the pieces lie hangs on the scan's length, so bytes behind the picture move them (as a trailer that
/// ends as a JPEG does). At one place in twelve the pieces of an even photo had a few MCUs too many by
/// chance, were refused, and a picture too big for the memory was read twice: 1.6 times as long (P6-R5o).
#[test]
fn wherever_the_pieces_lie_an_even_picture_is_read_once() {
    let folder = Folder::new();
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    // (Bytes with which it was so.)
    for (of, sampling, coarse, behind) in [(Of::Photo, tj::TJSAMP_TJSAMP_444, 90, 35892), (Of::Photo, tj::TJSAMP_TJSAMP_444, 90, 47856), (Of::Noise, tj::TJSAMP_TJSAMP_420, 92, 997)] {
        let mut file = others_jpeg(&picture(of, H), sampling, coarse, 0, false);
        file.resize(file.len() + behind, 0);
        file.extend([0xFF, 0xD9]);
        let what = format!("{of:?}, {behind} bytes behind it");
        let new = both(&folder, &what, &file, (2, 2));
        let store = Arc::new(Store::open_to_save(&from, Budget { ram: 90 << 20, workers: 8 }, Default::default()).unwrap());
        assert!(store.on_disk());
        let req = Request { threads: 2, subsampling: (2, 2), quality: Some(90), ..Request::new(formats::save("jpeg").unwrap()) };
        let done = export::save(&store, &req, &to, &AtomicI32::new(0)).unwrap();
        assert_eq!((done.phases.road, done.phases.reads, done.phases.pieces.as_deref()), (Road::Parts, 1, Some("taken")), "{what}");
        assert!(fs::read(&to).unwrap() == new, "{what}: other bytes with little memory");
        fs::remove_file(&to).unwrap();
    }
}

#[test]
fn where_pieces_tell_too_little_it_is_read_twice_for_the_same_bytes_as_ever() {
    let folder = Folder::new();
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    let px = picture(Of::Photo, H);
    for (restart, sampling) in [(0, (2, 2)), (0, (1, 1)), (2 * W.div_ceil(16) as i32, (2, 1))] {
        fs::write(&from, others_jpeg(&px, tj::TJSAMP_TJSAMP_420, 90, restart, false)).unwrap();
        // (Memory for the picture; none for it, and a scratch file; the same without one.)
        let mut all = Vec::new();
        for (ram, overlap, threads) in [(64 << 30, true, 4), (90 << 20, true, 1), (90 << 20, true, 2), (90 << 20, true, 8)] {
            let store = Arc::new(Store::open_to_save(&from, Budget { ram, workers: 8 }, Default::default()).unwrap());
            assert_eq!(store.on_disk(), ram < 1 << 30);
            let req = Request { threads, overlap, subsampling: sampling, quality: Some(98), ..Request::new(formats::save("jpeg").unwrap()) };
            let done = export::save(&store, &req, &to, &AtomicI32::new(0)).unwrap();
            assert_eq!((done.phases.road, done.phases.reads), if store.on_disk() { (Road::Parts, 2) } else { (Road::Memory, 1) }, "{threads} threads");
            assert!(done.phases.pieces.as_ref().is_some_and(|said| said != "taken"), "{:?}", done.phases.pieces);
            all.push(fs::read(&to).unwrap());
            fs::remove_file(&to).unwrap();
        }
        assert!(all.iter().all(|file| *file == all[0]), "restart {restart}, {sampling:?}");
        assert_eq!(folder.names(), ["from.jpg"]);
    }
}

#[test]
fn a_file_damaged_half_way_is_saved_as_ever() {
    let folder = Folder::new();
    let (from, to) = (folder.at("from.jpg"), folder.at("to.jpg"));
    let whole = others_jpeg(&picture(Of::Photo, H), tj::TJSAMP_TJSAMP_420, 92, 0, false);
    let half = whole.len() / 2;
    let mut garbage = whole.clone();
    garbage[half..half + 4000].iter_mut().enumerate().for_each(|(i, b)| *b = (i * 7919 >> 3) as u8 & 0x7F);
    let mut marked = whole.clone();
    marked[half..half + 2].copy_from_slice(&[0xFF, 0xC4]);
    for (what, file) in [("cut", whole[..half].to_vec()), ("garbage", garbage), ("a marker", marked)] {
        fs::write(&from, &file).unwrap();
        let mut all = Vec::new();
        for overlap in [false, true] {
            let done = save(&from, &to, overlap, 2, (2, 2), &AtomicI32::new(0));
            all.push(done.map(|_| fs::read(&to).unwrap()).map_err(|e| format!("{e:?}")));
            let _ = fs::remove_file(&to);
            assert_eq!(folder.names(), ["from.jpg"], "{what}");
        }
        match (&all[0], &all[1]) {
            (Ok(old), Ok(new)) => assert!(pixels(&folder, old) == pixels(&folder, new), "{what}: other pixels"),
            (old, new) => assert_eq!(old.as_ref().err(), new.as_ref().err(), "{what}"),
        }
    }
}

#[test]
fn a_cancel_leaves_nothing_and_a_file_can_be_saved_over_itself() {
    let folder = Folder::new();
    let from = folder.at("from.jpg");
    let file = others_jpeg(&picture(Of::Noise, H), tj::TJSAMP_TJSAMP_420, 92, 0, false);
    fs::write(&from, &file).unwrap();
    // (At 97 no piece is asked: all is kept, and written at the end. It is stopped then, or while it is read.)
    for (quality, threads, after) in [(90, 1, None), (90, 2, None), (90, 8, None), (97, 2, None), (97, 8, None), (97, 2, Some(40)), (90, 8, Some(5)), (90, 8, Some(30))] {
        let what = format!("quality {quality}, {threads} threads, {after:?} ms");
        // Over an old file, which stays.
        let to = folder.at("to.jpg");
        fs::write(&to, b"old").unwrap();
        let (cancel, done) = (AtomicI32::new(0), AtomicBool::new(false));
        let stopped = std::thread::scope(|s| {
            s.spawn(|| {
                let written = || fs::read_dir(&folder.0).unwrap().flatten().any(|e| e.path().extension().is_some_and(|x| x == "part") && fs::metadata(e.path()).is_ok_and(|m| m.len() > 1 << 20));
                match after {
                    Some(ms) => std::thread::sleep(std::time::Duration::from_millis(ms)),
                    None => while !done.load(Ordering::Acquire) && !written() {
                        std::hint::spin_loop();
                    },
                }
                cancel.store(1, Ordering::Release);
            });
            let stopped = save_at(quality, &from, &to, true, threads, (2, 2), &cancel);
            done.store(true, Ordering::Release);
            stopped
        });
        assert!(matches!(stopped, Err(Refusal::Cancelled)), "{what}: {stopped:?}");
        assert_eq!(fs::read(&to).unwrap(), b"old");
        fs::remove_file(&to).unwrap();
        assert_eq!(folder.names(), ["from.jpg"], "{what}");
    }
    let (_, elsewhere) = saved(&from, &folder.at("to.jpg"), true, 2, (2, 2));
    let done = save(&from, &from, true, 2, (2, 2), &AtomicI32::new(0)).unwrap();
    assert_eq!(done.phases.road, Road::Parts);
    assert!(fs::read(&from).unwrap() == elsewhere);
    assert_eq!(folder.names(), ["from.jpg"]);
}
