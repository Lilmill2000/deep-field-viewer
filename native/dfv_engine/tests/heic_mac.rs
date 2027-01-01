//! HEIC by macOS' own HEVC decoder (`small/videotoolbox.rs`, P6-N3e): that it is the one
//! that reads them, with the very pixels Windows' decoder gives; that ImageIO still
//! reads what it can't; and that nothing is left behind. Written without a Mac: it
//! runs on GitHub's. On Windows only the table of pixels is looked at, against
//! Windows' decoder, which it is from.
//!
//! A test binary of its own: it counts what the whole process holds.
#![cfg(any(windows, target_os = "macos"))]

#[path = "common/tiles.rs"]
mod tiles;

use std::sync::atomic::{AtomicU32, Ordering};

use dfv_engine::small::heif::heic_own;
use dfv_engine::{Budget, ErrorKind, Store};

macro_rules! file {
    ($name:literal) => {
        include_bytes!(concat!("heic_streams/", $name))
    };
}

fn fnv(px: &[u8]) -> u64 {
    px.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

/// A picture: its name, its file, whether `heic_any.rs` reads it (else `heic.rs`), and what those
/// make of it with Windows' decoder (2026-12-28; HEVC leaves no decoder a choice). That is what the program shows on
/// Windows, too, but for the 8 bits "from an odd row": there Windows' codec shows them, up to 30 levels otherwise, as it
/// shows all of 8 bits that `heic.rs` leaves out.
struct Known(&'static str, Vec<u8>, bool, (usize, usize), u64);

fn known() -> Vec<Known> {
    let made = |file: &[u8], size, props: &[Vec<u8>]| tiles::repeated(file, size, props);
    // (Cut tiles at the right and lower edge, a crop from an even or an odd row, which `heic.rs` leaves
    // to others, a turn and a mirror.)
    let [even, props] = [205, 203].map(|h| [tiles::clap(301, h), tiles::irot(1), tiles::imir(0)]);
    vec![
        Known("plain", file!("plain.heic").to_vec(), false, (128, 96), 0x721a_472b_4c20_68c6),
        Known("tiles", file!("tiles.heic").to_vec(), false, (128, 96), 0x1812_b768_c143_0b0e),
        Known("wide", file!("wide.heic").to_vec(), false, (256, 256), 0x4cbb_c9fd_a782_1897),
        Known("10 bits", file!("deep.heic").to_vec(), true, (128, 96), 0x502f_e51e_1c8d_58ea),
        Known("wide, 10 bits", file!("wide_deep.heic").to_vec(), true, (256, 256), 0x1b30_acfd_311b_c292),
        Known("a film's first picture", file!("two.heics").to_vec(), true, (128, 96), 0x10ce_450b_cb10_bab9),
        Known("tiles cut at the edges", made(file!("tiles.heic"), (333, 217), &[]), false, (333, 217), 0x63dc_5a9d_fa61_dff8),
        Known("tiles cropped and turned", made(file!("tiles.heic"), (333, 217), &even), false, (205, 301), 0x7817_15de_50c4_00e1),
        Known("tiles cropped from an odd row", made(file!("tiles.heic"), (333, 217), &props), true, (203, 301), 0x0671_d647_937c_c64a),
        Known("tiles of 10 bits, cropped and turned", made(file!("deep.heic"), (333, 217), &props), true, (203, 301), 0xea9d_8b08_b030_f7d5),
    ]
}

/// How a file was damaged: some bytes are others, some are missing, or a tile's stream
/// ends too soon though every length in the file agrees with that.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Harm {
    Changed,
    Cut,
    Short,
}

/// Damaged files, the same ones each time, and which of `known` each was.
fn damaged() -> Vec<(Vec<u8>, Harm, usize)> {
    let whole = [(0, &file!("plain.heic")[..]), (1, file!("tiles.heic")), (3, file!("deep.heic")), (2, file!("wide.heic"))];
    let mut n = 77u32;
    let mut random = |below: usize| {
        n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (n >> 8) as usize % below
    };
    let mut all = Vec::new();
    for i in 0..160 {
        let (which, file) = whole[i % whole.len()];
        let mut file = file.to_vec();
        let len = file.len();
        let harm = match random(4) {
            0 => {
                file[random(900.min(len))] = random(256) as u8;
                Harm::Changed
            }
            1 => {
                (0..1 + random(8)).for_each(|_| file[len / 2 + random(len - len / 2)] ^= 1 << random(8));
                Harm::Changed
            }
            2 => {
                file.truncate(random(len));
                Harm::Cut
            }
            _ => {
                let at = random(len);
                file.drain(at..len.min(at + 1 + random(200)));
                Harm::Cut
            }
        };
        all.push((file, harm, which));
    }
    for (which, file) in whole {
        for part in [2, 3, 10] {
            all.push((shortened(file, part), Harm::Short, which));
        }
    }
    all
}

/// `file` without the last 1/`part` of its last coded picture, whose lengths, the item's and its
/// last NAL unit's, say so.
fn shortened(file: &[u8], part: usize) -> Vec<u8> {
    let boxes = dfv_engine::isobmff::Heif::parse(file).unwrap();
    let main = boxes.primary.unwrap();
    let last = boxes.references_from(b"dimg", main).last().copied().unwrap_or(main);
    let data = boxes.item_data(last).unwrap();
    let less = data.len() / part;
    let at = file.windows(data.len()).rposition(|w| w == &data[..]).unwrap();
    let mut nal = 0;
    loop {
        let next = nal + 4 + u32::from_be_bytes(data[nal..nal + 4].try_into().unwrap()) as usize;
        if next == data.len() {
            break;
        }
        nal = next;
    }
    assert!(data.len() - nal > less + 8, "it is in several");
    let mut out = file.to_vec();
    let long = (data.len() - nal - 4 - less) as u32;
    out[at + nal..][..4].copy_from_slice(&long.to_be_bytes());
    // (`iloc` has the length behind the place, both of 4 bytes.)
    let place = [&(at as u32).to_be_bytes()[..], &(data.len() as u32).to_be_bytes()].concat();
    let to = out.windows(8).position(|w| w == &place[..]).expect("where the item lies");
    out[to + 4..][..4].copy_from_slice(&((data.len() - less) as u32).to_be_bytes());
    out
}

/// The file as the program opens it: who was to read it when it was opened and who did, its size and pixels.
#[cfg_attr(windows, allow(dead_code))]
struct Read {
    planned: String,
    how: String,
    size: (usize, usize),
    px: Vec<u8>,
}

fn path(name: &str, file: &[u8]) -> std::path::PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let path = std::env::temp_dir().join(format!("dfv-heic-mac-{}-{}-{name}.heic", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&path, file).unwrap();
    path
}

fn load(file: &[u8], workers: usize) -> Result<Read, dfv_engine::Error> {
    let path = path("a", file);
    let got = Store::open(&path, Budget { ram: 4 << 30, workers }).and_then(|store| {
        let (mut frame, outcome) = store.load_frame()?;
        let h = store.header();
        Ok(Read { planned: h.how.clone(), how: outcome.how, size: (h.width as usize, h.height as usize), px: frame.rows().to_vec() })
    });
    let _ = std::fs::remove_file(&path);
    got
}

/// What is said of a file that nobody can read is for whoever sees it: no inner words. ("unidentified" is what the engine
/// says between its readers of a file that is none of them's.)
fn in_words(e: &dfv_engine::Error) -> bool {
    !e.reason.is_empty() && (e.kind != ErrorKind::Internal || e.reason == "unidentified")
}

/// The most levels between two pictures of one size.
#[cfg(target_os = "macos")]
fn apart(a: &[u8], b: &[u8]) -> u8 {
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0)
}

