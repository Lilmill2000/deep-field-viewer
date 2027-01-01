//! The kinds of `rare::more` (PHASE6_DESIGN F17): the files of `make_more.py` in
//! every variety that is read, against the pictures they were made of; files
//! that are cut, changed or lie about their size, with 1 GB of memory at the
//! most; and that no other fixture is taken for one of these kinds.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;
#[path = "common/blocks.rs"]
mod blocks;
#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

use std::collections::BTreeMap;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::fixture::{self, load, PLENTY};
use common::{Json, Parser};
use dfv_engine::rare::more;
use dfv_engine::{ErrorKind, How, Kind, Store};

fn kinds() -> impl Iterator<Item = Kind> {
    Kind::ALL.into_iter().filter(|k| more::ready(*k))
}

fn folder() -> PathBuf {
    fixture::dir().join("more")
}

/// make_more.py's files: name and facts.
fn files() -> Vec<(String, Json)> {
    let index = folder().join("more.json");
    let text = fs::read_to_string(&index).unwrap_or_else(|e| panic!("{}: {e} (run tests/fixtures/make.py first)", index.display()));
    let Json::List(files) = Parser::parse(&text) else { panic!("no list") };
    files.into_iter().map(|f| (f.at("name").str().unwrap().to_string(), f)).collect()
}

fn kind(facts: &Json) -> Kind {
    Kind::from_name(facts.at("kind").str().unwrap()).unwrap()
}

fn check(name: &str, facts: &Json) {
    let (store, px, outcome) = load(&folder().join(name), PLENTY).unwrap_or_else(|e| panic!("{e}"));
    let (h, num) = (store.header(), |k: &str| facts.at(k).num().unwrap());
    assert_eq!(h.kind, kind(facts));
    assert_eq!((h.width as f64, h.height as f64), (num("width"), num("height")), "size");
    assert_eq!((h.bits as f64, h.pages as f64), (num("bits"), num("pages")), "bits, pages");
    assert_eq!(&Json::Bool(h.grey), facts.at("grey"), "grey");
    assert_eq!(&Json::Bool(outcome.warning.is_some()), facts.at("warned"), "a warning: {:?}", outcome.warning);
    let want = fs::read(folder().join(format!("{name}.rgb"))).unwrap();
    assert_eq!(px.len(), want.len());
    let worst = px.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    let first = px.iter().zip(&want).position(|(a, b)| a != b).unwrap_or(0) / 3;
    assert!(worst as f64 <= num("off"), "the pixels differ by up to {worst}, from {}, {} on", first % h.width as usize, first / h.width as usize);
}

#[test]
fn every_variety_is_the_picture_it_was_made_of() {
    let files = files();
    let mut failed = Vec::new();
    for (name, facts) in &files {
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| check(name, facts))) {
            failed.push(format!("{name}: {}", p.downcast_ref::<String>().cloned().unwrap_or_default()));
        }
    }
    assert!(failed.is_empty(), "{} of {}:\n{}", failed.len(), files.len(), failed.join("\n"));
    for kind in kinds() {
        assert!(files.iter().filter(|(_, f)| self::kind(f) == kind).count() >= 3, "{kind:?}");
    }
}

/// Of two frames of 2,501 pixels in words of two, the second begins with the later half of one.
#[test]
fn a_frame_may_begin_within_a_word() {
    let how = How { page: 1, ..How::default() };
    let store = Store::open_how(&folder().join("dicom_big8_frames.dcm"), PLENTY, how).unwrap();
    let (mut frame, _) = store.load_frame().unwrap();
    // (It is the picture of `dicom_8.dcm` from its second row on.)
    let whole = fs::read(folder().join("dicom_8.dcm.rgb")).unwrap();
    assert!(frame.rows() == &whole[61 * 3..]);
}

