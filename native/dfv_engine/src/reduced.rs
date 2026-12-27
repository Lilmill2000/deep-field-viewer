//! Pictures too big for memory, held reduced (PHASE4_DESIGN 9, decision 27;
//! Python's `top > 0`, imaging.py:1293-1315, 1525-1546).
//!
//! - `LevelSink`: the load's rows of level 0 halved down to level `top` as
//!   they come (dfv_core's `half_rgb8`, the arithmetic of `_half` and of the
//!   viewer's levels), written into the held frame (level `top`). Level 0
//!   is never held: a band of it lives in a buffer of the task's own.
//! - `spill_frame`: a frame for a decoder that has to unpack the whole
//!   picture before it hands over a row (`Plan::Whole`, `Plan::Png`): the
//!   mapping of a scratch file that is deleted when the frame goes, so its
//!   pages are the file's, not the process's commit, and rows already halved
//!   leave the working set.
//! - `RegionReader`: rows and columns of level 0 decoded again from the file,
//!   for a view at 100 % (or any zoom finer than level `top`): Python's
//!   `_to_vips` behaviour without libvips (PHASE4_DESIGN 9, "100 % zoom").

use std::collections::{hash_map::Entry, HashMap};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::AtomicI32;
use std::sync::Mutex;

use crate::big::Marks;
use crate::budget::{work_fit, Budget, LevelPlan};
use crate::error::{Error, ErrorKind};
use crate::mapped::Reading;
use crate::messages;
use crate::room;
use crate::sink::{rows_in, Frame, RowSink};
use crate::store::{Fill, Header, Plan};
use crate::work::{or_no_memory, run_tasks};
use crate::RAM_SHARE;

/// Halve `n` rows of `w` pixels (`stride` apart) `times` times: the rows of
/// the level `times` below, packed (`(w >> times) * 3` bytes a row, `n >>
/// times` rows). Each halving as `_half`: `(a + b + c + d + 2) >> 2`.
fn halve_down(src: &[u8], stride: usize, w: u32, n: u32, times: u32) -> Result<Vec<u8>, Error> {
    let mut cur: Option<Vec<u8>> = None;
    let (mut cw, mut cn) = (w, n);
    for _ in 0..times {
        let (ow, on) = (cw / 2, cn / 2);
        let len = ow as usize * on as usize * 3;
        let mut out = Vec::new();
        out.try_reserve_exact(len).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        out.resize(len, 0);
        if ow > 0 && on > 0 {
            let (s, st) = match &cur {
                Some(c) => (&c[..], cw as usize * 3),
                None => (src, stride),
            };
            dfv_core::api::half_rgb8(s, st, ow, on, &mut out, ow as usize * 3).map_err(|e| Error::internal(e.message))?;
        }
        cur = Some(out);
        (cw, cn) = (ow, on);
    }
    cur.map_or_else(|| room::copied(src), Ok)
}

/// A group of `2**top` rows of level 0 of which only some have come.
struct Part {
    rows: Vec<u8>,
    got: Vec<bool>,
}

/// Takes rows of level 0 (`width` x `height`, upright as held) and writes
/// level `top` of them into `out` (`width >> top` x `height >> top`). Rows
/// may come in any order, in runs of any height, and again from the top (a
/// load that starts again): a level-`top` row is made once all the `2**top`
/// rows it comes from are in. A band whose rows are a multiple of `2**top`
/// and start on one (every plan's: their bands are multiples of 128) makes
/// its level rows in the call that brings it, so they are in before the
/// band is marked done.
pub(crate) struct LevelSink<'a> {
    out: &'a Frame,
    top: u32,
    width: u32,
    /// Level-`top` rows (`height >> top`).
    rows: u32,
    parts: Mutex<HashMap<u32, Part>>,
}

