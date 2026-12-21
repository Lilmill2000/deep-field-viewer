//! GIF and WebP (`small/vips.rs`) are decoded at open, so the budget has
//! to be asked before the decode, not after: a 38-byte WebP can ask for a
//! 16383 x 16383 picture (1 GB of RGBA), which used to be unpacked first
//! and refused after, or abort the process when the memory ran out.
//!
//! A test binary of its own: the peak memory it checks is this process's.

use std::fs;
use std::path::PathBuf;

use dfv_engine::paths::long_path;
use dfv_engine::{Budget, ErrorKind, Store};

/// Made by Pillow (venv): `Image.new('RGBA', (16383, 16383), (10, 20, 30,
/// 128)).save(f, 'WEBP', lossless=True, method=0)`.
const BIG_WEBP: &str = "524946461e000000574542505650384c110000002ffebfff1f07508a2ad4a3808188e87f0000";

/// imaging.ImageStore.open(big.webp, ram=...) raises TooBig with this text
/// (ram 500e6 and 1.5e9; libvips 8.18), before any pixel is decoded.
const PYTHON_UNPACKED: &str = "This picture is 16,383 x 16,383 px, and its kind of file has to be unpacked whole to be read, which takes about 2.0 GB of memory";

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

/// A GIF whose screen and only frame are 65535 x 65535 (two LZW codes:
/// clear, end).
fn big_gif() -> Vec<u8> {
    let mut g = b"GIF89a".to_vec();
    g.extend([0xff, 0xff, 0xff, 0xff, 0x80, 0, 0]); // screen, global table of 2
    g.extend([0, 0, 0, 255, 255, 255]);
    g.extend([0x2c, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0]); // the frame covers it
    g.extend([2, 1, 0x2c, 0]); // LZW, 3-bit codes: clear (4), end (5)
    g.push(0x3b);
    g
}

fn peak_private() -> u64 {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    assert!(unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) }.as_bool());
    m.PeakPagefileUsage as u64
}

#[test]
fn a_tiny_file_asking_for_a_huge_picture_is_refused_before_its_decode() {
    let dir = std::env::temp_dir().join(format!("dfv_vips_budget_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = |name: &str, bytes: &[u8]| -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, bytes).unwrap();
        long_path(&p)
    };
    let webp = file("big.webp", &unhex(BIG_WEBP));
    let gif = file("big.gif", &big_gif());
    assert_eq!(fs::metadata(&webp).unwrap().len(), 38);

    // Python: TooBig. The engine: TooBig too, left for libvips' smaller
    // levels (needs_fallback), as Store::with_plan answers for this size.
    for ram in [500_000_000, 1_500_000_000] {
        let e = Store::open(&webp, Budget { ram, workers: 4 }).err().expect("opened");
        assert_eq!(e.kind, ErrorKind::TooBig, "ram {ram}: {e:?}");
        assert!(e.needs_fallback, "ram {ram}: {e:?}");
    }
    // Room for the levels but not for libvips' unpacked copy beside them.
    let e = Store::open(&webp, Budget { ram: 4_000_000_000, workers: 4 }).err().expect("opened");
    assert_eq!(e.kind, ErrorKind::TooBig, "{e:?}");
    assert!(e.reason.starts_with(PYTHON_UNPACKED), "{e:?}");

    // A GIF of the same kind: an error of some kind, never a panic or abort.
    for ram in [500_000_000, 4_000_000_000, 64 << 30] {
        let e = Store::open(&gif, Budget { ram, workers: 4 }).err().expect("opened");
        assert!(e.kind == ErrorKind::TooBig || e.needs_fallback, "ram {ram}: {e:?}");
    }

    // None of it was unpacked: the decode alone would take over 1 GB.
    let peak = peak_private();
    assert!(peak < 200_000_000, "peak private memory {} MB", peak / 1_000_000);
    let _ = fs::remove_dir_all(&dir);
}