/// A JPEG-LS in a DICOM gives the numbers of the plain one, a near one those within
/// its NEAR, and of several frames each its own.
#[test]
fn a_dicom_with_jpeg_ls_is_the_plain_one() {
    let open = |name: &str, page| {
        let store = Store::open_how(&folder().join(name), PLENTY, How { page, ..How::default() }).unwrap_or_else(|e| panic!("{name}: {e}"));
        store.load_frame().unwrap_or_else(|e| panic!("{name}: {e}")).0.rows().to_vec()
    };
    for (packed, plain, near) in [
        ("dicom_jls.dcm", "dicom_window.dcm", 0),
        ("dicom_jls_signed.dcm", "dicom_signed.dcm", 0),
        ("dicom_jls_signed12.dcm", "dicom_signed.dcm", 0),
        ("dicom_jls_16.dcm", "dicom_none.dcm", 0),
        ("dicom_jls_8.dcm", "dicom_8.dcm", 0),
        ("dicom_jls_rgb.dcm", "dicom_rgb.dcm", 0),
        ("dicom_jls_rgb16.dcm", "dicom_rgb16.dcm", 0),
        ("dicom_jls_ybr.dcm", "dicom_ybr.dcm", 0),
        ("dicom_jls_near8.dcm", "dicom_8.dcm", 3),
        ("dicom_jls_near_rgb.dcm", "dicom_rgb.dcm", 2),
        // (Its 12 bits go through a window 600 wide: 5 of them are 2.1 of 255.)
        ("dicom_jls_near.dcm", "dicom_window.dcm", 3),
    ] {
        let worst = open(packed, 0).iter().zip(&open(plain, 0)).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(worst <= Some(near) && (near == 0 || worst > Some(0)), "{packed}: {worst:?} off");
    }
    for page in 0..3 {
        assert!(open("dicom_jls_frames.dcm", page) == open("dicom_frames.dcm", page), "frame {page}");
    }
}

/// Every other file of the fixture folder and the folders in it, by its own name.
#[test]
fn no_other_file_is_taken_for_one_of_these() {
    let (mut folders, mut seen) = (vec![fixture::dir()], 0);
    while let Some(dir) = folders.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.extend((path != folder()).then_some(path));
            } else if let Ok(Some(kind)) = dfv_engine::identify(&path) {
                assert!(!more::ready(kind), "{}: {kind:?}", path.display());
                seen += 1;
            }
        }
    }
    assert!(seen > 1000, "{seen}");
}

/// The numbers of xorshift, the same at every run.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const LIMIT: u64 = 1 << 30;
const CHILD: &str = "DFV_TEST_MORE";

/// Reads `data` by its reader, if it would be given it, or, `whole`, as the file
/// `path` by the store; "words", "picture" or "picture with a warning". `worst`:
/// the longest that one took. (One that seems slow is read again: the PC may be
/// at work.)
fn tried(data: &[u8], path: &Path, whole: bool, worst: &mut Duration) -> &'static str {
    if whole {
        fs::write(path, data).unwrap();
    }
    let kind = more::sniff(&data[..data.len().min(4096)], &format!(".{}", ending(path.to_str().unwrap())));
    let (mut least, mut answer) = (Duration::MAX, "");
    for _ in 0..5 {
        let start = Instant::now();
        let warned = if whole {
            load(path, PLENTY).map(|(_, _, o)| o.warning.is_some()).map_err(|e| {
                assert!(e.kind != ErrorKind::Internal && !e.reason.is_empty(), "{e:?}");
            })
        } else {
            kind.ok_or(()).and_then(|kind| {
                let got = more::read(kind, path, data, PLENTY).map_err(|_| ())?;
                assert!(got.array.width > 0 && got.array.height > 0);
                Ok(got.warning.is_some())
            })
        };
        answer = match warned {
            Ok(true) => "picture with a warning",
            Ok(false) => "picture",
            Err(()) => "words",
        };
        least = least.min(start.elapsed());
        if least < Duration::from_millis(100) {
            break;
        }
    }
    *worst = least.max(*worst);
    answer
}

