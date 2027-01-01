//! P4-2: the small-PC switches (PHASE4_DESIGN 5.1, 5.2).
//!
//! - Per CPU level (`sse2`, `sse41`, `avx2`, each this CPU has): every JPEG
//!   and PNG fixture decoded through `Store`, every JPEG also through the
//!   two-stage decoder and zune's whole-file decode; from each picture's
//!   corner its zoom levels (dfv_core's halving, as the viewer builds them)
//!   and canvases (dfv_core's resize, four filters, shrunk and grown, plain
//!   and in linear light). The pixels are IDENTICAL at every level: the
//!   plain paths a PC without AVX2 runs give what this PC's AVX2 paths give.
//!   One exception, dfv_core's own: shrinking with a kernel that rings,
//!   outside linear light, it works in whole numbers when the CPU has AVX2
//!   (`src/resize/int8.rs`), within a level of the float path every other
//!   CPU takes; there the test holds dfv_core's contract between levels
//!   (max 1, at least 55 dB, as its `the_cpu_levels_agree_with_each_other`)
//!   and reports how many canvases differ.
//! - `usable_cpus()` and `worker_count()` follow the process's affinity
//!   mask, `DFV_SIM_RAM_MB` caps `available_ram()` and `DFV_SIM_CPU` holds
//!   dfv_core and zune-jpeg below AVX2: checked in a child process (this
//!   test binary again), so nothing here changes the affinity or the
//!   switches of the process the other tests run in.
//!
//! Run `.venv\Scripts\python.exe native\dfv_engine\tests\fixtures\make.py`
//! first; the level test fails if the folder is missing.

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicI32;

use common::sha256;
use dfv_engine::budget::{
    cpu_count, set_cpu_level_cap, sim_cpu_level, sim_ram_cap, usable_cpus, usable_cpus_in,
};
use dfv_engine::jpeg::two_stage::{self, BAND_H, SLOTS};
use dfv_engine::jpeg::whole;
use dfv_engine::{Budget, Store};

const PLENTY: Budget = Budget { ram: 64 << 30, workers: 8 };
const LEVEL_NAMES: [&str; 4] = ["", "sse2", "sse41", "avx2"];

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures")
}

/// Puts the engine back to the CPU's own best level, even when a check fails.
struct Uncap;

impl Drop for Uncap {
    fn drop(&mut self) {
        set_cpu_level_cap(0);
    }
}

/// One result: a digest that must be identical at every level, or the
/// pixels of a resize dfv_core may do in whole numbers with AVX2 (below).
#[derive(Clone, Debug, PartialEq)]
enum Got {
    Exact(String),
    Ringing(Vec<u8>),
}

/// Longest side of the corner the levels and canvases are made from: the
/// decode is checked whole, the vector code of halving and resizing on a
/// corner (the test runs unoptimised).
const CORNER: u32 = 256;

/// Zoom levels and canvases of one decoded picture (its top-left corner).
fn derived(name: &str, w: u32, h: u32, px: &[u8], out: &mut Vec<(String, Got)>) {
    let stride = w as usize * 3;
    let (cw, ch) = (w.min(CORNER), h.min(CORNER));
    let corner: Vec<u8> = (0..ch as usize).flat_map(|y| px[y * stride..y * stride + cw as usize * 3].iter().copied()).collect();
    // Levels as the viewer builds them: each the rounded 2x2 mean of the one above.
    let (mut lw, mut lh, mut above) = (cw, ch, corner.clone());
    for k in 1..=4 {
        let (nw, nh) = (lw / 2, lh / 2);
        if nw == 0 || nh == 0 {
            break;
        }
        let mut half = vec![0u8; nw as usize * nh as usize * 3];
        dfv_core::api::half_rgb8(&above, lw as usize * 3, nw, nh, &mut half, nw as usize * 3).unwrap();
        out.push((format!("{name} level {k}"), Got::Exact(sha256(&half))));
        (lw, lh, above) = (nw, nh, half);
    }
    // Canvases: shrunk to 5/7 and grown to 9/7 (Lanczos3, Catmull-Rom,
    // Mitchell, box), plain and in linear light.
    let cancel = AtomicI32::new(0);
    for (num, den) in [(5u32, 7u32), (9, 7)] {
        let (dw, dh) = ((cw * num / den).max(1), (ch * num / den).max(1));
        for filter in [0, 1, 2, 4] {
            for flags in [0u32, 1] {
                let mut dst = vec![0u8; dw as usize * dh as usize * 3];
                let crop = [0.0, 0.0, cw as f64, ch as f64];
                dfv_core::api::resize_rgb8(&corner, cw as usize * 3, cw, ch, crop, &mut dst, dw as usize * 3, dw, dh, filter, flags, 2, &cancel)
                    .unwrap();
                // dfv_core shrinks with the kernels that ring (0 to 2), outside
                // linear light, in whole numbers when the CPU has AVX2
                // (src/resize/int8.rs): within a level of its float path,
                // which is dfv_core's own contract between CPU levels.
                let got = if filter <= 2 && flags == 0 && num < den { Got::Ringing(dst) } else { Got::Exact(sha256(&dst)) };
                out.push((format!("{name} canvas {dw}x{dh} filter {filter} flags {flags}"), got));
            }
        }
    }
}

