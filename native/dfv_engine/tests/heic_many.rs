//! HEIC pictures leave nothing behind (PHASE5_DESIGN 4.2, P5-2b). A test
//! binary of its own: it counts the whole process's handles and memory.

use std::fs;
use std::path::PathBuf;

use dfv_engine::small::wic::heic_own;

/// The decoders and their buffers are let go after each picture: many
/// pictures in one process end with the memory of a few, and with no more
/// handles than Windows' HEVC decoder itself forgets: one for each instance
/// made, whatever is asked of it before it is let go, and as many in
/// Windows' own HEIF codec (8 and 8.7 a picture, 2026-12-21).
#[test]
fn many_heics_leave_nothing_behind() {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let bench = std::env::var_os("DFV_BENCH_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("..").join("dfv-bench-data"));
    let path = bench.join("corpus").join("open").join("photo_heic").join("photo.heic");
    if !path.is_file() {
        eprintln!("photo.heic not in the corpus: skipped");
        return;
    }
    let data = fs::read(&path).unwrap();
    let held = || unsafe {
        let mut handles = 0;
        GetProcessHandleCount(GetCurrentProcess(), &mut handles).unwrap();
        let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        assert!(K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb).as_bool());
        (handles, m.PagefileUsage as i64 >> 20)
    };
    let mut seen = Vec::new();
    for i in 0..24 {
        heic_own(&data, 8).expect("the engine's own").unwrap();
        if i % 6 == 5 {
            seen.push(held());
        }
    }
    let (first, last) = (seen[0], seen[3]);
    assert!(last.0 <= first.0 + 18 * 8 + 40, "handles, MB after 6, 12, 18 and 24 pictures: {seen:?}");
    // (The heap may keep one picture of 54 MB for a while.)
    assert!(last.1 < first.1 + 120, "handles, MB after 6, 12, 18 and 24 pictures: {seen:?}");
    eprintln!("handles, MB after 6, 12, 18 and 24 pictures: {seen:?}");
}
