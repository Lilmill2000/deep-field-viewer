//! T17: FITS (SPEED_PLAN 1.6), against the Python engine.
//!
//! Every FITS fixture written by `tests/fixtures/make.py` (`make_fits_t17`)
//! opened and loaded through `Store`: pixels exactly Python's `.rgb` and the
//! facts as `imaging.ImageStore` had them, or Python's own error text. Plain
//! images of every BITPIX, cubes, BZERO/BSCALE/BLANK, ROWORDER, extensions,
//! tables to skip, cut files and hostile headers; tile-compressed images
//! (Rice, GZIP_1 and GZIP_2, quantised floats), damaged and cut ones.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the tests fail if the folder is missing.

mod common;
#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

use common::fixture::{self, Want, PLENTY};
use dfv_engine::{Budget, ErrorKind, Kind, Store};

#[test]
fn every_fits_fixture_is_exact() {
    let list = fixture::named(&["fits_"]);
    let read = fixture::check_all(&list, Kind::Fits, |_| Want::Python { tolerance: 0 });
    assert!(read.len() >= 53, "only {} FITS fixtures", read.len());
    for must in [
        "fits_u8_cube.fits", "fits_i16_blank.fits", "fits_u64.fits", "fits_f32_nan.fits", "fits_i32_sampled.fits",
        "fits_table_then_image.fits", "fits_rice_quant.fits", "fits_gzip2_i32.fits", "fits_rice_cube16.fits",
        "fits_bad_pcount.fits", "fits_rice_damaged.fits", "fits_plio.fits",
    ] {
        assert!(read.iter().any(|n| n == must), "{must} was not compared");
    }
}

#[test]
fn fits_errors_are_final() {
    // A FITS file's reader has the last word: a damaged header is not handed on.
    let e = Store::open(&fixture::dir().join("fits_bad_naxis.fits"), PLENTY).err().unwrap();
    assert!(e.final_ && e.kind == ErrorKind::Damaged, "{e:?}");
}

#[test]
fn the_facts_come_from_the_header() {
    let mut seen = [0; 2];
    for (name, _) in fixture::named(&["fits_"]) {
        let path = fixture::dir().join(&name);
        let Ok(store) = Store::open(&path, PLENTY) else { continue };
        let (h, f) = (store.header(), Store::facts(&path).unwrap_or_else(|e| panic!("{name}: {e}")));
        assert_eq!((f.width, f.height, f.bits, f.grey, &f.how), (h.width, h.height, h.bits, h.grey, &h.how), "{name}");
        seen[h.how.ends_with("unpacked") as usize] += 1;
    }
    assert!(seen[0] > 20 && seen[1] > 8, "{seen:?}");
    // Nothing is unpacked for them: there is no room for this picture anywhere.
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("facts_big.fits");
    let mut file = rice_big();
    for (key, was, is) in [("ZNAXIS1", 16000, 3_000_000), ("ZNAXIS2", 16000, 2_000_000), ("ZTILE1", 16000, 3_000_000), ("ZTILE2", 16000, 2_000_000)] {
        let (was, is) = (format!("{key:<8}= {was:>20}"), format!("{key:<8}= {is:>20}"));
        let at = file.windows(was.len()).position(|w| w == was.as_bytes()).unwrap();
        file[at..at + is.len()].copy_from_slice(is.as_bytes());
    }
    std::fs::write(&path, file).unwrap();
    let f = Store::facts(&path);
    assert_eq!(Store::open(&path, PLENTY).err().map(|e| e.kind), Some(ErrorKind::TooBig));
    let _ = std::fs::remove_file(&path);
    let f = f.unwrap();
    assert_eq!((f.width, f.height, f.bits), (3_000_000, 2_000_000, 8));
}

#[test]
fn packed_fits_too_big_for_the_memory() {
    // _check_room(w, h, native, budget - held, "packed FITS"): 96 x 72 int32
    // needs 96*72*7 bytes; with 0.6 * ram below that, TooBig in Python's words.
    let tight = Budget { ram: 40_000, workers: 2 };
    let e = Store::open(&fixture::dir().join("fits_rice_i32.fits"), tight).err().unwrap();
    assert_eq!(e.kind, ErrorKind::TooBig, "{e}");
    assert!(e.reason.starts_with("This packed FITS picture is 96 x 72 px and needs about 1 MB of memory to open"), "{e}");
    assert!(e.final_);
}

// -- One huge Rice tile: its buffers and the memory there is -------------------