/// Everything the level test compares, at the level now set.
fn everything() -> Vec<(String, Got)> {
    let dir = fixtures();
    let mut names: Vec<String> = fs::read_dir(&dir)
        .unwrap_or_else(|e| {
            panic!("no fixtures in {} ({e}): run .venv\\Scripts\\python.exe native\\dfv_engine\\tests\\fixtures\\make.py", dir.display())
        })
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            l.ends_with(".jpg") || l.ends_with(".jpeg") || l.ends_with(".png")
        })
        .collect();
    names.sort();
    let mut out = Vec::new();
    let (mut jpegs, mut pngs) = (0, 0);
    for name in &names {
        let path = dir.join(name);
        let jpeg = !name.to_ascii_lowercase().ends_with(".png");
        if jpeg {
            jpegs += 1;
        } else {
            pngs += 1;
        }
        // Through the store, as the viewer and `convert` open it.
        match Store::open(&path, PLENTY).and_then(|s| {
            let (mut frame, outcome) = s.load_frame()?;
            let h = s.header();
            Ok((h.width, h.height, frame.rows().to_vec(), outcome))
        }) {
            Ok((w, h, px, outcome)) => {
                out.push((format!("{name} store"), Got::Exact(format!("{} {:?}", sha256(&px), outcome))));
                if px.len() == w as usize * h as usize * 3 {
                    derived(&format!("{name} store"), w, h, &px, &mut out);
                }
            }
            Err(e) => out.push((format!("{name} store"), Got::Exact(format!("error {e}")))),
        }
        if jpeg {
            let data = fs::read(&path).unwrap();
            let two = match two_stage::decode_stored(&data, BAND_H, SLOTS) {
                Ok(Some((w, h, px))) => format!("{w}x{h} {}", sha256(&px)),
                Ok(None) => "left to zune".into(),
                Err(e) => format!("error {e}"),
            };
            out.push((format!("{name} two-stage"), Got::Exact(two)));
            let zune = match whole::decode_stored(&data) {
                Ok((w, h, px)) => format!("{w}x{h} {}", sha256(&px)),
                Err(e) => format!("error {e}"),
            };
            out.push((format!("{name} zune"), Got::Exact(zune)));
        }
    }
    assert!(jpegs >= 20 && pngs >= 20, "too few fixtures: {jpegs} JPEG, {pngs} PNG");
    out
}

/// (max difference, PSNR in dB) of two equal-length pictures.
fn closeness(a: &[u8], b: &[u8]) -> (u8, f64) {
    let max = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
    let se: f64 = a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum();
    let mse = se / a.len().max(1) as f64;
    (max, if mse == 0.0 { f64::INFINITY } else { 10.0 * (255.0f64 * 255.0 / mse).log10() })
}

