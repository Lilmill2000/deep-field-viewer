//! Budgets: how many workers, how much memory, how many zoom levels are held,
//! and the PNG size claim no file could hold (design §4.4; imaging.py:195-215,
//! 827-840, 1293-1315; formats.py:2110-2123).

use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::error::{Error, ErrorKind};
use crate::first_look::open_failed;
use crate::messages;
use crate::sniff::read_up_to;
use crate::{BAND, MAX_LEVELS, RAM_SHARE, WORK_SHARE};

/// What an open may use: free memory in bytes and decode workers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub ram: u64,
    pub workers: usize,
}

impl Budget {
    /// The budget now: `ram_for_an_open()` and `worker_count()` (ImageStore.open's defaults).
    pub fn now() -> Budget {
        Budget { ram: ram_for_an_open(), workers: worker_count() }
    }
}

/// Logical CPUs as Python's `os.cpu_count()` counts them on Windows: every
/// active CPU in every processor group, whatever the process's affinity or
/// job object allows. None when Windows says 0 (Python's None).
pub fn cpu_count() -> Option<usize> {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetActiveProcessorCount, ALL_PROCESSOR_GROUPS};
        // SAFETY: takes a group number and returns a count; no pointers.
        let n = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
        if n == 0 {
            None
        } else {
            Some(n as usize)
        }
    }
    // (On Linux that reads five files of the control groups, and every drawing asks.)
    #[cfg(not(windows))]
    {
        static ALL: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        *ALL.get_or_init(|| std::thread::available_parallelism().ok().map(|n| n.get()))
    }
}

/// The CPUs a process whose affinity mask is `mask` may use on a PC with
/// `all` active CPUs (`cpu_count()`): the mask's bits, never more than
/// `all`, at least 1. No mask (Windows could not say, or the process spans
/// processor groups, where one mask cannot tell): `all`.
pub fn usable_cpus_in(mask: Option<usize>, all: Option<usize>) -> Option<usize> {
    match (mask.filter(|&m| m != 0), all) {
        (Some(m), Some(all)) => Some((m.count_ones() as usize).clamp(1, all.max(1))),
        (Some(m), None) => Some(m.count_ones() as usize),
        (None, all) => all,
    }
}

/// Logical CPUs this process may run on (PHASE4_DESIGN 3.6): the bits of its
/// affinity mask (`GetProcessAffinityMask`, which a job object's affinity
/// limit sets, as the small-PC profile does), capped by `cpu_count()`. On a
/// PC with one processor group and no affinity limit this is `cpu_count()`
/// (decision 23 allows the difference from Python's `os.cpu_count()` under
/// a limit). Read each time it is asked (one call; nothing is cached).
pub fn usable_cpus() -> Option<usize> {
    apply_sim_cpu();
    let all = cpu_count();
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetActiveProcessorGroupCount, GetCurrentProcess, GetProcessAffinityMask};
        // SAFETY: no arguments.
        if unsafe { GetActiveProcessorGroupCount() } <= 1 {
            let (mut mask, mut system) = (0usize, 0usize);
            // SAFETY: the pseudo handle of this process and two live usizes to write.
            if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut mask, &mut system) }.is_ok() {
                return usable_cpus_in(Some(mask), all);
            }
        }
    }
    usable_cpus_in(None, all)
}

/// `worker_count()` for a machine whose `os.cpu_count()` is `cpus` (None: 4).
/// Of up to 8 CPUs all, where one is a third or a quarter of the PC: the window's
/// thread goes before the workers there (P6-N4). Of more some are left for it: 32
/// give 28.
pub fn worker_count_for(cpus: Option<usize>) -> usize {
    match cpus.unwrap_or(4) {
        few @ ..=8 => few.max(2),
        cpus => (cpus - cpus / 8).min(32),
    }
}

/// `read` with `workers` threads; where there isn't the memory for them (each has room of
/// its own in dav1d and libjxl), after `again` once more with two, or one. A cancel
/// ends it as ever.
pub(crate) fn or_with_fewer<T>(workers: usize, cancel: &AtomicI32, mut read: impl FnMut(usize) -> Result<T, Error>, again: impl FnOnce()) -> Result<T, Error> {
    let got = read(workers);
    #[cfg(test)]
    let got = if tests::REFUSED.take() { Err(Error::memory("refused by a test")) } else { got };
    match got {
        Err(e) if e.kind == ErrorKind::Memory && workers > 1 && cancel.load(Ordering::Acquire) == 0 => {
            again();
            read(if workers > 2 { 2 } else { 1 })
        }
        got => got,
    }
}

