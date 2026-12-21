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
    assert!(e.final_ && e.kind == ErrorKind::Damaged && !e.needs_fallback, "{e:?}");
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

/// Keep this process under `limit` bytes of private memory (a Job Object
/// with JOB_OBJECT_LIMIT_PROCESS_MEMORY): as if that were all the memory.
fn limit_this_process(limit: usize) {
    #[repr(C)]
    #[derive(Default)]
    struct Limits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        flags: u32,
        min_ws: usize,
        max_ws: usize,
        active_processes: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
        io: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *const u8, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, info: *const Limits, size: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        fn GetCurrentProcess() -> isize;
    }
    let limits = Limits { flags: 0x100, process_memory: limit, ..Default::default() };
    // SAFETY: plain Win32 calls with a JOBOBJECT_EXTENDED_LIMIT_INFORMATION
    // (class 9) of its own size; the job handle stays open for the process.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        assert!(job != 0);
        assert!(SetInformationJobObject(job, 9, &limits, std::mem::size_of::<Limits>() as u32) != 0);
        assert!(AssignProcessToJobObject(job, GetCurrentProcess()) != 0);
    }
}

fn peak_private() -> usize {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: `m` is a PROCESS_MEMORY_COUNTERS of the size given.
    unsafe {
        assert!(K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb).as_bool());
    }
    m.PeakPagefileUsage
}

const CHILD: &str = "DFV_TEST_RICE_BIG";

/// Run by `a_huge_rice_tile_*` in a process of its own, under a memory limit:
/// opens and loads the file and says how it ended on one line.
#[test]
#[ignore = "run in a child process by a_huge_rice_tile_* (it limits its own process's memory)"]
fn rice_big_child() {
    let Ok(spec) = std::env::var(CHILD) else { return };
    let (limit, path) = spec.split_once('|').unwrap();
    limit_this_process(limit.parse().unwrap());
    let budget = Budget { ram: 2_000_000_000, workers: 8 };
    // (the pixels looked at where they are: a copy would add to the peak)
    match Store::open(std::path::Path::new(path), budget).and_then(|store| store.load_frame().map(|f| (store, f))) {
        Ok((store, (mut frame, outcome))) => {
            let h = store.header();
            let px = frame.rows();
            let sevens = px.iter().all(|&v| v == 7);
            println!(
                "RESULT ok {}x{} how={} bytes={} sevens={sevens} warning={:?} peak={}",
                h.width, h.height, outcome.how, px.len(), outcome.warning, peak_private()
            );
        }
        Err(e) => println!("RESULT err {:?} fallback={} {}", e.kind, e.needs_fallback, e.reason),
    }
}

/// The child's RESULT line, under `limit` bytes. A process abort (an
/// infallible allocation failing) fails the test here.
fn rice_big_under(limit: usize, tag: &str) -> String {
    let path = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("rice_big_{tag}.fits"));
    std::fs::write(&path, rice_big()).unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["rice_big_child", "--exact", "--ignored", "--nocapture", "--test-threads", "1"])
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
        "RESULT err Memory fallback=false There wasn't enough free memory to read this picture. Close other programs to free memory and open it again."
    );
}