impl<'a> LevelSink<'a> {
    pub(crate) fn new(out: &'a Frame, top: u32, width: u32, height: u32) -> Result<LevelSink<'a>, Error> {
        if top == 0 || out.width() != width >> top || out.height() != height >> top {
            return Err(Error::internal("the held frame is not the reduced level's size"));
        }
        Ok(LevelSink { out, top, width, rows: height >> top, parts: Mutex::new(HashMap::new()) })
    }

    fn g(&self) -> u32 {
        1 << self.top
    }

    /// Level rows `q0..q1` from level-0 rows starting at `src` (`stride` apart).
    fn make(&self, q0: u32, q1: u32, src: &[u8], stride: usize) -> Result<(), Error> {
        let q1 = q1.min(self.rows);
        if q0 >= q1 {
            return Ok(());
        }
        // A few level rows at a time keeps the halving's buffers small.
        let step = (64 >> self.top).max(1);
        let mut q = q0;
        while q < q1 {
            let e = (q + step).min(q1);
            let from = ((q - q0) * self.g()) as usize * stride;
            let level = halve_down(&src[from..], stride, self.width, (e - q) * self.g(), self.top)?;
            // SAFETY: level rows q..e come from level-0 rows only this call
            // (or the one completing their group, under the lock) has.
            unsafe { self.out.write_rows(q, &level[..(e - q) as usize * self.out.stride()]) }?;
            q = e;
        }
        Ok(())
    }
}

impl RowSink for LevelSink<'_> {
    fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), Error> {
        let row = self.width as usize * 3;
        if stride < row {
            return Err(Error::internal("rows shorter than the picture's"));
        }
        let n = rows_in(rows.len(), row, stride) as u32;
        let y1 = y0 + n;
        let g = self.g();
        // Whole groups in this run.
        let (q0, q1) = (y0.div_ceil(g), y1 / g);
        if q0 < q1 {
            self.make(q0, q1, &rows[((q0 * g - y0) as usize) * stride..], stride)?;
        }
        // The rows of groups this run has only part of.
        let edge = |q: u32| -> Result<(), Error> {
            if q >= self.rows {
                return Ok(());
            }
            let mut parts = self.parts.lock().unwrap_or_else(|p| p.into_inner());
            let part = match parts.entry(q) {
                Entry::Occupied(part) => part.into_mut(),
                Entry::Vacant(none) => none.insert(Part { rows: room::filled(g as usize * row)?, got: vec![false; g as usize] }),
            };
            for y in (q * g).max(y0)..((q + 1) * g).min(y1) {
                let i = (y - q * g) as usize;
                let s = (y - y0) as usize * stride;
                part.rows[i * row..(i + 1) * row].copy_from_slice(&rows[s..s + row]);
                part.got[i] = true;
            }
            if part.got.iter().all(|&b| b) {
                let part = parts.remove(&q).expect("the part just filled");
                self.make(q, q + 1, &part.rows, row)?;
            }
            Ok(())
        };
        if y0 % g != 0 {
            edge(y0 / g)?;
        }
        if y1 % g != 0 && (y0 % g == 0 || y1 / g != y0 / g) && y1 > y0 {
            edge(y1 / g)?;
        }
        Ok(())
    }
}

/// What keeps a scratch file's mapping (`spill_frame`) alive.
struct Spilled {
    view: usize,
    #[cfg(windows)]
    _file: std::fs::File,
    #[cfg(not(windows))]
    len: usize,
}

impl Drop for Spilled {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: the view mapped in `spill_frame`, unmapped once, here.
        unsafe {
            crate::sys::unmap(self.view as *const u8);
        }
        #[cfg(not(windows))]
        // SAFETY: the mapping `sys::scratch` made in `spill_frame`, given back once, here.
        unsafe {
            crate::sys::unmap(self.view as *const u8, self.len);
        }
    }
}

/// A black `w` x `h` frame in a scratch file's mapping (in the temp folder,
/// deleted when the frame goes): the whole picture a decoder has to unpack
/// before it hands over a row, without taking that much of the process's
/// commit. A Memory error when the system gives no such file or mapping; a
/// disk without room for it, or a folder that isn't there, is told as that.
///
/// `beside`: a folder to try when the temp folder won't do.
pub(crate) fn spill_frame(w: u32, h: u32, beside: Option<&Path>) -> Result<Frame, Error> {
    let no = || Error::memory(messages::NO_MEMORY_TO_READ);
    let len = (w as u64).checked_mul(h as u64).and_then(|n| n.checked_mul(3)).ok_or_else(no)?;
    if len == 0 {
        return Err(Error::value(messages::NO_PIXELS));
    }
    let full = |e: &std::io::Error| matches!(e.kind(), std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded);
    let (ptr, keep) = scratch(len, beside).map_err(|e| match e.kind() {
        _ if full(&e) => Error::new(ErrorKind::Os, messages::no_room_to_unpack(len)),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => Error::new(ErrorKind::Os, messages::NO_PLACE_TO_UNPACK),
        _ => no(),
    })?;
    // SAFETY: `len` writable bytes, zero (a new file's), alive while `keep`
    // is, and only the frame writes them.
    unsafe { Frame::spill(ptr, w, h, Box::new(keep)) }
}