fn ending(name: &str) -> &str {
    Path::new(name).extension().unwrap().to_str().unwrap()
}

/// Run by the test below in a process of its own that gets 1 GB.
#[test]
fn damaged_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let job = job::Job::of_this_process();
    job.set(Some(LIMIT));
    let path = std::env::temp_dir().join(format!("dfv-more-{}", std::process::id()));
    let files = files();
    // (Those with a JPEG-LS once more by themselves: it is read here alone.)
    for (kind, named) in kinds().map(|k| (k, "")).chain([(Kind::Dicom, "_jls")]) {
        let sound: Vec<(&str, Vec<u8>)> = files.iter().filter(|(n, f)| self::kind(f) == kind && n.contains(named)).map(|(n, _)| (ending(n), fs::read(folder().join(n)).unwrap())).collect();
        let (mut dice, mut worst, mut counts) = (Dice(0x9E37_79B9 + (kind as u64 | (named.len() as u64) << 8)), Duration::ZERO, BTreeMap::new());
        for i in 0..2000 {
            let (ending, sound) = &sound[i % sound.len()];
            let mut data = sound.clone();
            // The heads are what matters most: half of the changes are there.
            let head = data.len().min(1500);
            match dice.below(6) {
                0 => data.truncate(dice.below(data.len())),
                1 => {
                    let (at, n) = (dice.below(data.len()), 1 + dice.below(64));
                    data.drain(at..(at + n).min(data.len()));
                }
                // A whole number: about the file's length, or about as large as there are.
                2 => {
                    let at = dice.below(if i % 2 == 0 { data.len() } else { head });
                    let values = [data.len() as u32, u32::MAX, i32::MAX as u32, u16::MAX as u32, 0].map(|v| v.wrapping_sub(dice.below(33) as u32).wrapping_add(8 * (dice.0 >> 60 & 1) as u32));
                    let value = values[dice.below(5)];
                    let size = [2, 4][dice.below(2)];
                    let bytes = if dice.below(2) == 0 { value.to_be_bytes()[4 - size..].to_vec() } else { value.to_le_bytes()[..size].to_vec() };
                    data.iter_mut().skip(at).zip(bytes).for_each(|(d, v)| *d = v);
                }
                more => {
                    for _ in 0..1 + dice.below(8) {
                        let at = dice.below(if more == 3 { data.len() } else { head });
                        data[at] = [0, 0xFF, 0x80, 0x7F, dice.below(256) as u8][dice.below(5)];
                    }
                }
            }
            *counts.entry(tried(&data, &path.with_extension(ending), i % 10 == 0, &mut worst)).or_insert(0) += 1;
        }
        println!("{kind:?}{named}: {counts:?}, the slowest {worst:?}, {} MB at the most so far", job::peak() >> 20);
        assert!(worst < Duration::from_secs(1), "{kind:?}: {worst:?}");
        assert!(counts.len() > 1, "{kind:?}: {counts:?}");
    }

    // Files of a few bytes that promise much, and long ones that ask for much work.
    for (what, ending, data, want) in hostile() {
        let (before, mut worst) = (job::peak(), Duration::ZERO);
        let answer = tried(&data, &path.with_extension(ending), true, &mut worst);
        println!("{what}: {answer}, {} kB in {worst:?}, {} MB more at the most", data.len() >> 10, (job::peak() - before) >> 20);
        assert_eq!(answer, want, "{what}");
        assert!(worst < Duration::from_secs(1), "{what}: {worst:?}");
        assert!(job::peak() - before < data.len() as u64 + (64 << 20), "{what}");
    }
    for row in dfv_engine::kinds::KINDS.iter().filter(|r| Kind::from_name(r.key).is_some_and(more::ready)) {
        for ext in row.exts {
            let _ = fs::remove_file(path.with_extension(&ext[1..]));
        }
    }
    println!("child ok");
}

