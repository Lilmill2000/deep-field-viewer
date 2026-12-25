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

#[cfg_attr(windows, path = "common/job.rs")]
#[cfg_attr(not(windows), path = "common/job_linux.rs")]
mod job;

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
    // glibc keeps for each thread what it freed last, 6 MB of a strip here, and
    // gives it back to no one: 50 MB of eight, more with an older one. This is
    // about what the reader holds, so there it is measured where all threads
    // share one store.
    if cfg!(target_os = "linux") && std::env::var_os(CHILD).is_none() {
        let mut run = std::process::Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "the_memory_held_is_no_more_than_the_plan_says", "--nocapture"]).env(CHILD, "1");
        let out = job::felt(&mut run).output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        println!("{said}");
        assert!(out.status.success() && said.contains("1 passed"), "{}", out.status);
        return;
    }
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
    let start = job::peak();
    assert!(start < 60 * MB, "{} MB for headers alone", start / MB);

    // 16-bit grey, upside down: each strip of 1,000 rows is unpacked 43 rows
    // (256 KB) at a time before it becomes picture (P6-F6; it was 6 MB, all of
    // its rows, and 265 MB were enough for two strips at once), and the picture
    // is turned from a frame of its own. The budget says how many at once.
    let grey = file("grey16.tif", &tiff_of(3000, 8000, 1000, 1, true));
    let one = 43 * 3000 * 2 + (64 << 10);
    // (The least memory it opens with: a step of `one` in the budget is a strip more, about.)
    let opens = |ram: u64| Store::open(&grey, Budget { ram, workers: 8 }).map(|s| s.scratch() as u64);
    let least = (200_000_000..265_000_000).step_by(100_000).find(|&ram| opens(ram).is_ok()).expect("opens with 265 MB");
    let start = job::peak();
    let mut last = 0;
    job::settle();
    for (ram, tasks) in [(least, 1..8), (265_000_000u64, 8..9), (64 << 30, 8..9)] {
        job::settle();
        let (frame, scratch) = load(&grey, Budget { ram, workers: 8 }).unwrap_or_else(|e| panic!("ram {ram}: {e:?}"));
        assert_eq!(frame, 72_000_000);
        assert!((scratch - frame) % one == 0 && tasks.contains(&((scratch - frame) / one)), "ram {ram}: {scratch}");
        let held = job::peak();
        assert!(held < start + frame + scratch + 16 * MB, "ram {ram}: {} MB held, planned {}", held / MB, (frame + scratch) / MB);
        assert!(held >= last);
        last = held;
    }
    // RGB in strips over 4,096 rows: unpacked straight into the picture
    // (it took three copies of each strip, all strips at once).
    job::settle();
    let tall = file("tall.tif", &tiff_of(1500, 30000, 5000, 3, false));
    let start = start.max(60 * MB);
    let (frame, scratch) = load(&tall, Budget { ram: 64 << 30, workers: 8 }).unwrap();
    // (What reads a strip in parts is counted since P6-F6: 64 KB for each of the six.)
    assert_eq!((frame, scratch), (135_000_000, 6 * (64 << 10)));
    let held = job::peak();
    // (The most there ever was: what the pictures before it took, where the
    // system's allocator keeps more of it.)
    assert!(held < last.max(start + frame + 16 * MB), "{} MB held, planned {}, {} before", held / MB, frame / MB, last / MB);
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
    let job = job::Job::of_this_process();
    // (Linux counts addresses, not what is used of them: the test program itself, its
    // libraries and the stacks of its threads are there before anything is opened, more
    // of them on some systems than the 40 MB that tall.tif leaves. macOS counts the libraries.)
    let before = if cfg!(windows) { 0 } else { job::committed() };
    println!("{} MB of addresses before", before >> 20);
    job.set(Some(before + (160 << 20)));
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
    let out = job::felt(&mut Command::new(std::env::current_exe().unwrap()))
        .args(["--exact", "small_commit_child", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "child failed ({}):\n{text}", out.status);
    assert!(text.contains("child ok"), "the child test did not run:\n{text}");
}