/// How long each damaged file took, and in what. On GitHub's Intel Macs a test of them hadn't ended after 900 s (2026-12-29),
/// and nothing told where the time went: so the slowest are named, and a test stops when they have had their time.
/// (File 169 is why: ImageIO never answers for it there. Since P6-N3h it ends in words after the 10 s that a picture gets which
/// VideoToolbox has found damaged; while it hangs, ImageIO isn't asked for the damaged ones after it.)
struct Slow(std::time::Instant, Vec<(std::time::Duration, String)>);

impl Slow {
    fn new() -> Slow {
        Slow(std::time::Instant::now(), Vec::new())
    }

    /// `work`, timed.
    fn timed<T>(&mut self, i: usize, harm: &Harm, what: &str, work: impl FnOnce() -> T) -> T {
        let began = std::time::Instant::now();
        #[cfg(target_os = "macos")]
        let _in_time = mac::InTime::new(format!("{i}, {harm:?}, {what}"));
        let got = work();
        self.1.push((began.elapsed(), format!("{i}, {harm:?}, {what}")));
        assert!(self.0.elapsed().as_secs() < 300, "after file {i} no time is left; {}", self.told());
        got
    }

    fn told(&self) -> String {
        let mut all: Vec<_> = self.1.iter().collect();
        all.sort_by_key(|t| std::cmp::Reverse(t.0));
        let of = |what: &str| all.iter().filter(|t| t.1.ends_with(what)).map(|t| t.0).sum::<std::time::Duration>();
        format!("in all {:?} opened as the program does, {:?} by our road alone, {:?} by ImageIO alone; the slowest: {:#?}", of("opened"), of("our road"), of("ImageIO"), &all[..all.len().min(24)])
    }
}