#[test]
fn every_cpu_level_gives_identical_pixels() {
    let _uncap = Uncap;
    let best = set_cpu_level_cap(0); // no cap: the level this CPU has
    let levels: Vec<i32> = (1..=best).collect();
    let mut first: Option<(i32, Vec<(String, Got)>)> = None;
    let mut whole: Option<Vec<(String, Got)>> = None;
    let (mut ringing, mut ringing_differ, mut worst) = (0usize, 0usize, (0u8, f64::INFINITY));
    for &level in &levels {
        let t = std::time::Instant::now();
        assert_eq!(set_cpu_level_cap(level), level, "dfv_core runs at {}", LEVEL_NAMES[level as usize]);
        assert_eq!(dfv_core::api::cpu_level(), level);
        assert_eq!(zune_jpeg::dfv::dfv_avx2_allowed(), level == 3, "zune's cap at {}", LEVEL_NAMES[level as usize]);
        assert_eq!(zune_jpeg::dfv::dfv_sse41_allowed(), level > 1, "zune's other cap at {}", LEVEL_NAMES[level as usize]);
        assert_eq!(dfv_engine::jpeg::turbo::simd_held_to_sse2(), level < 3, "libjpeg-turbo's switch at {}", LEVEL_NAMES[level as usize]);
        let got = everything();
        eprintln!("{}: {} results in {:.1} s", LEVEL_NAMES[level as usize], got.len(), t.elapsed().as_secs_f64());
        match &first {
            None => first = Some((level, got)),
            Some((l0, want)) => {
                assert_eq!(got.len(), want.len());
                let mut differ = Vec::new();
                for ((name, a), (name0, b)) in got.iter().zip(want) {
                    assert_eq!(name, name0);
                    match (a, b) {
                        (Got::Ringing(x), Got::Ringing(y)) if level >= 2 => {
                            // From SSE4.1 on the shrink is in whole numbers (P6-R5z).
                            ringing += 1;
                            let (max, psnr) = closeness(x, y);
                            if max > 0 {
                                ringing_differ += 1;
                                worst = (worst.0.max(max), worst.1.min(psnr));
                            }
                            if max > 1 || psnr < 55.0 {
                                differ.push(format!("{name}: max {max}, {psnr:.1} dB"));
                            }
                        }
                        _ if a != b => differ.push(format!("{name}: differs from {}", LEVEL_NAMES[*l0 as usize])),
                        _ => {}
                    }
                }
                // With SSE4.1 it is the same whole numbers as with AVX2, to the bit.
                if let Some(narrow) = &whole {
                    for ((name, a), (_, b)) in got.iter().zip(narrow) {
                        if a != b {
                            differ.push(format!("{name}: AVX2 gives others than SSE4.1"));
                        }
                    }
                }
                assert!(differ.is_empty(), "{} differs:\n{}", LEVEL_NAMES[level as usize], differ.join("\n"));
                if level == 2 {
                    whole = Some(got);
                }
            }
        }
    }
    eprintln!("levels compared: {:?}", levels.iter().map(|&l| LEVEL_NAMES[l as usize]).collect::<Vec<_>>());
    eprintln!(
        "dfv_core's whole-number shrink (SSE4.1 and AVX2): {ringing_differ} of {ringing} canvases differ from the plain path, worst max {}, {:.1} dB",
        worst.0, worst.1
    );
}

#[test]
fn switch_values() {
    // 45 % of 4096 MiB: 1,932,735,283 bytes (1,843.2 MiB).
    assert_eq!(sim_ram_cap(Some("4096")), Some(4096 * 1048576 * 45 / 100));
    assert_eq!(sim_ram_cap(Some(" 1024 ")), Some(1024 * 1048576 * 45 / 100));
    for bad in ["", "0", "63", "-1", "4 GB", "4096.0", "17000000"] {
        assert_eq!(sim_ram_cap(Some(bad)), None, "{bad:?}");
    }
    assert_eq!(sim_ram_cap(None), None);
    assert_eq!(sim_cpu_level(Some("sse2")), Some(1));
    assert_eq!(sim_cpu_level(Some("SSE41")), Some(2));
    assert_eq!(sim_cpu_level(Some("sse4.1")), Some(2));
    assert_eq!(sim_cpu_level(Some("avx2")), Some(3));
    for bad in ["", "avx512", "none", "1"] {
        assert_eq!(sim_cpu_level(Some(bad)), None, "{bad:?}");
    }
    assert_eq!(sim_cpu_level(None), None);
    // The mask's bits, capped by the PC's CPUs; no mask: the PC's count.
    assert_eq!(usable_cpus_in(Some(0b101), Some(32)), Some(2));
    assert_eq!(usable_cpus_in(Some(usize::MAX), Some(32)), Some(32));
    assert_eq!(usable_cpus_in(Some(0), Some(32)), Some(32));
    assert_eq!(usable_cpus_in(None, Some(8)), Some(8));
    assert_eq!(usable_cpus_in(None, None), None);
    assert_eq!(usable_cpus_in(Some(0b1111), None), Some(4));
}