/// A new scratch file of `len` zeros, mapped: in the temp folder, else in
/// `beside`. The error is that of the first folder which was full, else the last.
#[cfg(windows)]
fn scratch(len: u64, beside: Option<&Path>) -> std::io::Result<(NonNull<u8>, Spilled)> {
    let first = match temp_folder().and_then(|folder| scratch_in(&folder, len)) {
        Err(e) => e,
        made => return made,
    };
    let Some(beside) = beside else { return Err(first) };
    scratch_in(beside, len).map_err(|e| if first.kind() == std::io::ErrorKind::StorageFull { first } else { e })
}

/// `std::env::temp_dir`, which ends the program when Windows has no memory to say it
/// (error 8, at 1 of 2,284 limits of tests_native/test_low_memory_all.py: P6-L8).
#[cfg(windows)]
fn temp_folder() -> std::io::Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut name = [0u16; 262];
    // SAFETY: a buffer that is told with its length.
    match unsafe { windows::Win32::Storage::FileSystem::GetTempPathW(Some(&mut name)) } as usize {
        0 => Err(std::io::Error::last_os_error()),
        n if n < name.len() => Ok(std::ffi::OsString::from_wide(&name[..n]).into()),
        _ => Ok(std::env::temp_dir()),
    }
}

#[cfg(windows)]
fn scratch_in(folder: &Path, len: u64) -> std::io::Result<(NonNull<u8>, Spilled)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
    let no_place = || std::io::Error::from(std::io::ErrorKind::OutOfMemory);
    let size = usize::try_from(len).map_err(|_| no_place())?;
    let name = folder.join(format!("dfv-reduced-{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    // (Windows deletes it with its last handle, however the program ends.)
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .attributes(FILE_ATTRIBUTE_TEMPORARY)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(crate::paths::long_path(&name))?;
    file.set_len(len)?;
    // (A disk that fails under it is told by `Frame::kept`.)
    let ptr = crate::sys::map(&file, size, true).and_then(NonNull::new).ok_or_else(no_place)?;
    Ok((ptr, Spilled { view: ptr.as_ptr() as usize, _file: file }))
}

#[cfg(not(windows))]
fn scratch(len: u64, beside: Option<&Path>) -> std::io::Result<(NonNull<u8>, Spilled)> {
    let no_place = || std::io::Error::from(std::io::ErrorKind::OutOfMemory);
    let len = usize::try_from(len).map_err(|_| no_place())?;
    let ptr = NonNull::new(crate::sys::scratch(len, beside)?).ok_or_else(no_place)?;
    Ok((ptr, Spilled { view: ptr.as_ptr() as usize, len }))
}

/// Level 0 of a picture held reduced, read again from its file a few rows
/// at a time (the view at 100 %, PHASE4_DESIGN 9). Made once per picture
/// (`Store::region_reader`): it holds its own plan, and so the file open.
pub struct RegionReader {
    header: Header,
    plan: Plan,
    reading: Reading,
    ram: u64,
}

impl RegionReader {
    /// A reader for the picture `header` names, planned again as `open` plans
    /// it. Only plans that decode band by band can give a region (a TIFF's
    /// strips or tiles, an uncompressed TIFF's mapping, a slab PNG, a
    /// picture read a few rows at a time); any other is refused (the viewer
    /// then shows level `top` there, as Python does). `marks`: the places in the
    /// file that its load has found (`Fill::marks`).
    pub(crate) fn new(header: &Header, budget: Budget, marks: Option<&Marks>) -> Result<RegionReader, Error> {
        // (Memory that has come free since would have a TIFF of tall strips read whole.)
        let all = LevelPlan::new(header.width, header.height, u64::MAX, false).held_bytes() as f64;
        let few = Budget { ram: budget.ram.min((all / RAM_SHARE) as u64 - 1), ..budget };
        let reading = Reading::default();
        let planned = |budget, few| {
            reading.run(|| match crate::big::plan(&header.path, header.kind, budget, true)? {
                Some(rows) => Ok(rows),
                None => crate::planner::plan(&header.path, Some(header.kind), few),
            })
        };
        let can = |(h, plan): &(Header, Plan)| matches!(plan, Plan::Bands { .. } | Plan::View { .. }) && h.stored_size() == stored(header);
        let found = planned(budget, few)?;
        if !can(&found) {
            // (With less memory than when it was opened its rows may not be to be had: then
            // that is what is said. So it is asked what there would be with enough. P6-L10.)
            drop(found);
            let enough = Budget { ram: u64::MAX >> 8, ..budget };
            return Err(match planned(enough, few) {
                Ok(found) if can(&found) => Error::memory(messages::NO_MEMORY_TO_READ),
                _ => Error::internal("this picture's reader can't read a region"),
            });
        }
        let (h, mut plan) = found;
        if let (Plan::Bands { fill, .. }, Some(marks)) = (&mut plan, marks) {
            fill.go_by(marks);
        }
        Ok(RegionReader { header: h, plan, reading, ram: budget.ram })
    }

    /// The picture's size as held (stored: a picture held reduced is shown
    /// as its file stores it, as Python does).
    pub fn size(&self) -> (u32, u32) {
        self.header.stored_size()
    }

    /// Level-0 pixels of columns `x0..x1`, rows `y0..y1`, RGB8 packed
    /// (`(x1 - x0) * 3` bytes a row), decoded on up to `workers` of the pool.
    pub fn read(&self, x0: u32, y0: u32, x1: u32, y1: u32, cancel: &AtomicI32, workers: usize) -> Result<Vec<u8>, Error> {
        let (sw, sh) = self.size();
        let (x1, y1) = (x1.min(sw), y1.min(sh));
        if x0 >= x1 || y0 >= y1 {
            return Err(Error::value(messages::NO_PIXELS));
        }
        let (fill, scratch): (&dyn Fill, u128) = match &self.plan {
            Plan::Bands { fill, scratch } => (fill.as_ref(), *scratch),
            Plan::View { view } => (view.as_ref(), 0),
            _ => return Err(Error::internal("this picture's reader can't read a region")),
        };
        let band_h = self.header.band_h.max(1);
        let (b0, b1) = (y0 / band_h, (y1 - 1) / band_h);
        let (rw, row) = ((x1 - x0) as usize * 3, sw as usize * 3);
        let mut out = Vec::new();
        out.try_reserve_exact(rw * (y1 - y0) as usize).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        out.resize(rw * (y1 - y0) as usize, 0);
        let base = out.as_mut_ptr() as usize;
        let tasks = (b1 - b0 + 1) as usize;
        // (Each holds a band, which of a very wide picture is much.)
        let workers = work_fit(self.ram, 0, band_h, sw, 1, scratch, workers.clamp(1, tasks));
        let read = |i: usize| {
            let b = b0 + i as u32;
            let (ry0, ry1) = (b * band_h, sh.min(b * band_h + band_h));
            let mut buf = Vec::new();
            buf.try_reserve_exact((ry1 - ry0) as usize * row).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
            buf.resize((ry1 - ry0) as usize * row, 0);
            fill.fill_or_stop(&mut buf, row, ry0, ry1, cancel)?;
            for y in ry0.max(y0)..ry1.min(y1) {
                let s = (y - ry0) as usize * row + x0 as usize * 3;
                let d = (y - y0) as usize * rw;
                // SAFETY: row y of `out` belongs to band b only (bands are
                // disjoint, each a task of its own), inside `out`.
                unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr().add(s), (base as *mut u8).add(d), rw) };
            }
            Ok(())
        };
        or_no_memory(cancel, messages::NO_MEMORY_TO_READ, || self.reading.run(|| run_tasks(tasks, fill.workers(workers).clamp(1, tasks), cancel, read)))?;
        Ok(out)
    }
}