/// Files with bytes missing never get as far as a decoder of ours, whichever: nothing is put together from
/// what is left. And whatever the harm, a refusal is in words.
#[test]
fn cut_files_are_no_pictures_of_ours() {
    #[cfg(target_os = "macos")]
    let _one = mac::one();
    let mut slow = Slow::new();
    for (i, (file, harm, _)) in damaged().iter().enumerate() {
        if *harm == Harm::Cut {
            for any in [false, true] {
                assert!(!matches!(slow.timed(i, harm, "our road", || heic_own(file, 2, any)), Some(Ok(_))), "{i}: a picture of a cut file");
            }
        }
        if let Err(e) = slow.timed(i, harm, "opened", || load(file, 2)) {
            assert!(in_words(&e), "{i}: {e:?}");
        }
    }
    println!("told: {}", slow.told());
}

/// The pixels of every kind of picture its decoder takes.
#[test]
fn every_picture_is_windows() {
    #[cfg(windows)]
    let there = !dfv_engine::small::hevc_decoder::roads(&[dfv_engine::small::hevc_decoder::Format::PLAIN]).is_empty() && heic_own(file!("plain.heic"), 1, false).unwrap().is_ok();
    #[cfg(target_os = "macos")]
    let _one = mac::one();
    #[cfg(target_os = "macos")]
    let there = mac::there();
    if !there {
        return println!("no HEVC decoder of the system's: skipped");
    }
    let mut wrong = Vec::new();
    for Known(name, file, any, size, hash) in known() {
        #[cfg(target_os = "macos")]
        let before = mac::counts();
        for workers in [1, 6] {
            match heic_own(&file, workers, any).unwrap_or(Err("left to others".to_string())) {
                Ok((w, h, px)) if ((w, h), fnv(&px)) == (size, hash) => {}
                Ok((w, h, px)) => wrong.push(format!("{name}, {workers} threads: ({w}, {h}), {:#018x}", fnv(&px))),
                Err(why) => wrong.push(format!("{name}, {workers} threads: {why}")),
            }
        }
        #[cfg(target_os = "macos")]
        {
            let after = mac::counts();
            println!("told: {name}: {} coded pictures by VideoToolbox, {} new sessions", after.pictures - before.pictures, after.sessions - before.sessions);
            assert!(after.pictures > before.pictures && after.by_imageio == before.by_imageio, "{name}: by another");
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[cfg(target_os = "macos")]
#[path = "common/job_linux.rs"]
mod job;

#[cfg(target_os = "macos")]
#[path = "common/stands.rs"]
mod stands;

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    use dfv_engine::small::heic_strips::heic_rows;
    use dfv_engine::small::hevc_decoder::{mac_decoder_fails, roads, Format};

    pub use dfv_engine::small::hevc_decoder::mac_decoder_counts as counts;

    /// The counts, and what is made to fail, are for the whole process.
    pub fn one() -> MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        let one = ONE.lock().unwrap_or_else(|p| p.into_inner());
        mac_decoder_fails(0);
        one
    }

    /// One call that never comes back held its test up for good: on GitHub's Intel Macs file 169 did (2026-12-29). Nothing may since
    /// P6-N3h, and for no picture as small as these is ImageIO waited for longer than 31 s (`waited::patience`). So whoever is
    /// at it for 40 s has every thread's place written down, and the program ended.
    pub struct InTime(#[allow(dead_code)] std::sync::mpsc::Sender<()>);

    impl InTime {
        pub fn new(what: String) -> InTime {
            let (over, waits) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                if waits.recv_timeout(Duration::from_secs(40)) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                    let text = format!("\nNEVER ENDS: file {what}\n{}\n", stands::sampled(std::process::id()));
                    // SAFETY: the bytes live. (Past the test's own output, which would be lost.)
                    unsafe {
                        libc::write(1, text.as_ptr().cast(), text.len());
                        libc::_exit(101);
                    }
                }
            });
            InTime(over)
        }
    }

    /// Whether this Mac has a decoder. Only macOS' own word that it has none is a reason to skip anything: not a function of
    /// its that we can't find, not a failure; and on GitHub's Macs, where `bench/ci/heic_ways.py` has decoded with it, nothing is.
    pub fn there() -> bool {
        let Err(why) = heic_own(file!("plain.heic"), 1, false).unwrap() else { return true };
        println!("told: VideoToolbox: {why}");
        let none = why.contains("(error -12906)") && roads(&[Format::PLAIN]).is_empty();
        assert!(none && std::env::var_os("GITHUB_ACTIONS").is_none(), "{why}");
        false
    }

    const SKIPPED: &str = "no HEVC decoder of the system's: skipped";

    #[test]
    fn the_program_opens_them_by_videotoolbox() {
        let _one = one();
        if !there() {
            return println!("{SKIPPED}");
        }
        for Known(name, file, _, size, hash) in known() {
            let before = counts();
            let got = load(&file, 4).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!((got.planned.as_str(), got.how.as_str(), got.size, fnv(&got.px)), ("HEIC", "HEIC", size, hash), "{name}");
            let after = counts();
            assert!(after.by_imageio == before.by_imageio && after.pictures > before.pictures, "{name}: {before:?}, {after:?}");
            // By rows too, and with one session at most.
            for step in [16, 1000] {
                let rows = heic_rows(&file, 4, 0, step).unwrap().unwrap_or_else(|why| panic!("{name}, {step} rows at a time: {why}"));
                assert!((rows.0, rows.1) == size && fnv(&rows.2) == hash, "{name}, {step} rows at a time");
            }
            println!("told: {name}: by rows {} new sessions, ImageIO asked {} times", counts().sessions - after.sessions, counts().by_imageio - after.by_imageio);
        }
    }

    /// Without VideoToolbox, or where it fails, ImageIO shows what it showed until 2026-12: the
    /// same picture, a little otherwise.
    #[test]
    fn imageio_reads_what_videotoolbox_does_not() {
        let _one = one();
        for (how, what) in [(1, "without a decoder"), (2, "with one that fails")] {
            mac_decoder_fails(how);
            let mut wrong = Vec::new();
            for Known(name, file, any, ..) in known() {
                let before = counts();
                match load(&file, 4) {
                    // (ImageIO alone has no picture for the film's file, on either kind of Mac: GitHub's, 2026-12-29.)
                    Err(e) if name == "a film's first picture" => println!("told: {name}, {what}: {}", e.reason),
                    Err(e) => wrong.push(format!("{name}: {e:?}")),
                    Ok(Read { how: said, size, px, .. }) => {
                        assert_eq!(said, "HEIC via ImageIO", "{name}, {what}");
                        assert!(counts().by_imageio > before.by_imageio && counts().pictures == before.pictures, "{name}, {what}: {before:?}, {:?}", counts());
                        mac_decoder_fails(0);
                        let most = match heic_own(&file, 4, any).unwrap() {
                            Ok((w, h, want)) if (w, h) == size => Some(apart(&px, &want)),
                            Ok((w, h, _)) => {
                                wrong.push(format!("{name}: {size:?} for {w} x {h}"));
                                None
                            }
                            Err(_) => None,
                        };
                        mac_decoder_fails(how);
                        println!("told: {name}, {what}: \"{said}\", up to {most:?} levels from VideoToolbox's");
                        // (The files that every decoder must show nearly alike: `heic_streams/make.py`.)
                        if ["plain", "tiles", "10 bits"].contains(&name) && most.is_some_and(|m| m > 3) {
                            wrong.push(format!("{name}: {most:?} levels off"));
                        }
                    }
                }
                // (A few rows at a time as well: a grid's, which it is given tile by tile.)
                if name.starts_with("tiles") {
                    match heic_rows(&file, 4, 0, 64) {
                        Some(Ok(_)) => {}
                        other => wrong.push(format!("{name}, by rows: {:?}", other.map(|r| r.map(drop)))),
                    }
                }
            }
            mac_decoder_fails(0);
            assert!(wrong.is_empty(), "{what}: {wrong:#?}");
        }
        // What it isn't asked for: a missing decoder is found out by one picture.
        mac_decoder_fails(1);
        let hows = [0, 1].map(|_| load(file!("plain.heic"), 2).map(|r| (r.planned, r.how)).unwrap());
        mac_decoder_fails(0);
        let hows = hows.each_ref().map(|(planned, how)| (planned.as_str(), how.as_str()));
        assert_eq!(hows, [("HEIC", "HEIC via ImageIO"), ("HEIC via ImageIO", "HEIC via ImageIO")]);
    }

    /// Damaged files end in words, or as pictures, and soon; which of them, by whom, and how far from what ImageIO makes
    /// of the same bytes is told. VideoToolbox shows no file that was cut (`cut_files_are_no_pictures_of_ours`), and
    /// none whose stream ends too soon where ImageIO, with the same decoder behind it, says that it is damaged.
    #[test]
    fn damaged_files_end_in_words() {
        let _one = one();
        if !there() {
            return println!("{SKIPPED}");
        }
        let (all, sound) = (damaged(), known());
        let (mut ours, mut theirs, mut slowest, began) = (0, 0, Duration::ZERO, Instant::now());
        let (mut wrong, mut slow) = (Vec::new(), Slow::new());
        for (i, (file, harm, which)) in all.iter().enumerate() {
            let (started, before) = (Instant::now(), counts());
            let got = slow.timed(i, harm, "opened", || load(file, 1 + i % 4));
            let asked = counts().by_imageio > before.by_imageio;
            let _ = slow.timed(i, harm, "our road", || heic_own(file, 1 + i % 4, true));
            slowest = slowest.max(started.elapsed());
            assert_eq!(counts().held, 0, "{i}: pictures left");
            assert!(!roads(&[Format::PLAIN]).is_empty(), "{i}: it cost all others the decoder");
            let got = match got {
                Ok(got) => got,
                Err(e) => {
                    assert!(in_words(&e), "{i}: {e:?}");
                    continue;
                }
            };
            assert_eq!(got.how.ends_with("via ImageIO"), asked, "{i}: \"{}\"", got.how);
            if asked {
                theirs += 1;
                println!("told: damaged {i}, {harm:?}: read by ImageIO");
                continue;
            }
            ours += 1;
            mac_decoder_fails(1);
            let other = slow.timed(i, harm, "ImageIO", || load(file, 2));
            mac_decoder_fails(0);
            let from_sound = if got.size == sound[*which].3 { heic_own(&sound[*which].1, 2, *which == 3).unwrap().ok().map(|k| apart(&got.px, &k.2)) } else { None };
            let from_other = other.as_ref().ok().filter(|o| o.size == got.size).map(|o| apart(&got.px, &o.px));
            println!(
                "told: damaged {i}, {harm:?}: read by VideoToolbox, up to {from_sound:?} levels from the sound picture; ImageIO: {}",
                other.as_ref().map_or_else(|e| format!("refused, {:?}", e.said), |o| format!("{:?}, up to {from_other:?} levels from that", o.size)),
            );
            match harm {
                Harm::Cut => wrong.push(format!("{i}: a picture of a file that was cut")),
                Harm::Short if other.is_err() && from_sound != Some(0) => wrong.push(format!("{i}: a picture of a stream that ends too soon, which ImageIO refuses")),
                _ => {}
            }
        }
        println!("told: {} damaged files in {:?}: {ours} read by VideoToolbox, {theirs} by ImageIO, the slowest in {slowest:?}", all.len(), began.elapsed());
        println!("told: {}", slow.told());
        assert!(wrong.is_empty(), "{wrong:#?}");
        assert!(slowest < Duration::from_secs(20), "{slowest:?}");
        // And after them the sound ones are as before.
        for Known(name, file, any, size, hash) in known() {
            let (w, h, px) = heic_own(&file, 4, any).unwrap().unwrap();
            assert!((w, h) == size && fnv(&px) == hash, "{name}, after damaged ones");
        }
    }

    /// Cancelled at any time it ends soon, and leaves nothing in work.
    #[test]
    fn a_cancel_leaves_nothing() {
        let _one = one();
        if !there() {
            return println!("{SKIPPED}");
        }
        let path = path("large", &tiles::repeated(file!("tiles.heic"), (4000, 3000), &[]));
        let (mut stopped, mut slowest) = (0, Duration::ZERO);
        for ms in [0, 1, 3, 10, 20, 30, 40, 50, 60, 80] {
            let store = Store::open(&path, Budget { ram: 4 << 30, workers: 4 }).unwrap();
            let ended = std::thread::scope(|s| {
                let load = s.spawn(|| (store.load_frame().map(drop), Instant::now()));
                std::thread::sleep(Duration::from_millis(ms));
                let asked = Instant::now();
                store.status().cancel();
                let (got, ended) = load.join().unwrap();
                match got {
                    Err(e) => {
                        assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
                        stopped += 1;
                    }
                    Ok(()) => println!("told: done within {ms} ms"),
                }
                ended.saturating_duration_since(asked)
            });
            slowest = slowest.max(ended);
            // (A session with much in work may be ended by a thread of its own.)
            let began = Instant::now();
            while counts().open > 4 && began.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(10));
            }
            let c = counts();
            assert!(c.held == 0 && c.open <= 4, "{c:?}");
        }
        let _ = std::fs::remove_file(&path);
        println!("told: {stopped} of 10 loads stopped, the slowest {slowest:?} after the word");
        assert!(stopped > 0 && slowest < Duration::from_secs(5), "{stopped} stopped, {slowest:?}");
    }

    /// Hundreds of pictures, one after the other and at once: as many objects as after a few,
    /// and as much memory.
    #[test]
    fn many_pictures_leave_nothing_behind() {
        let _one = one();
        if !there() {
            return println!("{SKIPPED}");
        }
        let all = known();
        let round = |n: usize| {
            std::thread::scope(|s| {
                for k in 0..3 {
                    let all = &all;
                    s.spawn(move || {
                        for i in 0..n {
                            let Known(name, file, any, size, hash) = &all[(i + k) % all.len()];
                            let (w, h, px) = heic_own(file, 2, *any).unwrap().unwrap_or_else(|why| panic!("{name}: {why}"));
                            assert!((w, h) == *size && fnv(&px) == *hash, "{name}, one of many");
                        }
                    });
                }
            });
        };
        round(60);
        let (before, held) = (counts(), job::held());
        round(300);
        let (after, more) = (counts(), job::held().saturating_sub(held) >> 20);
        println!("told: 900 pictures more: {} sessions made, {} open, {} pictures held; {more} MB more", after.sessions - before.sessions, after.open, after.held);
        assert!(after.held == 0 && after.open <= 4, "{after:?}");
        assert!(more < 64, "{more} MB more");
    }

    /// Where the time goes, for a picture of 24 megapixels in tiles of 256 pixels (a phone's have 512).
    /// (No mark: `bench/speed.py` has those.)
    #[test]
    fn what_each_step_takes() {
        let _one = one();
        if !there() {
            return println!("{SKIPPED}");
        }
        let file = tiles::repeated(file!("wide.heic"), (6000, 4000), &[]);
        let workers = std::thread::available_parallelism().map_or(4, usize::from);
        for go in 1..=3 {
            let before = counts();
            let began = Instant::now();
            let Read { how, size, .. } = load(&file, workers).unwrap();
            let all = began.elapsed();
            let after = counts();
            assert_eq!((how.as_str(), after.by_imageio), ("HEIC", before.by_imageio));
            println!("told: STAGES of {} x {}, time {go}, {workers} threads: in all {all:?}; of that {} new sessions {} ms; {} coded pictures", size.0, size.1, after.sessions - before.sessions, (after.making - before.making) / 1000, after.pictures - before.pictures);
        }
        mac_decoder_fails(1);
        let _ = load(file!("plain.heic"), 1);
        let began = Instant::now();
        let how = load(&file, workers).unwrap().how;
        println!("told: STAGES of the same by ImageIO (\"{how}\"): in all {:?}", began.elapsed());
        mac_decoder_fails(0);
    }
}