/// What, the ending, the file and the answer.
fn hostile() -> Vec<(&'static str, &'static str, Vec<u8>, &'static str)> {
    let with = |name: &str, at: usize, new: &[u8]| {
        let mut data = fs::read(folder().join(name)).unwrap();
        data[at..at + new.len()].copy_from_slice(new);
        data
    };
    let jpeg = fs::read(folder().join("pict_jpeg.pict")).unwrap();
    let about = jpeg.windows(4).position(|w| w == b"jpeg").unwrap() - 4;
    let begins = |by: usize| with("pict_jpeg.pict", about, &(by as u32).to_be_bytes());
    // Two layers' worth of heads in 100 KB: 12,500 places of one layer that is hidden, of 6,250 properties.
    let mut heads = [&b"gimp xcf file\0"[..], &[0, 0, 0, 64, 0, 0, 0, 64, 0, 0, 0, 0], &[0, 0, 0, 17, 0, 0, 0, 1, 1], &[0; 8]].concat();
    let at = heads.len() as u32 + 12_501 * 4;
    heads.extend(at.to_be_bytes().repeat(12_500));
    heads.extend([[0, 0, 0, 0], [0, 0, 0, 64], [0, 0, 0, 64], [0; 4], [0; 4]].concat());
    heads.extend([0, 0, 0, 99, 0, 0, 0, 0].repeat(6250));
    heads.extend([0, 0, 0, 8, 0, 0, 0, 4].iter().chain(&[0; 20]));
    let empty = |w: u32, h: u32| {
        let mut xcf = [&b"gimp xcf file\0"[..], &w.to_be_bytes(), &h.to_be_bytes(), &[0; 4], &[0, 0, 0, 17, 0, 0, 0, 1, 1], &[0; 1112]].concat();
        xcf.truncate(1147);
        xcf
    };
    let bomb = {
        let head = [&[0; 128][..], b"DICM\x02\0\x10\0UI\x16\x001.2.840.10008.1.2.1.99"].concat();
        // (Zeroes, a thousand of them in a byte.)
        let zeroes = blocks::deflated(&vec![0; 60 << 20]);
        [&head[..], &zeroes[2..zeroes.len() - 4]].concat()
    };
    vec![
        ("PICT: bounds of 65,535 x 65,535 around one column", "pict", pict_of_bounds(&[0; 2000], 1), "words"),
        ("PICT: the same eight times, in rows of nothing", "pict", pict_of_bounds(&[0; 2 * 65535], 8), "words"),
        ("PICT: a JPEG that begins behind the file", "pict", begins(0x7FFF_FFF0), "words"),
        ("PICT: a JPEG that begins at its end", "pict", begins(jpeg.len()), "words"),
        ("XCF: one layer's properties many times", "xcf", heads, "words"),
        ("XCF: a canvas of 16,000 x 16,000 and no layer", "xcf", empty(16000, 16000), "words"),
        ("XCF: a canvas of 14,295,040 x 2", "xcf", empty(14_295_040, 2), "words"),
        ("DICOM: 60 MB of nothing in 60 KB", "dcm", bomb, "words"),
        ("WBMP: a size without rows", "wbmp", vec![0, 0, 0x83, 0xFF, 0x7F, 0x83, 0xFF, 0x7F, 1, 2, 3], "words"),
        ("WBMP: a width without an end", "wbmp", [&[0, 0][..], &[0xFF; 5000]].concat(), "words"),
        ("DPX: a size without rows", "dpx", with("dpx_8.dpx", 772, &[0, 0, 200, 0, 0, 0, 200, 0]), "words"),
        ("IFF: a size without rows", "iff", with("iff_8.iff", 20, &[0xFF; 4]), "words"),
        ("XCF: a size without layers", "xcf", with("xcf_rle.xcf", 14, &[0, 0, 200, 0, 0, 0, 200, 0]), "words"),
        ("XCF: one tile everywhere", "xcf", one_tile_everywhere(), "words"),
        ("DICOM: a size without a picture", "dcm", dicom_of_nothing(b"70", b"\xFF\xD8"), "words"),
        ("DICOM: a size without a JPEG-LS", "dcm", dicom_of_nothing(b"80", b"\xFF\xD8\xFF\xF7\0\x0B\x10\xEA\x60\xEA\x60\x01\x01\x11\0\xFF\xDA\0\x08\x01\x01\0\0\0\0\0"), "words"),
        ("PICT: a size without pictures", "pict", with("pict_32.pict", 518, &[0x7F, 0xFF, 0x7F, 0xFF]), "words"),
    ]
}