fn stored(h: &Header) -> (u32, u32) {
    h.stored_size()
}

/// Whether `path` is the file a reader reads (for the tests).
#[allow(dead_code)]
pub(crate) fn reads(r: &RegionReader, path: &Path) -> bool {
    r.header.path == path
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::how::{self, How};
    use crate::store::Store;

    fn picture(w: u32, h: u32, seed: u32) -> Vec<u8> {
        let mut s = seed | 1;
        (0..w as usize * h as usize * 3)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                (s >> 24) as u8
            })
            .collect()
    }

    /// The level `top` of a whole picture, halved `top` times.
    fn level(img: &[u8], w: u32, h: u32, top: u32) -> Vec<u8> {
        halve_down(img, w as usize * 3, w, h, top).unwrap()
    }

    /// P6-L10: with less memory than when it was opened, a picture's reader of regions is
    /// refused for that, and not as one that can't read any.
    #[test]
    fn a_region_refused_for_memory_says_so() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/fixtures");
        let mut wrong = Vec::new();
        let mut tried = 0;
        let Ok(files) = std::fs::read_dir(&folder) else { return println!("no fixtures: not looked at") };
        for file in files.flatten().map(|f| f.path()).filter(|f| f.is_file()) {
            let whole = Store::open_held(&file, Budget { ram: 1 << 32, workers: 2 }).ok().map(|s| s.header().clone());
            let Some(h) = whole.filter(|h| h.top == 0 && h.sizeless.is_none()) else { continue };
            let all = LevelPlan::new(h.width, h.height, u64::MAX, false).held_bytes() as f64 / RAM_SHARE;
            for share in [0.9, 0.5, 0.2] {
                let Ok(store) = Store::open_held(&file, Budget { ram: (all * share) as u64, workers: 2 }) else { continue };
                let h = store.header();
                let with = |ram: f64| how::planning(How { held: false, ..h.asked }, || RegionReader::new(h, Budget { ram: (ram as u64).max(2), workers: 2 }, None));
                // (With enough it can; many a JPEG can't at all.)
                if h.top == 0 || with(1e18).is_err() {
                    continue;
                }
                for less in [1.0, 0.5, 0.2, 0.05, 0.01, 0.001] {
                    tried += 1;
                    if let Err(e) = with(all * share * less).map(drop) {
                        if !matches!(e.kind, crate::error::ErrorKind::Memory | crate::error::ErrorKind::TooBig) {
                            wrong.push(format!("{}, {share} x {less}: {:?} {}", file.file_name().unwrap().to_string_lossy(), e.kind, e.reason));
                        }
                    }
                }
            }
        }
        println!("{tried} tried");
        assert!(wrong.is_empty(), "{} of {tried}:\n{}", wrong.len(), wrong.join("\n"));
    }

    /// P4-13: whatever the runs and their order (bands, runs that cut
    /// groups, rows given again), the held level is the whole picture's
    /// level `top` exactly.
    #[test]
    fn level_sink_equals_the_whole_pictures_level() {
        for (w, h, top) in [(1031u32, 777u32, 1u32), (517, 300, 2), (300, 1025, 3), (64, 70, 6)] {
            let img = picture(w, h, w ^ h);
            let want = level(&img, w, h, top);
            let row = w as usize * 3;
            for runs in [vec![128u32], vec![64, 37, 128, 5], vec![1], vec![h]] {
                let mut out = Frame::new(w >> top, h >> top).unwrap();
                let sink = LevelSink::new(&out, top, w, h).unwrap();
                let mut cuts = vec![0u32];
                let mut i = 0;
                while *cuts.last().unwrap() < h {
                    let next = (*cuts.last().unwrap() + runs[i % runs.len()]).min(h);
                    cuts.push(next);
                    i += 1;
                }
                // Backwards, then all again in order (a load starting again).
                let spans: Vec<(u32, u32)> = cuts.windows(2).map(|c| (c[0], c[1])).rev().collect();
                for &(a, b) in spans.iter().chain(spans.iter().rev()) {
                    // Rows a stride wider than the picture's, as a task's buffer may be.
                    let stride = row + 6;
                    let mut buf = vec![0xAAu8; (b - a) as usize * stride];
                    for y in a..b {
                        buf[(y - a) as usize * stride..][..row].copy_from_slice(&img[y as usize * row..(y as usize + 1) * row]);
                    }
                    sink.put(a, &buf[..(b - a - 1) as usize * stride + row], stride).unwrap();
                }
                assert!(sink.parts.lock().unwrap().is_empty(), "{w} x {h} top {top}: groups left half made");
                assert_eq!(out.rows(), &want[..], "{w} x {h} top {top} runs {runs:?}");
            }
        }
    }

    #[test]
    fn level_sink_wants_the_reduced_size() {
        let f = Frame::new(10, 10).unwrap();
        assert!(LevelSink::new(&f, 1, 20, 21).is_ok());
        assert!(LevelSink::new(&f, 1, 22, 20).is_err());
        assert!(LevelSink::new(&f, 0, 10, 10).is_err());
    }

    #[test]
    fn a_disk_without_room_is_told_of_and_nothing_stays() {
        let beside = std::env::temp_dir().join(format!("dfv-no-room-{}", std::process::id()));
        std::fs::create_dir_all(&beside).unwrap();
        // 12 TB. (NTFS has no files over 16.)
        let e = spill_frame(2_000_000, 2_000_000, Some(&beside)).err().unwrap();
        assert_eq!(e.kind, ErrorKind::Os);
        assert!(e.reason.contains("there is no room for that: it takes about ") && e.reason.contains("Free some disk space"), "{}", e.reason);
        assert_eq!(std::fs::read_dir(&beside).unwrap().count(), 0);
        std::fs::remove_dir_all(&beside).unwrap();
    }

    #[test]
    fn a_spill_frame_takes_rows_and_lets_them_go() {
        let f = spill_frame(300, 200, None).unwrap();
        let rows = picture(300, 200, 7);
        f.put(0, &rows, 900).unwrap();
        f.release_rows(0, 200);
        let mut f = f;
        assert_eq!(f.rows(), &rows[..]);
    }
}