#[test]
fn no_limit_counts_every_cpu() {
    // This process runs with no affinity limit (cargo starts it so): every CPU.
    let (n, all) = (usable_cpus(), cpu_count());
    assert!(n.is_some() && n <= all, "{n:?} of {all:?}");
}

#[cfg(not(target_os = "macos"))]
const CHILD: &str = "DFV_TEST_SMALL_PC_CHILD";

/// Holds this process to two of its CPUs, not next to each other.
#[cfg(windows)]
fn hold_to_two_cpus() {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask, SetProcessAffinityMask};
    let (mut mask, mut system) = (0usize, 0usize);
    // SAFETY: this process's pseudo handle and two live usizes.
    unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut mask, &mut system) }.unwrap();
    // Two CPUs: the lowest bit of the system mask and the second one above it.
    let bits: Vec<u32> = (0..usize::BITS).filter(|b| system >> b & 1 == 1).collect();
    assert!(bits.len() >= 3, "this test needs 3 CPUs");
    let two = 1usize << bits[0] | 1usize << bits[2];
    // SAFETY: as above; the mask is a subset of the system's.
    unsafe { SetProcessAffinityMask(GetCurrentProcess(), two) }.unwrap();
}

#[cfg(target_os = "linux")]
fn hold_to_two_cpus() {
    let size = std::mem::size_of::<libc::cpu_set_t>();
    // SAFETY: a set of CPUs is plain bits, and none of them set is one; it is live, and of the size told.
    unsafe {
        let mut may: libc::cpu_set_t = std::mem::zeroed();
        assert_eq!(libc::sched_getaffinity(0, size, &mut may), 0);
        let cpus: Vec<usize> = (0..libc::CPU_SETSIZE as usize).filter(|&c| libc::CPU_ISSET(c, &may)).collect();
        assert!(cpus.len() >= 3, "this test needs 3 CPUs");
        let mut two: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpus[0], &mut two);
        libc::CPU_SET(cpus[2], &mut two);
        assert_eq!(libc::sched_setaffinity(0, size, &two), 0);
    }
}

/// Run only as the child of `a_child_held_to_two_cpus_sees_the_switches`.
#[cfg(not(target_os = "macos"))] // (which holds no process to some CPUs)
#[test]
fn small_pc_child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    use dfv_engine::budget::{available_ram, worker_count};
    hold_to_two_cpus();
    assert_eq!(usable_cpus(), Some(2));
    assert_eq!(worker_count(), 2);
    // DFV_SIM_RAM_MB=4096: at most 45 % of 4 GiB free.
    assert!(available_ram() <= 4096 * 1048576 * 45 / 100, "{}", available_ram());
    // DFV_SIM_CPU=sse41, applied at the first budget call above.
    // (Arm's processors have one level only.)
    assert_eq!(dfv_core::api::cpu_level(), if cfg!(target_arch = "x86_64") { 2 } else { 1 });
    assert!(!zune_jpeg::dfv::dfv_avx2_allowed());
    assert!(zune_jpeg::dfv::dfv_sse41_allowed());
    // libjpeg-turbo's own switch, as its getenv (msvcrt's copy) sees it (3.4).
    assert!(dfv_engine::jpeg::turbo::simd_held_to_sse2());
    println!("child ok");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_child_held_to_two_cpus_sees_the_switches() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "small_pc_child", "--nocapture", "--test-threads=1"])
        .env(CHILD, "1")
        .env("DFV_SIM_RAM_MB", "4096")
        .env("DFV_SIM_CPU", "sse41")
        .output()
        .unwrap();
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "child failed:\n{text}");
    assert!(text.contains("child ok"), "the child test did not run:\n{text}");
}