/// A PICT that shows one column of `n` maps of 65,535 x 65,535 pixels, `rows` behind each.
fn pict_of_bounds(rows: &[u8], n: usize) -> Vec<u8> {
    let rect = |v: [i16; 4]| v.map(i16::to_be_bytes).concat();
    let (low, high) = (i16::MIN, i16::MAX);
    let column = rect([low, 0, high, 1]);
    let map = [&[0, 0x98, 0x20, 0][..], &rect([low, low, high, high]), &rect([low, low, high, low + 1]), &column, &[0, 0], rows].concat();
    let head = [&[0; 514][..], &column, &[0, 0x11, 2, 0xFF, 0x0C, 0, 0xFF, 0xFE, 0, 0, 0, 72, 0, 0, 0, 72, 0, 0], &rect([0, 0, 1, 1]), &[0; 4]].concat();
    [head, map.repeat(n), vec![0, 0xFF]].concat()
}

/// An XCF whose 250 layers are one, of 250,000 tiles that are one too.
fn one_tile_everywhere() -> Vec<u8> {
    let mut xcf = [&b"gimp xcf file\0"[..], &[0, 0, 125, 0, 0, 0, 125, 0, 0, 0, 0, 0], &[0, 0, 0, 17, 0, 0, 0, 1, 1], &[0; 8]].concat();
    let layer = xcf.len() as u32 + 251 * 4;
    let mut words = vec![layer; 250];
    words.extend([0, 32000, 32000, 0, 0, 0, 0, layer + 32, 0, 32000, 32000, 3, layer + 48, 32000, 32000]);
    words.extend(vec![(xcf.len() + (words.len() + 250_001) * 4) as u32; 250_000]);
    words.push(0);
    xcf.extend(words.iter().flat_map(|v| v.to_be_bytes()));
    xcf.extend([127, 16, 0, 9].repeat(3));
    xcf
}

/// 60,000 x 60,000 pixels in a `file` of a few bytes, packed in the way 1.2.840.10008.1.2.4.`way`.
fn dicom_of_nothing(way: &[u8], file: &[u8]) -> Vec<u8> {
    let mut data = [&[0; 128][..], b"DICM\x02\0\x10\0UI\x16\x001.2.840.10008.1.2.4.", way].concat();
    for (tag, value) in [(0x02u8, 1u16), (0x10, 60000), (0x11, 60000)] {
        data.extend([&[0x28, 0, tag, 0], &b"US\x02\0"[..], &value.to_le_bytes()].concat());
    }
    data.extend(b"\x28\0\x04\0CS\x0C\0MONOCHROME2 \x28\0\0\x01US\x02\0\x10\0\x28\0\x01\x01US\x02\0\x10\0");
    data.extend(b"\xE0\x7F\x10\0OB\0\0\xFF\xFF\xFF\xFF\xFE\xFF\0\xE0\0\0\0\0\xFE\xFF\0\xE0");
    data.extend([&(file.len() as u32).to_le_bytes(), file].concat());
    data
}

#[test]
fn damaged_files_end_in_words_or_a_picture() {
    let mut run = std::process::Command::new(std::env::current_exe().unwrap());
    let out = job::felt(run.args(["--exact", "damaged_child", "--nocapture", "--test-threads=1"]).env(CHILD, "1")).output().unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{text}");
    assert!(out.status.success() && text.contains("child ok"), "the child failed ({}):\n{text}", out.status);
}