/// One RICE_1 tile of 16000 x 16000 int8 (BYTEPIX 1, BLOCKSIZE 32), every
/// pixel 7: the first byte 7, then 8,000,000 blocks of fs = -1 (3 zero bits
/// each). 3 MB on disk. imagecodecs' `rcomp_decode(.., dtype="i1",
/// nblock=32)` gives 256,000,000 sevens, and `imaging.ImageStore.open(path,
/// ram=2e9)` opens it as "8-bit FITS, unpacked", 16000 x 16000, every pixel
/// (7, 7, 7), at about 540 MB (checked 2026-12-12). Its own check approves
/// 16000 * 16000 * (1 + 3) bytes of the 0.6 * 2e9 there is room for.
fn rice_big() -> Vec<u8> {
    const N: usize = 16000;
    fn card(text: String) -> Vec<u8> {
        format!("{text:<80}").into_bytes()
    }
    fn block(cards: Vec<Vec<u8>>) -> Vec<u8> {
        let mut b: Vec<u8> = cards.concat();
        b.extend(card("END".into()));
        b.resize(b.len().div_ceil(2880) * 2880, b' ');
        b
    }
    let num = |k: &str, v: i64| card(format!("{k:<8}= {v:>20}"));
    let word = |k: &str, v: &str| card(format!("{k:<8}= '{v:<8}'"));
    let truth = |k: &str| card(format!("{k:<8}= {:>20}", "T"));
    let mut data = vec![0u8; 1 + 3_000_000];
    data[0] = 7;
    let mut file = block(vec![truth("SIMPLE"), num("BITPIX", 8), num("NAXIS", 0), truth("EXTEND")]);
    file.extend(block(vec![
        word("XTENSION", "BINTABLE"), num("BITPIX", 8), num("NAXIS", 2), num("NAXIS1", 8), num("NAXIS2", 1),
        num("PCOUNT", data.len() as i64), num("GCOUNT", 1), num("TFIELDS", 1),
        word("TTYPE1", "COMPRESSED_DATA"), word("TFORM1", &format!("1PB({})", data.len())),
        truth("ZIMAGE"), word("ZCMPTYPE", "RICE_1"), num("ZBITPIX", 8), num("ZNAXIS", 2),
        num("ZNAXIS1", N as i64), num("ZNAXIS2", N as i64), num("ZTILE1", N as i64), num("ZTILE2", N as i64),
        word("ZNAME1", "BLOCKSIZE"), num("ZVAL1", 32), word("ZNAME2", "BYTEPIX"), num("ZVAL2", 1),
    ]));
    let mut body = Vec::new();
    body.extend((data.len() as i32).to_be_bytes());
    body.extend(0i32.to_be_bytes());
    body.extend(&data);
    body.resize(body.len().div_ceil(2880) * 2880, 0);
    file.extend(body);
    file
}

const CHILD: &str = "DFV_TEST_RICE_BIG";

/// Run by `a_huge_rice_tile_*` in a process of its own, under a memory limit:
/// opens and loads the file and says how it ended on one line.
#[test]
#[ignore = "run in a child process by a_huge_rice_tile_* (it limits its own process's memory)"]
fn rice_big_child() {
    let Ok(spec) = std::env::var(CHILD) else { return };
    let (limit, path) = spec.split_once('|').unwrap();
    // As if that were all the memory.
    let job = job::Job::of_this_process();
    job.set(Some(limit.parse().unwrap()));
    let budget = Budget { ram: 2_000_000_000, workers: 8 };
    // (the pixels looked at where they are: a copy would add to the peak)
    match Store::open(std::path::Path::new(path), budget).and_then(|store| store.load_frame().map(|f| (store, f))) {
        Ok((store, (mut frame, outcome))) => {
            let h = store.header();
            let px = frame.rows();
            let sevens = px.iter().all(|&v| v == 7);
            println!(
                "RESULT ok {}x{} how={} bytes={} sevens={sevens} warning={:?} peak={}",
                h.width, h.height, outcome.how, px.len(), outcome.warning, job::peak()
            );
        }
        Err(e) => println!("RESULT err {:?} {}", e.kind, e.reason),
    }
}

