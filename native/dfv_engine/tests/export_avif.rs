//! The AVIF writer (PHASE5_DESIGN 5.2, P5-11): the frame is what libaom
//! writes when it does everything itself, byte for byte, with any number of
//! threads, of photos and of screens; the boxes round it, read back; several
//! at once; every request for memory refused once; memory that runs out.
//! `tests_native/test_convert_avif.py` holds the files against Python's,
//! `export_cancel.rs` cancels it.

mod common;
#[path = "common/tries.rs"]
mod tries;
#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

use std::ffi::c_int;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::fixture::{load, PLENTY};
use dfv_engine::clib::aom::{self, *};
use dfv_engine::export::avif::{self, Settings};
use dfv_engine::export::geometry::View;
use dfv_engine::export::webp::Tags;
use dfv_engine::export::Refusal;
use dfv_engine::isobmff::Heif;
use dfv_engine::meta::Meta;
use dfv_engine::ErrorKind;

struct Noise(u32);

impl Noise {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

/// A smooth picture with `noise` levels of noise, `w` x `h`; one half of it
/// flat when `noise` is odd.
fn picture(w: usize, h: usize, noise: u32) -> Vec<u8> {
    let mut x = Noise(0x9E37_79B9 ^ (w * 7919 + h) as u32);
    let mut px = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let n = if noise == 0 || (noise % 2 == 1 && col < w / 2) { 0 } else { x.next() % noise };
            px.extend([col * 200 / w, row * 200 / h, (col + row) * 200 / (w + h)].map(|v| (v as u32 + n).min(255) as u8));
        }
    }
    px
}

/// Something like text: small dark shapes on white, in `soft` greys at their
/// edges, and in colour below the middle.
fn screen(w: usize, h: usize, soft: bool) -> Vec<u8> {
    let mut px = Vec::with_capacity(w * h * 3);
    for row in 0..h {
        for col in 0..w {
            let glyph = (col / 9 * 31 + row / 14 * 17) % 5;
            let (x, y) = (col % 9, row % 14);
            let ink = y < 9 && x < 6 && (x == glyph || y == glyph + 2 || (glyph == 4 && x == y));
            let edge = soft && y < 9 && x < 7 && (x == glyph + 1 || y == glyph + 3);
            let v = if ink { 20 } else if edge { 90 + (x * 20) as u8 } else { 255 };
            px.extend(if row > h / 2 { [v, v / 2 + 90, 255 - v / 3] } else { [v; 3] });
        }
    }
    px
}

fn folder(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dfv-export-avif-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// As `dfv_app` has it (main.rs): what is small and refused is answered from what is held
/// back. (On Windows on Arm the C libraries take from the same heap as Rust, and empty it;
/// GitHub, 2026-12-29: 288 and 600 bytes were refused, which ended the child. Linux and
/// macOS: `job`.)
#[cfg(windows)]
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const TAGS: Tags = Tags { icc: None, ppi: 96.0, meta: &Meta::NONE };

fn view(px: &[u8], w: usize) -> View<'_> {
    View { data: px, stride: w * 3, w: w as u32, h: (px.len() / 3 / w) as u32 }
}

fn write(to: &Path, px: &[u8], w: usize, settings: Settings, threads: usize) -> Result<Vec<u8>, Refusal> {
    avif::write(to, &view(px, w), settings, TAGS, threads, &AtomicI32::new(0))?;
    Ok(std::fs::read(to).unwrap())
}