/// Decode workers for this machine, counted from the CPUs this process may use
/// (`usable_cpus()`).
pub fn worker_count() -> usize {
    worker_count_for(usable_cpus())
}

/// Free physical memory in bytes (imaging.available_ram, imaging.py:201-215):
/// `ullAvailPhys`, elsewhere what `sys::memory` counts (never more than a
/// container leaves), or 8 GiB if the system can't say; never more than the
/// small-PC cap `DFV_SIM_RAM_MB` gives (`sim_ram_cap`).
pub fn available_ram() -> u64 {
    apply_sim_cpu();
    const FALLBACK: u64 = 8 * 1024 * 1024 * 1024;
    #[cfg(windows)]
    let real = {
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `status` is a live MEMORYSTATUSEX with dwLength set, as the call requires.
        match unsafe { GlobalMemoryStatusEx(&mut status) } {
            Ok(()) => status.ullAvailPhys,
            Err(_) => FALLBACK,
        }
    };
    #[cfg(not(windows))]
    let real = crate::sys::memory().unwrap_or(FALLBACK);
    sim_ram().map_or(real, |cap| real.min(cap))
}

/// `available_ram()` for whoever is about to open a picture and plans with
/// it. On Linux and macOS, when little is left, what the system's allocator
/// keeps of freed blocks (the last picture's) is given back first: a few ms,
/// so not under a lock and not on the window's thread.
pub fn ram_for_an_open() -> u64 {
    let ram = available_ram();
    #[cfg(unix)]
    if ram < 1 << 30 {
        crate::sys::trim();
        return available_ram();
    }
    ram
}

// -- The small-PC switches (PHASE4_DESIGN 5.1, 5.2) ------------------------------
//
// Hidden test-only options, read in any mode (not only with DFV_TEST=1),
// once, at the engine's first use, so the viewer and `convert` obey them alike.

/// Share of a simulated PC's memory taken as free (`DFV_SIM_RAM_MB`): 45 %,
/// an assumption for Windows 11 on a 4 GB PC after start-up (PHASE4_DESIGN
/// 5.1, decision 7 of that design), stated in every profile report.
pub const SIM_FREE_PERCENT: u64 = 45;

/// The free-memory cap for `DFV_SIM_RAM_MB=value`: 45 % of that many MiB.
/// None for no value or one that is not a whole number from 64 to 16 Mi
/// (16 TiB): such a value is ignored, never guessed at.
pub fn sim_ram_cap(value: Option<&str>) -> Option<u64> {
    let mb = value?.trim().parse::<u64>().ok().filter(|mb| (64..=16 << 20).contains(mb))?;
    Some(mb * (1 << 20) * SIM_FREE_PERCENT / 100)
}

fn sim_ram() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| sim_ram_cap(std::env::var("DFV_SIM_RAM_MB").ok().as_deref()))
}

/// The instruction-set cap for `DFV_SIM_CPU=value`, as dfv_core numbers its
/// levels (1 SSE2, 2 SSE4.1, 3 AVX2); None for no value or an unknown one.
pub fn sim_cpu_level(value: Option<&str>) -> Option<i32> {
    match value?.trim().to_ascii_lowercase().as_str() {
        "sse2" => Some(1),
        "sse41" | "sse4.1" => Some(2),
        "avx2" => Some(3),
        _ => None,
    }
}

