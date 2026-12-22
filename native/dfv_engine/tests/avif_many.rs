//! AVIF pictures leave nothing behind (PHASE5_DESIGN 4.3, P5-3). A test
//! binary of its own: it counts the whole process's handles, threads and
//! memory.

mod common;

use common::fixture::{self, load, PLENTY};

/// dav1d's threads, its pictures and the file's mapping are let go after
/// each picture, opened, refused or left unloaded.
#[test]
fn many_avifs_leave_nothing_behind() {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let held = || unsafe {
        let mut handles = 0;
        GetProcessHandleCount(GetCurrentProcess(), &mut handles).unwrap();
        let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        assert!(K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb).as_bool());
        (handles as i64, m.PagefileUsage as i64 >> 10)
    };
    // One that ends in the middle of its picture data.
    let whole = std::fs::read(fixture::dir().join("avif_grid.avif")).unwrap();
    let cut = std::env::temp_dir().join(format!("dfv-avif-many-{}.avif", std::process::id()));
    let mut broken = whole.clone();
    let at = whole.len() * 3 / 4;
    broken[at..at + 400].fill(0xA5);
    std::fs::write(&cut, broken).unwrap();
    let names = ["avif_grid_alpha.avif", "avif_12_422.avif", "avif_seq_alpha.avif", "avif_420.avif"];
    let mut seen = Vec::new();
    for i in 0..200 {
        load(&fixture::dir().join(names[i % names.len()]), PLENTY).unwrap();
        let _ = load(&cut, PLENTY);
        let _ = dfv_engine::Store::open(&fixture::dir().join("avif_lossless.avif"), PLENTY).unwrap();
        if i % 50 == 49 {
            seen.push(held());
        }
    }
    let _ = std::fs::remove_file(&cut);
    println!("handles, KB after 50, 100, 150 and 200 rounds: {seen:?}");
    let (first, last) = (seen[0], seen[3]);
    assert!(last.0 <= first.0 + 8, "{seen:?}");
    assert!(last.1 <= first.1 + 8 * 1024, "{seen:?}");
}