/// libaom's own frame: planes made here, and none of the writer's help, which
/// only comes to a thread that has a picture of its own under way.
fn reference(px: &[u8], w: usize, s: Settings, tiles: (c_int, c_int)) -> Vec<u8> {
    let h = px.len() / 3 / w;
    let mut planes = vec![0u8; 3 * w * h];
    for (i, c) in px.chunks_exact(3).enumerate() {
        let [r, g, b] = [c[0], c[1], c[2]].map(f32::from);
        let near = |v: f32| ((v + 0.5) as i32).clamp(0, 255) as u8;
        let yuv = if s.lossless {
            [c[1], c[2], c[0]]
        } else {
            [
                near(r * 0.299 + g * (1.0 - 0.299 - 0.114) + b * 0.114),
                near(r * -0.168735 + g * -0.331264 + b * 0.5 + 128.0),
                near(r * 0.5 + g * -0.418688 + b * -0.081312 + 128.0),
            ]
        };
        for (p, v) in yuv.into_iter().enumerate() {
            planes[p * w * h + i] = v;
        }
    }
    let ll = s.lossless as c_int;
    let sets = [
        (SET_CPUUSED, s.speed),
        (SET_CQ_LEVEL, s.cq_level),
        (SET_ROW_MT, 1),
        (SET_TILE_COLUMNS, tiles.0),
        (SET_TILE_ROWS, tiles.1),
        (SET_COLOR_RANGE, 1),
        (SET_CHROMA_SAMPLE_POSITION, 2),
        (SET_COLOR_PRIMARIES, 1),
        (SET_MATRIX_COEFFICIENTS, if s.lossless { 0 } else { 6 }),
        (SET_TRANSFER_CHARACTERISTICS, 13),
        (SET_TUNING, if s.lossless { TUNE_SSIM } else { TUNE_IQ }),
        (SET_LOSSLESS, ll),
        (SET_SKIP_POSTPROC_FILTERING, 1),
        (SET_ENABLE_INTRABC, 0),
    ];
    // SAFETY: the calls in the order aom_encoder.h gives; every status checked.
    unsafe {
        let iface = aom::aom_codec_av1_cx();
        let mut cfg: EncoderConfig = std::mem::zeroed();
        assert_eq!(aom_codec_enc_config_default(iface, &mut cfg, USAGE_ALL_INTRA), 0);
        (cfg.g_w, cfg.g_h, cfg.g_threads, cfg.g_limit, cfg.g_lag_in_frames) = (w as u32, h as u32, 4, 1, 0);
        (cfg.g_profile, cfg.rc_end_usage, cfg.kf_mode, cfg.kf_max_dist) = (1, RC_Q, 0, 0);
        (cfg.rc_min_quantizer, cfg.rc_max_quantizer, cfg.g_timebase) = (0, if s.lossless { 0 } else { 63 }, [1, 25]);
        let mut enc = Box::new(std::mem::zeroed::<Codec>());
        assert_eq!(aom_codec_enc_init_ver(&mut *enc, iface, &cfg, 0, ENCODER_ABI), 0);
        for (id, v) in sets {
            assert_eq!(aom_codec_control(&mut *enc, id, v), 0, "control {id}");
        }
        let img = aom_img_alloc(null_mut(), FMT_I444, w as u32, h as u32, 32);
        for p in 0..3 {
            for y in 0..h {
                let to = (*img).planes[p].add(y * (*img).stride[p] as usize);
                std::ptr::copy_nonoverlapping(planes.as_ptr().add((p * h + y) * w), to, w);
            }
        }
        assert_eq!(aom_codec_encode(&mut *enc, img, 0, 1, 0), 0);
        let (mut it, mut out) = (null(), Vec::new());
        while let Some(p) = aom_codec_get_cx_data(&mut *enc, &mut it).as_ref() {
            if p.kind == PACKET_FRAME {
                out.extend_from_slice(std::slice::from_raw_parts(p.frame.buf as *const u8, p.frame.sz));
            }
        }
        aom_img_free(img);
        assert_eq!(aom_codec_destroy(&mut *enc), 0);
        out
    }
}

fn same_as_libaom(px: &[u8], w: usize, quality: i64, lossless: bool, tiles: (c_int, c_int), threads: &[usize], d: &Path) {
    let settings = Settings::new(quality, lossless);
    let what = format!("{w} x {}, {settings:?}", px.len() / 3 / w);
    let mut first = None;
    for &n in threads {
        let file = write(&d.join("n"), px, w, settings, n).unwrap();
        // (After the first save, so that libaom's workers are the writer's:
        // the same in any order.)
        let want = first.get_or_insert_with(|| reference(px, w, settings, tiles));
        let heif = Heif::parse_avif(&file).unwrap();
        assert!(heif.item_data(1).unwrap() == *want, "{what}, {n} threads: not libaom's bytes");
    }
    if lossless {
        let (_, got, _) = load(&d.join("n"), PLENTY).unwrap();
        assert!(got == px, "{what}: not the pixels that were saved");
    }
}