/// Hold the engine's own vector code to `level` or below (1, 2 or 3 as
/// `sim_cpu_level`; anything else lifts the cap; only dav1d has AVX-512
/// code that 3 keeps from running): dfv_core's routines
/// (resize, affine, halving, PNG unfilter and encode, the JPEG encoder,
/// fast_image_resize through dfv_core) by its limit, and the vendored
/// zune-jpeg (IDCT, colour, upsampling, the two-stage decoder's pieces) by
/// its DFV CHANGE, and libjpeg-turbo (the rare JPEG kinds, P5-7) by its own
/// `JSIMD_FORCESSE2` (on threads that have not decoded with it yet,
/// `jpeg::turbo::hold_simd_to_sse2`), and the libraries of `clib` (dav1d,
/// libjxl, libwebp, libaom, P5-3a) by theirs. Applies to work started
/// afterwards (libaom: only before the process's first encoder; libjxl: not
/// while it is at work on any thread).
/// Returns dfv_core's level now in use. zlib-rs and moxcms choose for
/// themselves and are not held (PHASE4_DESIGN 5.2).
pub fn set_cpu_level_cap(level: i32) -> i32 {
    zune_jpeg::dfv::dfv_set_avx2(!(1..=2).contains(&level));
    zune_jpeg::dfv::dfv_set_sse41(level != 1);
    crate::jpeg::turbo::hold_simd_to_sse2((1..=2).contains(&level));
    crate::clib::hold_simd(level);
    dfv_core::dfv_set_cpu_limit(level)
}

/// Apply `DFV_SIM_CPU` once (every budget call makes sure it is applied
/// before the first decode; the viewer also calls it at start).
pub fn apply_sim_cpu() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if let Some(level) = sim_cpu_level(std::env::var("DFV_SIM_CPU").ok().as_deref()) {
            set_cpu_level_cap(level);
        }
    });
}

/// `int(math.log2(x))` for an integer `x >= 1`. Python's log2 is exact at
/// powers of two, and no integer below 2**64 is close enough to the next
/// power for the float to round up to it, so this is the bit length less one.
fn int_log2(x: u64) -> u32 {
    x.max(1).ilog2()
}

/// Which zoom levels a picture gets and which of them are held in memory
/// (ImageStore._allocate, imaging.py:1293-1315). Level `k` is the picture
/// halved `k` times; levels below `top` are not held (the full-size picture
/// is read band by band and only shrunk copies are kept).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LevelPlan {
    pub width: u32,
    pub height: u32,
    /// The smallest level built, 0 to MAX_LEVELS.
    pub deepest: u32,
    /// The largest level held.
    pub top: u32,
}

impl LevelPlan {
    /// The levels for a `w` x `h` picture with `ram` bytes free. `has_pixels`:
    /// the picture is already decoded whole (a plan's `pixels`), so every
    /// level is held whatever the memory.
    pub fn new(w: u32, h: u32, ram: u64, has_pixels: bool) -> LevelPlan {
        // int(log2(max(1, max(w, h) / 256))): the division by 256 only shifts
        // the exponent, so below 512 this is 0 and above it the bit length less 9.
        let long = w.max(h) as u64;
        let deepest = if long < 512 { 0 } else { int_log2(long) - 8 };
        let deepest = deepest.min(MAX_LEVELS);
        // A very long, thin picture runs out of rows (or columns) to halve
        // before its long side is small: stop at the last level with a pixel in it.
        let deepest = deepest.min(int_log2(w.min(h) as u64));
        let mut plan = LevelPlan { width: w, height: h, deepest, top: 0 };
        let limit = ram as f64 * RAM_SHARE;
        while !has_pixels && plan.top < plan.deepest && exceeds(plan.held_bytes(), limit) {
            plan.top += 1;
        }
        plan
    }

    /// Beside a reader that keeps `holds` bytes while the picture loads (`Fill::holds`):
    /// a picture that is held reduced starts at a smaller level then, but not at one
    /// with less than 1000 pixels on its long side. Whether there is room for both and
    /// for a band.
    pub fn beside(&mut self, ram: u64, holds: u128) -> bool {
        let room = (ram as u128 * 9 / 10).saturating_sub(holds + self.width as u128 * BAND as u128 * 6);
        while self.top > 0 && self.top < self.deepest && self.held_bytes() > room && self.width.max(self.height) >> (self.top + 1) >= 1000 {
            self.top += 1;
        }
        self.held_bytes() <= room
    }

