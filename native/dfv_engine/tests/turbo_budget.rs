//! P5-7 review: what the libjpeg-turbo roads (`jpeg/rare.rs`) and the
//! libvips road of the TIFFs (`tiff/vips.rs`) hold in memory. A few hundred
//! bytes can ask for a 65,535 x 65,535 picture; that is refused, or left,
//! before anything is reserved for it, and when the memory runs out in
//! spite of the budget the load says so: a buffer that can't be had used to
//! end the process.
//!
//! A test binary of its own: the peak memory it checks is this process's.
//! One test reads it, so the steps run in order, the smallest first; the
//! other test does its work in a child process.

use std::path::{Path, PathBuf};
use std::process::Command;

use dfv_engine::{Budget, Error, ErrorKind, Store};

fn peak_private() -> u64 {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: this process's pseudo handle and a live struct of the size it says.
    assert!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) }.as_bool());
    m.PeakPagefileUsage as u64
}

/// A JPEG of three components whose frame header says `w` x `h`, its tables
/// one code each, its scan 64 zero bytes.
fn jpeg_of(sof: u8, w: u16, h: u16) -> Vec<u8> {
    fn segment(f: &mut Vec<u8>, marker: u8, body: &[u8]) {
        f.extend([0xFF, marker]);
        f.extend((body.len() as u16 + 2).to_be_bytes());
        f.extend(body);
    }
    let mut f = vec![0xFF, 0xD8];
    segment(&mut f, 0xDB, &[&[0u8][..], &[1; 64]].concat());
    let [h1, h0] = h.to_be_bytes();
    let [w1, w0] = w.to_be_bytes();
    segment(&mut f, sof, &[8, h1, h0, w1, w0, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
    let codes = |class: u8| [&[class, 1][..], &[0; 16]].concat();
    segment(&mut f, 0xC4, &[codes(0x00), codes(0x10)].concat());
    segment(&mut f, 0xDA, &[3, 1, 0, 2, 0, 3, 0, 0, 63, 0]);
    f.extend([0; 64]);
    f.extend([0xFF, 0xD9]);
    f
}

/// zlib of `data`.
fn deflate(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; data.len() + data.len() / 1000 + 64];
    let mut n = out.len() as std::ffi::c_ulong;
    // SAFETY: both buffers are live and of the lengths given.
    let rc = unsafe { libz_rs_sys::compress2(out.as_mut_ptr(), &mut n, data.as_ptr(), data.len() as std::ffi::c_ulong, 1) };
    assert_eq!(rc, 0);
    out.truncate(n as usize);
    out
}

/// A TIFF of deflate strips of `rows` rows: 8-bit RGB (`spp` 3) or 16-bit
/// grey (`spp` 1), stored upside down (Orientation 3, so libvips reads it)
/// when `turned`.
fn tiff_of(w: u32, h: u32, rows: u32, spp: u16, turned: bool) -> Vec<u8> {
    let bits: u16 = if spp == 1 { 16 } else { 8 };
    let line = w as usize * spp as usize * bits as usize / 8;
    let mut f = b"II*\0\0\0\0\0".to_vec();
    let (mut offsets, mut counts) = (Vec::new(), Vec::new());
    for top in (0..h).step_by(rows as usize) {
        let n = rows.min(h - top) as usize * line;
        let strip: Vec<u8> = (0..n).map(|i| (i / line * 7 + i % line / 64 + top as usize) as u8).collect();
        let z = deflate(&strip);
        offsets.push(f.len() as u32);
        counts.push(z.len() as u32);
        f.extend(z);
    }
    let mut array = |values: &[u32]| {
        let at = f.len() as u32;
        f.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        at
    };
    // (A single value stands in the entry itself.)
    let (offsets_at, counts_at) = if offsets.len() == 1 { (offsets[0], counts[0]) } else { (array(&offsets), array(&counts)) };
    let bits_at = array(&[8 | 8 << 16, 8]);
    let n = offsets.len() as u32;
    let bits_field = if spp == 1 { bits as u32 } else { bits_at };
    let entries: [(u16, u16, u32, u32); 10] = [
        (256, 4, 1, w),
        (257, 4, 1, h),
        (258, 3, spp as u32, bits_field),
        (259, 3, 1, 8),
        (262, 3, 1, if spp == 1 { 1 } else { 2 }),
        (273, 4, n, offsets_at),
        (274, 3, 1, if turned { 3 } else { 1 }),
        (277, 3, 1, spp as u32),
        (278, 4, 1, rows),
        (279, 4, n, counts_at),
    ];
    let ifd = f.len() as u32;
    f[4..8].copy_from_slice(&ifd.to_le_bytes());
    f.extend((entries.len() as u16).to_le_bytes());
    for (tag, typ, count, value) in entries {
        f.extend(tag.to_le_bytes());
        f.extend(typ.to_le_bytes());
        f.extend(count.to_le_bytes());
        f.extend(value.to_le_bytes());
    }
    f.extend([0; 4]);
    f
}

fn load(path: &Path, budget: Budget) -> Result<(u64, u64), Error> {
    let store = Store::open(path, budget)?;
    let (frame, outcome) = store.load_frame()?;
    assert_eq!(outcome.warning, None, "{}", path.display());
    let h = store.header();
    assert_eq!(outcome.how, dfv_engine::tiff::VIPS_HOW);
    drop(frame);
    Ok((h.width as u64 * h.height as u64 * 3, store.scratch() as u64))
}

fn folder(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("dfv_turbo_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_memory_held_is_no_more_than_the_plan_says() {
    const MB: u64 = 1 << 20;
    let dir = folder("peak");
    let file = |name: &str, bytes: &[u8]| {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    };
    // The kinds libjpeg refuses at the header (hierarchical), asking for
    // 30,000 and 65,535 pixels a side.
    for (sof, side, gb) in [(0xC5, 30000, "6.7"), (0xCD, 30000, "6.7"), (0xC5, 65535, "32.0"), (0xCD, 65535, "32.0")] {
        let p = file("huge.jpg", &jpeg_of(sof, side, side));
        // As imaging.ImageStore.open(ram=4e9) says it (2026-12-21).
        let e = Store::open(&p, Budget { ram: 4_000_000_000, workers: 4 }).err().expect("opened");
        assert_eq!(e.kind, ErrorKind::TooBig, "SOF{} {side}: {e:?}", sof - 0xC0);
        assert!(!e.needs_fallback, "{e:?}");
        let px = if side == 30000 { "30,000 x 30,000" } else { "65,535 x 65,535" };
        let want = format!("This JPEG picture is {px} px and needs about {gb} GB of memory to open, but only 2.2 GB can be spared");
        assert!(e.reason.starts_with(&want), "{e:?}");
        // With no lack of memory: Python's readers all refuse it, and so
        // nothing is reserved for its pixels here either.
        let e = Store::open(&p, Budget { ram: 100 << 30, workers: 4 }).err().expect("opened");
        assert_eq!(e.kind, ErrorKind::Unreadable, "SOF{} {side}: {e:?}", sof - 0xC0);
        // A small PC.
        let e = Store::open(&p, Budget { ram: 300_000_000, workers: 2 }).err().expect("opened");
        assert_eq!(e.kind, ErrorKind::TooBig, "{e:?}");
    }
    let p = file("huge.jpg", &jpeg_of(0xC3, 65535, 65535));
    for ram in [300_000_000, 4_000_000_000] {
        let e = Store::open(&p, Budget { ram, workers: 4 }).err().expect("opened");
        assert_eq!(e.kind, ErrorKind::TooBig, "{e:?}");
    }
    let start = peak_private();
    assert!(start < 60 * MB, "{} MB for headers alone", start / MB);

    // 16-bit grey, upside down: each strip of 1,000 rows is unpacked into 6 MB
    // of its own before it becomes picture, and the picture is turned from a
    // frame of its own. The budget says how many strips at once.
    let grey = file("grey16.tif", &tiff_of(3000, 8000, 1000, 1, true));
    let one = 3000 * 1000 * 2u64;
    let start = peak_private();
    let mut last = 0;
    for (ram, tasks) in [(265_000_000u64, 2), (64 << 30, 8)] {
        let (frame, scratch) = load(&grey, Budget { ram, workers: 8 }).unwrap_or_else(|e| panic!("ram {ram}: {e:?}"));
        assert_eq!(frame, 72_000_000);
        assert_eq!(scratch, frame + tasks * one, "ram {ram}");
        let held = peak_private();
        assert!(held < start + frame + scratch + 16 * MB, "ram {ram}: {} MB held, planned {}", held / MB, (frame + scratch) / MB);
        assert!(held >= last);
        last = held;
    }
    // RGB in strips over 4,096 rows: unpacked straight into the picture
    // (it took three copies of each strip, all strips at once).
    let tall = file("tall.tif", &tiff_of(1500, 30000, 5000, 3, false));
    let start = start.max(60 * MB);
    let (frame, scratch) = load(&tall, Budget { ram: 64 << 30, workers: 8 }).unwrap();
    assert_eq!((frame, scratch), (135_000_000, 0));
    let held = peak_private();
    assert!(held < start + frame + 16 * MB, "{} MB held, planned {}", held / MB, frame / MB);
    let _ = std::fs::remove_dir_all(&dir);
}

const CHILD: &str = "DFV_TEST_TURBO_CHILD";

/// Run only as the child of `memory_that_runs_out_is_an_error_not_an_abort`:
/// a budget of 64 GB in a process that may commit 160 MB.
#[test]
fn small_commit_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    #[repr(C)]
    #[derive(Default)]
    struct Limits {
        times: [i64; 2],
        flags: u32,
        working_set: [usize; 2],
        processes: u32,
        affinity: usize,
        classes: [u32; 2],
        io: [u64; 6],
        process_memory: usize,
        rest: [usize; 3],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const u8, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, info: *const Limits, size: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        fn GetCurrentProcess() -> isize;
    }
    let dir = folder("child");
    let w = |name: &str, bytes: Vec<u8>| {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    };
    let list = [
        w("lossless.jpg", jpeg_of(0xC3, 9000, 9000)),
        w("arith.jpg", jpeg_of(0xC9, 9000, 9000)),
        w("sof5.jpg", jpeg_of(0xC5, 9000, 9000)),
        w("sof13.jpg", jpeg_of(0xCD, 9000, 9000)),
        w("grey16.tif", tiff_of(6000, 6000, 6000, 1, true)),
        w("rgb.tif", tiff_of(6000, 6000, 3000, 3, true)),
        // Fits, now that its strips are unpacked straight into the picture.
        w("tall.tif", tiff_of(2000, 20000, 5000, 3, false)),
    ];
    // SAFETY: a job of this process alone (JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    // class 9), with JOB_OBJECT_LIMIT_PROCESS_MEMORY.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        assert_ne!(job, 0);
        let limits = Limits { flags: 0x100, process_memory: 160 << 20, ..Default::default() };
        assert_ne!(SetInformationJobObject(job, 9, &limits, std::mem::size_of::<Limits>() as u32), 0);
        assert_ne!(AssignProcessToJobObject(job, GetCurrentProcess()), 0);
    }
    assert!(Vec::<u8>::new().try_reserve_exact(200 << 20).is_err(), "the limit does not hold");
    for p in &list {
        let name = p.file_name().unwrap().to_string_lossy();
        let done = Store::open(p, Budget { ram: 64 << 30, workers: 8 }).and_then(|s| s.load_frame().map(|_| ()));
        let kind = done.as_ref().err().map(|e| e.kind);
        println!("{name}: {done:?}");
        let want = match &*name {
            "tall.tif" => None,
            // libjpeg refuses the hierarchical kinds at the header.
            "sof5.jpg" | "sof13.jpg" => Some(ErrorKind::Unreadable),
            _ => Some(ErrorKind::Memory),
        };
        assert_eq!(kind, want, "{name}");
    }
    let _ = std::fs::remove_dir_all(&dir);
    println!("child ok");
}

#[test]
fn memory_that_runs_out_is_an_error_not_an_abort() {
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "small_commit_child", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "child failed ({}):\n{text}", out.status);
    assert!(text.contains("child ok"), "the child test did not run:\n{text}");
}