/// Of sizes round the blocks' (8, 16 and 64), photos and screens.
#[test]
fn the_frame_is_libaom_s() {
    let d = folder("frame");
    let sizes = [(1, 1), (2, 3), (8, 8), (15, 17), (16, 16), (64, 64), (65, 63), (33, 700), (700, 33), (129, 257)];
    for (w, h) in sizes {
        for (px, lossless) in [(picture(w, h, 0), false), (picture(w, h, 9), false), (picture(w, h, 40), true), (screen(w, h, true), false)] {
            same_as_libaom(&px, w, 90, lossless, (0, 0), &[1, 3, 8], &d);
        }
    }
    for quality in [1, 50, 100] {
        same_as_libaom(&picture(333, 222, 9), 333, quality, false, (0, 0), &[1, 8], &d);
    }
    // What decides between a photo and a screen, on either side of it.
    let (w, h) = (640, 400);
    for soft in [false, true] {
        let text = screen(w, h, soft);
        for part in [1, 2, 4, 6, 8, 10, 12, 20] {
            let mut px = picture(w, h, 30);
            px[..text.len() / part].copy_from_slice(&text[..text.len() / part]);
            for lossless in [false, true] {
                same_as_libaom(&px, w, 90, lossless, (1, 0), &[8], &d);
            }
        }
    }
    // Several tiles.
    same_as_libaom(&picture(1500, 1100, 9), 1500, 90, false, (2, 1), &[1, 2, 8], &d);
    same_as_libaom(&picture(1100, 1500, 9), 1100, 90, true, (1, 2), &[2, 8], &d);
    same_as_libaom(&picture(2600, 1700, 9), 2600, 90, false, (3, 2), &[1, 8], &d);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_crop_is_read_in_place_and_the_boxes_hold_what_they_should() {
    let d = folder("crop");
    let (w, h) = (1000, 900);
    let px = picture(w, h, 9);
    let (x0, y0, cw, ch) = (131, 77, 501, 700);
    let copied: Vec<u8> = (y0..y0 + ch).flat_map(|y| px[(y * w + x0) * 3..][..cw * 3].iter().copied()).collect();
    for lossless in [false, true] {
        let settings = Settings::new(90, lossless);
        let crop = View { data: &px[(y0 * w + x0) * 3..], stride: w * 3, w: cw as u32, h: ch as u32 };
        let tags = Tags { icc: (!lossless).then_some(&[7; 301]), ppi: 300.0, meta: &Meta::NONE };
        avif::write(&d.join("crop"), &crop, settings, tags, 8, &AtomicI32::new(0)).unwrap();
        let file = std::fs::read(d.join("crop")).unwrap();
        let plain = write(&d.join("copy"), &copied, cw, settings, 8).unwrap();
        let (a, b) = (Heif::parse_avif(&file).unwrap(), Heif::parse_avif(&plain).unwrap());
        assert!(a.item_data(1).unwrap() == b.item_data(1).unwrap());
        assert_eq!((a.ispe(1), a.pixi(1)), (Some((cw as u32, ch as u32)), Some(&[8u8, 8, 8][..])));
        assert_eq!((a.icc(1), a.nclx(1).is_none()), (tags.icc, !lossless));
        assert_eq!(b.nclx(1).map(|n| (n.primaries, n.transfer, n.matrix, n.full_range)), Some((1, 13, if lossless { 0 } else { 6 }, true)));
        let exif = a.item_data(2).unwrap();
        assert!(exif.len() == 190 && exif.starts_with(b"\0\0\0\x06Exif\0\0II*\0"));
        // 300 ppi, over 1000.
        assert!(exif.windows(8).any(|w| w == [&300_000u32.to_le_bytes()[..], &1000u32.to_le_bytes()].concat()));
        let (store, _, _) = load(&d.join("copy"), PLENTY).unwrap();
        assert_eq!((store.header().width, store.header().height), (cw as u32, ch as u32));
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn several_at_once() {
    let d = folder("many");
    let (w, h) = (700, 500);
    let px = picture(w, h, 9);
    let want = write(&d.join("want"), &px, w, Settings::new(90, false), 8).unwrap();
    std::thread::scope(|s| {
        for i in 0..4 {
            let (d, px, want) = (&d, &px, &want);
            s.spawn(move || {
                for _ in 0..8 {
                    assert!(&write(&d.join(i.to_string()), px, w, Settings::new(90, false), 8).unwrap() == want);
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&d);
}

/// A cancel at any moment of an encode ends it soon (0.1 s where the PC is
/// free; seconds are allowed on one that isn't), and leaves no file.
#[test]
fn cancelled_at_any_moment() {
    let (w, h) = (2600usize, 1700usize);
    let px = picture(w, h, 24);
    let d = folder("moments");
    let to = d.join("a.avif.part");
    for (lossless, threads) in [(false, 1), (false, 8), (true, 4)] {
        let run = |cancel: &AtomicI32| {
            avif::write(&to, &view(&px, w), Settings::new(90, lossless), Tags { icc: None, ppi: 96.0, meta: &Meta::NONE }, threads, cancel)
        };
        // (The moments go by the time a whole one takes, measured in the same try.)
        tries::tried(&format!("lossless {lossless}, {threads} threads"), threads, || {
            let start = Instant::now();
            run(&AtomicI32::new(0)).unwrap();
            let whole = start.elapsed();
            std::fs::remove_file(&to).unwrap();
            let (mut stopped, mut longest) = (0, Duration::ZERO);
            for i in 0..10 {
                let cancel = AtomicI32::new(0);
                let (r, late) = std::thread::scope(|s| {
                    let at = s.spawn(|| {
                        std::thread::sleep(whole * i / 10);
                        cancel.store(1, Ordering::Relaxed);
                        Instant::now()
                    });
                    let r = run(&cancel);
                    (r, Instant::now().saturating_duration_since(at.join().unwrap()))
                });
                match r {
                    Ok(()) => std::fs::remove_file(&to).unwrap(),
                    Err(Refusal::Cancelled) => {
                        stopped += 1;
                        longest = longest.max(late);
                        assert!(!to.exists());
                    }
                    Err(e) => panic!("{e:?}"),
                }
            }
            let said = format!("stopped {stopped} times of 10, {longest:?} late");
            match longest.as_secs_f64() < 3.0 {
                true if stopped >= 5 => Ok(()),
                true => Err(tries::raced(said)),
                false => Err(said.into()),
            }
        });
    }
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_folder_that_is_not_there_is_an_io_error() {
    let gone = std::env::temp_dir().join("dfv-export-avif-not-there").join("a.avif");
    assert!(matches!(write(&gone, &picture(9, 9, 0), 9, Settings::new(90, false), 1), Err(Refusal::Words(e)) if e.kind == ErrorKind::FileNotFound));
}

const CHILD: &str = "DFV_TEST_EXPORT_AVIF_CHILD";

/// The request that is refused, and how many there were.
static REFUSED: AtomicUsize = AtomicUsize::new(usize::MAX);
static ASKED: AtomicUsize = AtomicUsize::new(0);

extern "C" fn all_but_one(_size: usize) -> bool {
    ASKED.fetch_add(1, Ordering::Relaxed) != REFUSED.load(Ordering::Relaxed)
}

/// Run only as a child of the test below: one request for memory after the
/// other is refused, each in an encode of its own.
/// What the process has, without the free pieces in its heaps: 16 to 25 MB of the C library's
/// stayed there after a few of the refusals on a busy PC, in one of ten runs, while 0.1 MB in
/// 29 blocks was in use. That is nothing left behind, and never went away by waiting (P6-L9).
fn in_use() -> u64 {
    job::held().saturating_sub(job::free_in_heaps())
}

#[test]
fn refusals_child() {
    if std::env::var_os(CHILD).is_none_or(|v| v != "refusals") {
        return;
    }
    let d = folder("refusals");
    let part = d.join("a.part");
    for (lossless, threads, (w, h)) in [(false, 1, (200, 130)), (false, 8, (600, 500)), (true, 8, (300, 260))] {
        let (settings, px) = (Settings::new(90, lossless), picture(w, h, 9));
        // SAFETY: only sets whom to ask; the writer sets its own once, before.
        unsafe { dfv_aom_set_room(None) };
        let want = write(&part, &px, w, settings, threads).unwrap();
        unsafe { dfv_aom_set_room(Some(all_but_one)) };
        ASKED.store(0, Ordering::Relaxed);
        write(&part, &px, w, settings, threads).unwrap();
        let all = ASKED.load(Ordering::Relaxed);
        let held = in_use();
        let (mut errors, mut well) = (0, 0);
        // All of the first, which are the big ones, then some, and the last: of
        // those libaom says only that something went wrong.
        for n in (0..all).filter(|&n| n < 500 || n + 10 >= all || n % (all / 300).max(1) == 0) {
            REFUSED.store(n, Ordering::Relaxed);
            ASKED.store(0, Ordering::Relaxed);
            match write(&part, &px, w, settings, threads) {
                Ok(file) => {
                    assert!(file == want, "{settings:?}: another file without request {n}");
                    well += 1;
                }
                Err(Refusal::Words(e)) => {
                    assert_eq!(e.kind, ErrorKind::Memory, "{settings:?}, without request {n} of {all}: {e:?}");
                    assert!(!part.exists());
                    errors += 1;
                }
                Err(e) => panic!("{settings:?}, without request {n}: {e:?}"),
            }
        }
        REFUSED.store(usize::MAX, Ordering::Relaxed);
        let left = tries::settled(held + (20 << 20) - 1, in_use).saturating_sub(held);
        println!("{settings:?}, {threads} threads: {all} requests; {errors} errors, {well} well without; {} KB left behind", left >> 10);
        assert!(left < 20 << 20);
    }
    let _ = std::fs::remove_dir_all(&d);
    println!("child ok");
}

/// Run only as a child: saved with more and more memory to spare.
/// (`tests_native/test_low_memory_webp_avif.py` does it with the program
/// itself, a new process each time.)
#[test]
fn low_memory_child() {
    if std::env::var_os(CHILD).is_none_or(|v| v != "memory") {
        return;
    }
    const MB: u64 = 1 << 20;
    dfv_engine::sys::guard();
    let d = folder("memory");
    let job = job::Job::of_this_process();
    let part = d.join("a.part");
    for (lossless, threads, (w, h)) in [(false, 1, (1100, 900)), (false, 8, (2000, 1500)), (true, 8, (1100, 900))] {
        let (settings, px) = (Settings::new(90, lossless), picture(w, h, 9));
        let want = write(&part, &px, w, settings, threads).unwrap();
        let (start, held) = (job::committed(), in_use());
        let (mut spare, mut errors, mut good) = (0, 0, 0);
        while good < 3 {
            assert!(spare < 1500 * MB, "{settings:?}: still an error with {} MB to spare", spare / MB);
            job.set(Some(start + spare));
            let got = avif::write(&part, &view(&px, w), settings, TAGS, threads, &AtomicI32::new(0));
            job.set(None);
            match got {
                Ok(()) => {
                    assert!(std::fs::read(&part).unwrap() == want, "{settings:?}: another file with little memory");
                    good += 1;
                }
                Err(Refusal::Words(e)) => {
                    assert_eq!(e.kind, ErrorKind::Memory, "{settings:?}, {} MB to spare: {e:?}", spare / MB);
                    assert!(!part.exists(), "{settings:?}: the .part stayed");
                    (errors, good) = (errors + 1, 0);
                }
                Err(other) => panic!("{settings:?}, {} MB to spare: {other:?}", spare / MB),
            }
            spare += 4 * MB;
        }
        let left = tries::settled(held + 20 * MB - 1, in_use).saturating_sub(held);
        println!("{settings:?}, {threads} threads: {errors} errors, then well with {} MB to spare; {} KB left behind", spare / MB, left >> 10);
        assert!(errors > 5 && left < 20 * MB, "{errors} errors, {} MB left behind", left / MB);
    }
    let _ = std::fs::remove_dir_all(&d);
    println!("child ok");
}

fn child(test: &str, which: &str) {
    let out = job::felt(&mut Command::new(std::env::current_exe().unwrap()))
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, which)
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "the child failed ({}):\n{text}", out.status);
}

#[test]
fn any_request_for_memory_may_be_refused() {
    child("refusals_child", "refusals");
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS holds no process to a limit")]
fn memory_that_runs_out_is_an_error_not_an_abort() {
    child("low_memory_child", "memory");
}