    /// The levels of a picture whose level 0 is its file's mapping (an
    /// uncompressed TIFF shown from it, `Plan::View`, PHASE4_DESIGN 6.1):
    /// level 0 takes no memory of the process's own, so only levels 1 to
    /// `deepest` count against `RAM_SHARE` of `ram`. `top` stays 0 while
    /// they fit; past that it is the smallest level from which the levels
    /// held fit, as `new` (P4-13: such a picture is then held reduced too).
    pub fn over_file(w: u32, h: u32, ram: u64) -> LevelPlan {
        let mut plan = LevelPlan::new(w, h, u64::MAX, true);
        let limit = ram as f64 * RAM_SHARE;
        let held = |p: &LevelPlan| (p.top.max(1)..=p.deepest).map(|k| p.size(k)).sum::<u128>();
        while plan.top < plan.deepest && exceeds(held(&plan), limit) {
            plan.top += 1;
        }
        // (top 1 holds what top 0 does: level 0 is the file's.)
        if plan.top == 1 {
            plan.top = 0;
        }
        plan
    }

    /// Bytes of level `k`: `(h >> k) * (w >> k) * 3`.
    pub fn size(&self, k: u32) -> u128 {
        (self.height as u128 >> k) * (self.width as u128 >> k) * 3
    }

    /// Bytes of every level from `top` to `deepest` (Python's `nbytes`, the
    /// levels held; level 0 is the decoded picture when a plan brings one).
    pub fn held_bytes(&self) -> u128 {
        (self.top..=self.deepest).map(|k| self.size(k)).sum()
    }
}

/// `count > limit` as Python compares an int with a float: exactly, not by
/// turning the int into a float. For an integer, `count > x` is
/// `count > floor(x)` for any finite `x >= 0`.
fn exceeds(count: u128, limit: f64) -> bool {
    if limit.is_nan() {
        return false;
    }
    if limit < 0.0 {
        return true;
    }
    // `as` saturates at u128::MAX, which no count reaches.
    count > limit.floor() as u128
}

/// `int(room // max(1, band + scratch))` with `room = (ram - nbytes) * WORK_SHARE`
/// (imaging.py:831-833): how many workers there is room for. Negative when
/// the levels held already take more than `ram`.
///
/// Python's float `//` is an exact floor, and `room` is `(ram - nbytes) / 2`
/// exactly, so this is the integer floor of `(ram - nbytes) / (2 * per)`.
pub fn room_fit(ram: u64, nbytes: u128, band: u128, scratch: u128) -> i128 {
    debug_assert_eq!(WORK_SHARE, 0.5);
    let per = (band + scratch).max(1) as i128;
    let spare = ram as i128 - nbytes.min(i128::MAX as u128) as i128;
    spare.div_euclid(2 * per)
}

/// Workers for a strip, slab or band plan (imaging.py:827-840): each needs
/// room of its own for what its decoder hands back (`scratch`) and, when the
/// full-size picture isn't held (`top > 0`), a band of `band_h` rows of a
/// `w`-pixel picture to put it in. `nbytes` is the memory already held (the
/// levels; for the engine the frame, `w*h*3`, when `top == 0`). At least 1.
pub fn work_fit(ram: u64, nbytes: u128, band_h: u32, w: u32, top: u32, scratch: u128, workers: usize) -> usize {
    let band = if top > 0 { band_h as u128 * w as u128 * 3 } else { 0 };
    let fit = room_fit(ram, nbytes, band, scratch);
    (workers as i128).min(fit).max(1) as usize
}