/// The child's RESULT line, under `limit` bytes. A process abort (an
/// infallible allocation failing) fails the test here.
fn rice_big_under(limit: usize, tag: &str) -> String {
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("rice_big_{tag}.fits"));
    std::fs::write(&path, rice_big()).unwrap();
    let mut run = std::process::Command::new(std::env::current_exe().unwrap());
    run.args(["rice_big_child", "--exact", "--ignored", "--nocapture", "--test-threads", "1"]);
    let out = job::felt(&mut run)
        .env(CHILD, format!("{limit}|{}", path.display()))
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "the child process died ({:?}): {text}{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let at = text.find("RESULT ").unwrap_or_else(|| panic!("no RESULT: {text}"));
    text[at..].lines().next().unwrap().to_string()
}

#[test]
fn a_huge_rice_tile_opens_as_python_within_the_room_its_check_approved() {
    // With the 2 GB budget all the memory there is: Python's picture, and
    // no more memory than the 0.6 * 2e9 the check approved (the tile was
    // once decoded into 8 bytes a pixel, 2 GB, and the process aborted).
    let line = rice_big_under(2_000_000_000, "room");
    assert!(
        line.starts_with("RESULT ok 16000x16000 how=8-bit FITS, unpacked bytes=768000000 sevens=true warning=None peak="),
        "{line}"
    );
    let peak: usize = line.rsplit('=').next().unwrap().parse().unwrap();
    assert!(peak <= 1_200_000_000, "peak private {peak} bytes: {line}");
}

#[test]
fn a_huge_rice_tile_short_of_memory_is_a_memory_error() {
    // 400 MB: room for the 256 MB picture, not for the tile's own 256 MB
    // as well. Python's MemoryError, never an abort of the process.
    let line = rice_big_under(400_000_000, "short");
    assert_eq!(
        line,
        "RESULT err Memory There wasn't enough free memory to read this picture. Close other programs to free memory and open it again."
    );
}

/// The brightness scale is the same on however many threads it is measured
/// (P6-N4), with values that are none and without any that is one.
#[test]
fn the_scale_does_not_depend_on_the_threads() {
    let (w, h) = (1003usize, 907usize);
    let bits = |i: usize| (i as u32).wrapping_mul(0x9E37_79B9) >> 8;
    let float = |i: usize| match i % 97 {
        0 => f32::NAN,
        1 => f32::NEG_INFINITY,
        _ => (bits(i) as f32 / 1e6).exp() - 1e5,
    };
    let path = std::env::temp_dir().join(format!("dfv_fits_threads_{}.fits", std::process::id()));
    let whole = |i: usize| if i % 89 == 0 { -7 } else { (bits(i) >> (i % 11)) as i64 };
    let kinds: [(i32, &dyn Fn(usize) -> Vec<u8>); 6] = [
        (16, &|i| (whole(i) as i16).to_be_bytes().to_vec()),
        (32, &|i| (whole(i) as i32).to_be_bytes().to_vec()),
        (64, &|i| (whole(i) - (1 << 62)).to_be_bytes().to_vec()),
        (-32, &|i| float(i).to_be_bytes().to_vec()),
        (-64, &|i| (float(i) as f64).to_be_bytes().to_vec()),
        (16, &|_| (-7i16).to_be_bytes().to_vec()),
    ];
    for (bitpix, number) in kinds {
        for planes in [1, 3] {
            let mut cards = vec![format!("{:<8}= {:>20}", "SIMPLE", "T"), format!("{:<8}= {bitpix:>20}", "BITPIX"), format!("{:<8}= {:>20}", "NAXIS", 3)];
            cards.extend([(1, w), (2, h), (3, planes)].map(|(i, n)| format!("NAXIS{i}  = {n:>20}")));
            if bitpix > 0 {
                cards.push(format!("{:<8}= {:>20}", "BLANK", if bitpix == 64 { -7 - (1i64 << 62) } else { -7 }));
            }
            cards.push("END".into());
            let mut file: Vec<u8> = cards.iter().flat_map(|c| format!("{c:<80}").into_bytes()).collect();
            file.resize(2880, b' ');
            file.extend((0..w * h * planes).flat_map(number));
            file.resize(file.len().next_multiple_of(2880), 0);
            std::fs::write(&path, &file).unwrap();
            let [alone, more] = [1, 8].map(|workers| {
                let store = Store::open(&path, Budget { ram: 4 << 30, workers }).unwrap();
                let (mut frame, _) = store.load_frame().unwrap();
                frame.rows().to_vec()
            });
            assert!(alone == more, "{bitpix}, {planes} planes");
        }
    }
    std::fs::remove_file(&path).unwrap();
}