/// The PNG header test of `png_size_impossible` on the file's first 26 bytes
/// (or fewer) and its size in bytes.
pub fn png_size_impossible_head(head: &[u8], size: u64) -> Option<(u32, u32)> {
    if head.len() < 26 || &head[..8] != b"\x89PNG\r\n\x1a\n" || &head[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(head[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(head[20..24].try_into().unwrap());
    let depth = head[24] as u128; // not checked, as in Python
    let samples: u128 = match head[25] {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        _ => 1,
    };
    // Rows without their filter byte, as in Python.
    let row = (width as u128 * samples * depth / 8).max(1);
    if height as u128 * row > size as u128 * 1032 {
        Some((width, height))
    } else {
        None
    }
}

/// `(width, height)` when a PNG's header claims more pixels than the file
/// could hold however well they compressed (deflate never does better than
/// 1,032 to 1); None for any other file (formats.png_size_impossible,
/// formats.py:2110-2123). Only the first 26 bytes are read. `file` is the
/// name to open (Header::file); errors are put in the first look's words.
pub fn png_size_impossible(file: &Path) -> Result<Option<(u32, u32)>, Error> {
    if let Some(data) = crate::lent::of(file) {
        return Ok(png_size_impossible_head(&data[..data.len().min(26)], data.len() as u64));
    }
    let mut fh = File::open(file).map_err(|e| open_failed(&e, file))?;
    let head = read_up_to(&mut fh, 26, file)?;
    let size = fh.metadata().map_err(|e| open_failed(&e, file))?.len();
    drop(fh);
    Ok(png_size_impossible_head(&head, size))
}

/// The Damaged error open gives a PNG (or APNG) whose header claims more
/// pixels than the file can hold (imaging.py:754-759, 1231-1235); Ok otherwise.
pub fn refuse_impossible_png(file: &Path) -> Result<(), Error> {
    match png_size_impossible(file)? {
        Some((w, h)) => Err(Error::damaged(messages::png_size_claim(w as u64, h as u64))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// The next picture this thread reads with `or_with_fewer` is refused memory at its end.
        pub(super) static REFUSED: Cell<bool> = const { Cell::new(false) };
    }

    #[test]
    fn fewer_threads_where_memory_is_short() {
        let tries = |workers: usize, cancel: i32, kind: ErrorKind| {
            let (mut with, mut again) = (Vec::new(), 0);
            let got = or_with_fewer(workers, &AtomicI32::new(cancel), |n| { with.push(n); Err::<(), _>(Error::new(kind, "no")) }, || again += 1);
            assert_eq!((got.unwrap_err().kind, again), (kind, with.len() - 1));
            with
        };
        assert_eq!([8, 3, 2, 1].map(|n| tries(n, 0, ErrorKind::Memory)), [vec![8, 2], vec![3, 2], vec![2, 1], vec![1]]);
        assert_eq!((tries(8, 1, ErrorKind::Memory), tries(8, 0, ErrorKind::Damaged)), (vec![8], vec![8]));
        assert_eq!(or_with_fewer(8, &AtomicI32::new(0), Ok, || panic!("it went well")).unwrap(), 8);
    }

    /// The readers that go through it give the same pixels the second time, and those who
    /// follow the load hear that the rows come anew.
    #[test]
    fn a_picture_read_once_more_with_fewer_threads() {
        for name in ["avif_grid_alpha.avif", "jxl_lossless_groups.jxl"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures").join(name);
            let read = |refused: bool| {
                let store = crate::Store::open(&path, Budget { ram: 64 << 30, workers: 4 }).unwrap_or_else(|e| panic!("{name} ({e:?}): run make.py"));
                let frame = store.frame().unwrap();
                REFUSED.set(refused);
                store.load(&frame).unwrap();
                assert!(!REFUSED.get(), "{name} is read some other way");
                // SAFETY: the load has ended.
                (unsafe { frame.rows_shared() }.to_vec(), store.status().resets())
            };
            let (once, twice) = (read(false), read(true));
            assert!(once.0 == twice.0, "{name}: other pixels");
            assert_eq!((once.1, twice.1), (0, 1), "{name}");
        }
    }

    const GB96: u64 = 96 * 1024 * 1024 * 1024;

    /// The formula as imaging.py writes it, in f64. (Windows on Arm counts this
    /// program's logarithms with fewer bits: that of 8 is under 3 by the last one.)
    fn python_deepest(w: u32, h: u32) -> u32 {
        let log2 = |v: f64| (v.max(1.0).log2() + 1e-12) as i64;
        let d = log2(w.max(h) as f64 / 256.0).clamp(0, MAX_LEVELS as i64) as u32;
        d.min(log2(w.min(h) as f64) as u32)
    }

    #[test]
    fn photo_in_plenty_of_memory() {
        let p = LevelPlan::new(5184, 3456, GB96, false);
        assert_eq!((p.deepest, p.top), (4, 0));
        assert_eq!(p.size(0), 5184 * 3456 * 3);
        assert_eq!(p.size(4), 324 * 216 * 3);
    }

    #[test]
    fn long_thin_picture_is_clamped_by_its_short_side() {
        // max/256 = 390.6, log2 8.6: 7 by MAX_LEVELS; log2(100) = 6.64: 6.
        let p = LevelPlan::new(100_000, 100, GB96, false);
        assert_eq!((p.deepest, p.top), (6, 0));
        let p = LevelPlan::new(100, 100_000, GB96, false);
        assert_eq!(p.deepest, 6);
        let p = LevelPlan::new(1_000_000, 1, GB96, false);
        assert_eq!(p.deepest, 0);
        let p = LevelPlan::new(70_000, 3, GB96, false);
        assert_eq!(p.deepest, 1);
    }

    #[test]
    fn small_memory_raises_top() {
        // Levels of 5184 x 3456: 53,747,712 + 13,436,928 + 3,359,232 + 839,808 + 209,952.
        let all = 71_593_632u128;
        let from1 = 17_845_920u128;
        let from2 = 4_408_992u128;
        let p = LevelPlan::new(5184, 3456, 50_000_000, false); // 0.6 ram = 30,000,000
        assert_eq!((p.deepest, p.top), (4, 1));
        assert_eq!(p.held_bytes(), from1);
        let p = LevelPlan::new(5184, 3456, 10_000_000, false); // 6,000,000
        assert_eq!((p.deepest, p.top), (4, 2));
        assert_eq!(p.held_bytes(), from2);
        assert_eq!(LevelPlan::new(5184, 3456, 0, false).top, 4);
        // Beside a reader that keeps much: a level lower, and no more than that needs.
        let two_gb = 1843 << 20;
        let held = |holds: u128| {
            let mut p = LevelPlan::new(24_000, 25_000, two_gb, false);
            let fits = p.beside(two_gb, holds);
            (p.top, fits)
        };
        assert_eq!([0, 900 << 20, 1300 << 20, 1600 << 20, 1700 << 20].map(held), [(1, true), (1, true), (2, true), (3, true), (4, false)]);
        // (One that is held whole stays so, whether there is room or not.)
        let mut p = LevelPlan::new(1000, 1000, 8 << 20, false);
        assert_eq!((p.top, p.beside(8 << 20, 7 << 20), p.top), (0, false, 0));
        // A decoded picture is held whole, whatever the memory.
        let p = LevelPlan::new(5184, 3456, 10_000_000, true);
        assert_eq!((p.deepest, p.top), (4, 0));
        assert_eq!(p.held_bytes(), all);
    }

    #[test]
    fn top_compares_exactly_with_the_share() {
        // Levels 1-4 of 5184 x 3456 take 17,845,920 bytes. Top stops at 1 once
        // they are not more than 0.6 * ram (values checked in Python).
        let from1 = 17_845_920u64;
        assert_eq!(LevelPlan::new(5184, 3456, 29_743_201, false).top, 1); // 17845920.599999998
        // 0.6 * 29_743_200 is 17,845,920.0 exactly: not more than the share, so top 1.
        assert_eq!(29_743_200f64 * 0.6, from1 as f64);
        assert_eq!(LevelPlan::new(5184, 3456, 29_743_200, false).top, 1);
        assert_eq!(LevelPlan::new(5184, 3456, 29_743_199, false).top, 2); // 17845919.4
        assert!(!exceeds(10, 10.0));
        assert!(exceeds(11, 10.0));
        assert!(!exceeds(10, 10.5));
        assert!(exceeds(11, 10.5));
        assert!(exceeds(0, -1.0));
    }

    #[test]
    fn deepest_matches_the_float_formula() {
        let mut sides = vec![0u32, 1, 2, 3, 255, 256, 257, 511, 512, 513, 5184, 3456, 65_500, u32::MAX];
        for b in 0..32 {
            let p = 1u32 << b;
            sides.extend([p - 1, p, p.saturating_add(1)]);
        }
        for &w in &sides {
            for &h in &sides {
                let p = LevelPlan::new(w, h, GB96, false);
                assert_eq!(p.deepest, python_deepest(w, h), "{w} x {h}");
            }
        }
    }

    #[test]
    fn a_small_pc_works_with_all_its_cores() {
        assert_eq!([None, Some(1), Some(2), Some(3), Some(4), Some(8)].map(worker_count_for), [4, 2, 2, 3, 4, 8]);
        assert_eq!([9, 16, 32, 64, 1024].map(|n| worker_count_for(Some(n))), [8, 14, 28, 32, 32]);
        // From 9 on it is imaging.py's formula.
        for cpus in 9..=256usize {
            let c = cpus as i64;
            let py = 2.max(32.min(c - 1.max(c / 8))) as usize;
            assert_eq!(worker_count_for(Some(cpus)), py);
        }
        let n = worker_count();
        assert!((2..=32).contains(&n));
    }

    #[test]
    fn budget_now_is_sane() {
        let b = Budget::now();
        assert!(b.ram > 0);
        assert_eq!(b.workers, worker_count());
    }

    #[test]
    fn work_fit_as_python() {
        // Plenty of room: the workers asked for.
        assert_eq!(work_fit(GB96, 53_747_712, 128, 5184, 0, 1 << 20, 28), 28);
        // top > 0: each worker needs a band of 128 rows too.
        let band = 128u128 * 5184 * 3;
        let ram = 10_000_000u64;
        let nbytes = 4_408_992u128;
        let fit = ((ram as u128 - nbytes) / 2 / (band + 1000)) as usize;
        assert_eq!(fit, 1);
        assert_eq!(work_fit(ram, nbytes, 128, 5184, 2, 1000, 28), fit);
        // No room at all, or less than none: still one worker.
        assert_eq!(room_fit(100, 1000, 0, 10), -45);
        assert_eq!(work_fit(100, 1000, 128, 5184, 0, 10, 28), 1);
        assert_eq!(room_fit(0, 0, 0, 0), 0);
        assert_eq!(work_fit(0, 0, 128, 5184, 0, 0, 28), 1);
        // max(1, band + scratch) when both are 0: room itself.
        assert_eq!(room_fit(101, 0, 0, 0), 50);
        // Python's floor division rounds negative rooms down.
        assert_eq!(room_fit(0, 3, 0, 1), -2);
        // Never more workers than asked for.
        assert_eq!(work_fit(GB96, 0, 128, 10, 1, 0, 5), 5);
    }

    fn ihdr(w: u32, h: u32, depth: u8, colour: u8) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        v.extend(w.to_be_bytes());
        v.extend(h.to_be_bytes());
        v.extend([depth, colour]);
        v
    }

    #[test]
    fn png_size_claims() {
        let head = ihdr(20_000, 20_000, 8, 2);
        assert_eq!(png_size_impossible_head(&head, 1024), Some((20_000, 20_000)));
        // 1,200,000,000 bytes of pixels need more than 1,162,791 bytes of file.
        assert_eq!(png_size_impossible_head(&head, 1_162_790), Some((20_000, 20_000)));
        assert_eq!(png_size_impossible_head(&head, 1_162_791), None);
        // Too short, not a PNG, not IHDR first.
        assert_eq!(png_size_impossible_head(&head[..25], 0), None);
        let mut bad = head.clone();
        bad[0] = 0;
        assert_eq!(png_size_impossible_head(&bad, 0), None);
        let mut bad = head.clone();
        bad[12..16].copy_from_slice(b"IHDr");
        assert_eq!(png_size_impossible_head(&bad, 0), None);
        // Depth is not checked: 0 bits still counts a byte a row.
        assert_eq!(png_size_impossible_head(&ihdr(1, 1033, 0, 0), 1), Some((1, 1033)));
        assert_eq!(png_size_impossible_head(&ihdr(1, 1032, 0, 0), 1), None);
        // An unknown colour type counts one sample.
        assert_eq!(png_size_impossible_head(&ihdr(8, 1033, 8, 9), 8), Some((8, 1033)));
        assert_eq!(png_size_impossible_head(&ihdr(8, 1032, 8, 9), 8), None);
        // The largest claim (about 2.4e21 bytes) does not overflow: it is
        // impossible in a 1 TiB file and possible in the largest one.
        assert_eq!(
            png_size_impossible_head(&ihdr(u32::MAX, u32::MAX, 255, 6), 1 << 40),
            Some((u32::MAX, u32::MAX))
        );
        assert_eq!(png_size_impossible_head(&ihdr(u32::MAX, u32::MAX, 255, 6), u64::MAX), None);
        // RGBA at 16 bits: 8 bytes a pixel.
        assert_eq!(png_size_impossible_head(&ihdr(1000, 1000, 16, 6), 8_000_000 / 1032), Some((1000, 1000)));
        assert_eq!(png_size_impossible_head(&ihdr(1000, 1000, 16, 6), 8_000_000 / 1032 + 1), None);
        // A zero-sized claim is never impossible.
        assert_eq!(png_size_impossible_head(&ihdr(0, 0, 8, 2), 26), None);
    }
}
