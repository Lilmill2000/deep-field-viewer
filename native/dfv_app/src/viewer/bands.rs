//! Zoom levels, built band by band once a view wants them (PHASE3_DESIGN
//! §5.2, PHASE4_DESIGN 4.3), and the slow sink of the progressive-display
//! test.
//!
//! P4-6: a picture's levels take no memory until they are wanted
//! (`Levels::want`): the view draws level `level_for` gives from level 0 on
//! the fly until then (`render::Source::halved`, the same pixels). The
//! window wants them when a view other than the picture's first look needs a
//! level (a zoom, a pan, a resize), for a hand-off, and from the first frame
//! for a picture above 100 MP (`EAGER_PX`), whose every move needs one. All
//! levels are built together once wanted: levels 2 and down are a third of
//! level 1's bytes, and one pass keeps one flag per unit.
//!
//! Python builds every level of a band as soon as the band is decoded
//! (`_pyramid`, imaging.py:1532-1546): band `b` of level 0 (rows
//! `band_h * b` on) gives rows `(band_h * b) >> k` of level `k`, each level
//! the one above halved with `(a + b + c + d + 2) >> 2` (`_half`, the same
//! arithmetic as dfv_core's `half_rgb8`). The engine never builds levels
//! during a load (SPEED_PLAN 1.1), so the viewer does it, from the first
//! frame on: a watcher thread (`dfv-levels`) waits for bands, halves each new
//! one down through every level on dfv_core's pool, and tells the window
//! (`WM_APP_BANDS`, at most one in its queue).
//!
//! All the levels of a band are built by one task, so one flag per band says
//! they are in (the design's per-level flags would always be set together).
//! A band's rows halve cleanly when `band_h` is a multiple of `2**deepest`
//! (BAND = 128 = 2**MAX_LEVELS; a JPEG's or PNG's bands are multiples of it
//! or not): when it is not, the levels are built once the whole picture is
//! in, as one unit.

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use dfv_engine::{Error, Frame, RowSink, RowsMut, Status, Store};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

/// Pictures with more pixels than this have their levels built from the
/// first frame on (PHASE4_DESIGN 4.3: every move of such a picture needs a
/// level); smaller ones when a view first wants one.
pub const EAGER_PX: u64 = 100_000_000;

/// Whether a `w` x `h` picture's levels are built from the first frame on.
pub fn eager(w: u32, h: u32) -> bool {
    w as u64 * h as u64 > EAGER_PX
}
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// One level's pixels: `w` x `h` RGB8, rows packed, zeroed lazily by the OS.
struct LevelBuf {
    ptr: *mut u8,
    len: usize,
    w: u32,
    h: u32,
}

impl LevelBuf {
    fn new(w: u32, h: u32) -> Option<LevelBuf> {
        let len = w as usize * h as usize * 3;
        if len == 0 {
            return None;
        }
        let layout = Layout::array::<u8>(len).ok()?;
        // SAFETY: a non-zero size.
        let ptr = unsafe { alloc_zeroed(layout) };
        (!ptr.is_null()).then_some(LevelBuf { ptr, len, w, h })
    }

    fn stride(&self) -> usize {
        self.w as usize * 3
    }
}

impl Drop for LevelBuf {
    fn drop(&mut self) {
        // SAFETY: allocated in `new` with this layout.
        unsafe { dealloc(self.ptr, Layout::array::<u8>(self.len).unwrap()) };
    }
}

/// Levels 1 to `deepest` of a picture (level 0 is the engine's Frame), and
/// which of their units (bands, or the whole picture) are built.
pub struct Levels {
    pub width: u32,
    pub height: u32,
    pub deepest: u32,
    /// Level-0 rows per unit.
    unit_h: u32,
    /// Bands of the load per unit: 1, or every band (one unit).
    whole: bool,
    /// Level k at index k - 1; made by `want`.
    bufs: Vec<OnceLock<LevelBuf>>,
    /// The levels are wanted (their memory is there): `want` was called.
    on: AtomicBool,
    built: Vec<AtomicBool>,
    /// A task is building the unit (`build` claims it: the builder thread
    /// and a hand-off's `build_all` may both reach it).
    busy: Vec<AtomicBool>,
    built_count: AtomicUsize,
    /// +1 each time every unit is thrown away (the load started again).
    pub cleared: AtomicU64,
}

// SAFETY: the buffers are written only by the builder, one task per unit
// (disjoint rows, claimed through `busy`), before the unit's flag is set with
// Release; they are read only for units whose flag is seen set with Acquire.
unsafe impl Send for Levels {}
unsafe impl Sync for Levels {}

impl Levels {
    /// The levels of a `w` x `h` picture loaded in bands of `band_h` rows
    /// (`bands` of them), not wanted yet: no memory. None when there are
    /// none (`deepest` 0).
    pub fn new(w: u32, h: u32, deepest: u32, band_h: u32, bands: usize) -> Option<Levels> {
        if deepest == 0 || bands == 0 || band_h == 0 {
            return None;
        }
        let whole = band_h % (1 << deepest) != 0;
        let (unit_h, units) = if whole { (h, 1) } else { (band_h, bands) };
        Some(Levels {
            width: w,
            height: h,
            deepest,
            unit_h,
            whole,
            bufs: (0..deepest).map(|_| OnceLock::new()).collect(),
            on: AtomicBool::new(false),
            built: (0..units).map(|_| AtomicBool::new(false)).collect(),
            busy: (0..units).map(|_| AtomicBool::new(false)).collect(),
            built_count: AtomicUsize::new(0),
            cleared: AtomicU64::new(0),
        })
    }

    /// The levels of a picture whose level 0 is `frame` (not wanted yet).
    pub fn for_frame(frame: &Frame, deepest: u32, band_h: u32, bands: usize) -> Option<Levels> {
        Levels::new(frame.width(), frame.height(), deepest, band_h, bands)
    }

    /// Want the levels: their memory is had (once). False when it can't be
    /// (level 0 is then drawn from, halved on the fly, at every zoom).
    pub fn want(&self) -> bool {
        if self.on.load(Ordering::Acquire) {
            return true;
        }
        for k in 1..=self.deepest {
            let slot = &self.bufs[k as usize - 1];
            if slot.get().is_none() {
                let Some(b) = LevelBuf::new(self.width >> k, self.height >> k) else { return false };
                // (Another caller's buffer, if it was first, is kept; this one goes.)
                let _ = slot.set(b);
            }
        }
        self.on.store(true, Ordering::Release);
        true
    }

    /// Whether `want` has been called (and had the memory).
    pub fn wanted(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    /// The bytes the levels hold now (0 until wanted).
    pub fn bytes(&self) -> u64 {
        self.bufs.iter().filter_map(|b| b.get()).map(|b| b.len as u64).sum()
    }

    /// The bytes level `k` holds now (0 until wanted).
    pub fn level_bytes(&self, k: u32) -> u64 {
        k.checked_sub(1).and_then(|i| self.bufs.get(i as usize)).and_then(|b| b.get()).map_or(0, |b| b.len as u64)
    }

    fn buf(&self, k: u32) -> Option<&LevelBuf> {
        self.bufs.get(k.checked_sub(1)? as usize)?.get()
    }

    pub fn units(&self) -> usize {
        self.built.len()
    }

    /// Units whose levels are all built as far as they are wanted: every
    /// unit while they are not wanted (nothing is to be built; the view
    /// draws the level it needs from level 0), else the units built.
    pub fn built(&self) -> usize {
        if !self.wanted() {
            return self.units();
        }
        self.built_count.load(Ordering::Acquire)
    }

    /// Every unit's levels are built (wanted, and all in).
    pub fn all_in(&self) -> bool {
        self.wanted() && self.built_count.load(Ordering::Acquire) == self.units()
    }

    /// The size of level `k`.
    pub fn size(&self, k: u32) -> (u32, u32) {
        (self.width >> k, self.height >> k)
    }

    /// Whether unit `u`'s level-0 rows are all in.
    fn unit_ready(&self, u: usize, status: &Status) -> bool {
        if self.whole {
            status.bands_left() == 0 && (0..status.bands()).all(|b| status.band_done(b))
        } else {
            status.band_done(u)
        }
    }

    /// Rows `r0..r1` of level `k` (1..=deepest), when every unit they come
    /// from is built.
    pub fn rows(&self, k: u32, r0: u32, r1: u32) -> Option<&[u8]> {
        let buf = self.buf(k)?;
        if r0 >= r1 || r1 > buf.h {
            return None;
        }
        let u0 = ((r0 as u64) << k) / self.unit_h as u64;
        let u1 = ((((r1 as u64) << k) - 1) / self.unit_h as u64).min(self.built.len() as u64 - 1);
        if !(u0..=u1).all(|u| self.built[u as usize].load(Ordering::Acquire)) {
            return None;
        }
        let s = buf.stride();
        // SAFETY: inside the buffer; those rows are built and no longer written.
        Some(unsafe { std::slice::from_raw_parts(buf.ptr.add(r0 as usize * s), (r1 - r0) as usize * s) })
    }

    /// Build every unit not built yet whose rows are in, at once, on the
    /// calling thread and up to `workers - 1` threads of dfv_core's pool
    /// (the next-picture cache, §9: its load has ended). True when every
    /// unit is built.
    pub fn build_all(&self, frame: &Frame, status: &Status, workers: usize) -> bool {
        let units = self.units();
        let next = AtomicUsize::new(0);
        let work = || loop {
            let u = next.fetch_add(1, Ordering::Relaxed);
            if u >= units || status.cancelled() {
                break;
            }
            // Each unit is handed out once, so built by one task only.
            if !self.built[u].load(Ordering::Acquire) && self.unit_ready(u, status) {
                let _ = self.build(u, frame, status);
            }
        };
        // At most `workers`, and only as many as the rows fill (PHASE4_DESIGN 3.6).
        let rows = units * self.unit_h as usize;
        let workers = dfv_engine::work::workers_for_in(rows, dfv_engine::work::LEVEL_ROWS, workers).clamp(1, units.max(1));
        if workers == 1 {
            work();
        } else {
            let lease = dfv_core::api::pool_for(workers - 1);
            // Helpers only on pool threads no other call holds (`Lease::free`):
            // one spawned beyond them waits for that call's tasks to end.
            let helpers = lease.free();
            lease.in_place_scope(|s| {
                for _ in 0..helpers {
                    s.spawn(|_| work());
                }
                work();
            });
        }
        self.all_in()
    }

    /// Forget every built unit (the load gave its rows again from the top).
    fn clear(&self) {
        for b in &self.built {
            b.store(false, Ordering::Release);
        }
        self.built_count.store(0, Ordering::Release);
        self.cleared.fetch_add(1, Ordering::AcqRel);
    }

    /// Halve unit `u` of level 0 down through every level (Python's
    /// `_pyramid` of one band). Its rows must be in (`unit_ready`).
    fn build(&self, u: usize, frame: &Frame, status: &Status) -> Result<(), String> {
        if self.built[u].load(Ordering::Acquire) {
            return Ok(());
        }
        if self.busy[u].swap(true, Ordering::AcqRel) {
            return Err("another task is building the unit".into());
        }
        let r = self.build_claimed(u, frame, status);
        self.busy[u].store(false, Ordering::Release);
        r
    }

    fn build_claimed(&self, u: usize, frame: &Frame, status: &Status) -> Result<(), String> {
        if self.built[u].load(Ordering::Acquire) {
            return Ok(());
        }
        let y0 = u as u32 * self.unit_h;
        let y1 = (y0 + self.unit_h).min(self.height);
        let src0 = frame.ready_rows(status, y0, y1).ok_or("the band's rows are not in")?;
        // Rows of this unit at the level above, and where they are.
        let mut n = y1 - y0;
        let mut above: (&[u8], usize) = (src0, self.width as usize * 3);
        for k in 1..=self.deepest {
            let buf = self.buf(k).ok_or("the levels are not wanted")?;
            let r0 = y0 >> k;
            let rows = (n / 2).min(buf.h.saturating_sub(r0));
            if rows == 0 || buf.w == 0 {
                break;
            }
            let s = buf.stride();
            // SAFETY: rows r0..r0 + rows of level k belong to this unit only
            // (units are disjoint, each built by one task) and are inside the buffer.
            let out = unsafe { std::slice::from_raw_parts_mut(buf.ptr.add(r0 as usize * s), rows as usize * s) };
            dfv_core::api::half_rgb8(above.0, above.1, buf.w, rows, out, s).map_err(|e| e.to_string())?;
            above = (out, s);
            n = rows;
        }
        self.built[u].store(true, Ordering::Release);
        self.built_count.fetch_add(1, Ordering::AcqRel);
        // A picture shown from its file's mapping: the unit's level-0 rows
        // leave the working set now that its levels are built (they stay in
        // the file cache; PHASE4_DESIGN 6.1). Nothing for a frame of its own.
        frame.release_rows(y0, y1);
        Ok(())
    }
}

/// The running builder of one picture; dropping it does not stop it (call
/// `stop`), it ends by itself when the load has.
pub struct Builder {
    stop: Arc<AtomicBool>,
}

impl Builder {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
}

/// Set by the builder when it posts `WM_APP_BANDS`, cleared by the window
/// when it takes it: at most one in the queue.
pub static POSTED: AtomicBool = AtomicBool::new(false);

/// Start the builder (`dfv-levels`): catch up on the bands already in, then
/// follow the load until it ends, posting `msg` to `hwnd` after each batch.
pub fn start(hwnd: HWND, msg: u32, store: Arc<Store>, frame: Arc<Frame>, levels: Arc<Levels>) -> Option<Builder> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let h = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("dfv-levels".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| watch(h, msg, &store, &frame, &levels, &flag)));
        })
        .ok()?;
    super::steps::spawned();
    Some(Builder { stop })
}

fn notify(hwnd: isize, msg: u32) {
    if !POSTED.swap(true, Ordering::AcqRel) {
        // SAFETY: posting to the viewer's window; a gone window refuses it.
        unsafe {
            if PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0)).is_err() {
                POSTED.store(false, Ordering::Release);
            }
        }
    }
}

fn watch(hwnd: isize, msg: u32, store: &Store, frame: &Frame, levels: &Levels, stop: &AtomicBool) {
    let status = store.status();
    let units = levels.units();
    let mut handled = vec![false; units];
    let mut resets = status.resets();
    loop {
        if stop.load(Ordering::Acquire) || status.cancelled() {
            return;
        }
        // Read before the scan: once the load is done, this scan sees every band.
        let done = status.done();
        let version = status.version();
        let r = status.resets();
        if r != resets {
            resets = r;
            levels.clear();
            handled.fill(false);
            notify(hwnd, msg);
        }
        let new: Vec<usize> = (0..units).filter(|&u| !handled[u] && levels.unit_ready(u, status)).collect();
        if !new.is_empty() {
            // On as many workers as the rows fill (PHASE4_DESIGN 3.6), this
            // thread one of them.
            let rows = new.len() * levels.unit_h as usize;
            let workers = dfv_engine::work::workers_for(rows, dfv_engine::work::LEVEL_ROWS);
            dfv_engine::work::spread(new.len(), workers, |i| {
                // A unit that fails stays unbuilt: level 0 is drawn there.
                let _ = levels.build(new[i], frame, status);
            });
            for u in new {
                handled[u] = true;
            }
            notify(hwnd, msg);
        }
        if done {
            if levels.built() == units {
                super::steps::stamp(super::steps::Step::LevelsDone);
            }
            return;
        }
        status.wait_change(version, Duration::from_millis(16));
    }
}

// ------------------------------------------------------------------ the slow sink (tests)

/// `DFV_TEST_BAND_MS=n` (test mode only): the load's rows go through this,
/// which asks for them in order (one worker, bands top to bottom) and waits
/// `ms` before each band, so the test can watch the bands arrive (§15.3,
/// "progressive bands").
pub struct Slow<'a> {
    pub frame: &'a Frame,
    pub ms: u64,
}

impl RowSink for Slow<'_> {
    fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), Error> {
        std::thread::sleep(Duration::from_millis(self.ms));
        self.frame.put(y0, rows, stride)
    }

    fn direct(&self, y0: u32, y1: u32) -> Option<RowsMut<'_>> {
        std::thread::sleep(Duration::from_millis(self.ms));
        self.frame.direct(y0, y1)
    }

    fn in_order(&self) -> bool {
        true
    }

    /// One band at a time, but a big picture's in the spread order
    /// (PHASE4_DESIGN 8.1), so the test can watch its coarse look.
    fn spread_ok(&self) -> bool {
        true
    }

    /// A picture shown from its file's mapping (P4-8): its bands come late too.
    fn pace(&self, _y0: u32, _y1: u32) {
        std::thread::sleep(Duration::from_millis(self.ms));
    }

    fn as_frame(&self) -> Option<&Frame> {
        Some(self.frame)
    }

    /// The load's coarse look is in: the load waits `ms` more, so the test
    /// can watch the look (PHASE4_DESIGN 6.7, `test_viewer_coarse.py`).
    fn coarse_shown(&self) {
        std::thread::sleep(Duration::from_millis(self.ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python's `_half` in plain Rust: (a + b + c + d + 2) >> 2 over 2x2 blocks.
    fn half(src: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
        let (ow, oh) = (w / 2, h / 2);
        let mut out = vec![0u8; (ow * oh * 3) as usize];
        for y in 0..oh {
            for x in 0..ow {
                for c in 0..3 {
                    let p = |yy: u32, xx: u32| src[((yy * w + xx) * 3 + c) as usize] as u32;
                    let v = (p(2 * y, 2 * x) + p(2 * y, 2 * x + 1) + p(2 * y + 1, 2 * x) + p(2 * y + 1, 2 * x + 1) + 2) >> 2;
                    out[((y * ow + x) * 3 + c) as usize] = v as u8;
                }
            }
        }
        (out, ow, oh)
    }

    /// P4-6: no memory until wanted; every unit counts as built until then
    /// (nothing is to be built); `want` makes every level's buffer, and
    /// from then on a unit counts once it is built.
    #[test]
    fn levels_take_no_memory_until_wanted() {
        let (w, h, deepest) = (1031u32, 777u32, 2u32);
        let frame = Frame::new(w, h).unwrap();
        let l = Levels::for_frame(&frame, deepest, 128, 7).expect("levels");
        assert_eq!((l.width, l.height, l.deepest, l.units()), (w, h, deepest, 7));
        assert!(!l.wanted() && l.bytes() == 0 && l.built() == 7 && !l.all_in());
        assert!(l.rows(1, 0, 1).is_none(), "no level before it is wanted");
        assert!(l.want() && l.wanted() && l.want());
        let want: u64 = (1..=deepest).map(|k| (w >> k) as u64 * (h >> k) as u64 * 3).sum();
        assert_eq!(l.bytes(), want);
        assert_eq!(l.level_bytes(1), (w >> 1) as u64 * (h >> 1) as u64 * 3);
        assert_eq!((l.level_bytes(0), l.level_bytes(3)), (0, 0));
        for k in 1..=deepest {
            let b = l.buf(k).unwrap();
            assert_eq!((b.w, b.h, b.len), (w >> k, h >> k, (w >> k) as usize * (h >> k) as usize * 3));
            assert_eq!(l.size(k), (w >> k, h >> k));
        }
        assert_eq!(l.built(), 0, "wanted: none built yet");
        assert!(l.rows(1, 0, 1).is_none());
        assert!(eager(10_001, 10_000) && !eager(10_000, 10_000) && !eager(5202, 3464));
    }

    #[test]
    fn band_by_band_equals_halving_the_whole_picture() {
        // Odd sizes, a last band that is cut short, bands of 128 rows (and
        // of 96, not a multiple of 2**deepest: built as one unit).
        for (w, h, band_h) in [(1031u32, 777u32, 128u32), (1500, 600, 96), (640, 1300, 256)] {
            let mut img = vec![0u8; (w * h * 3) as usize];
            let mut s = 0x9e37_79b9u32;
            for p in img.iter_mut() {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                *p = (s >> 24) as u8;
            }
            let plan = dfv_engine::budget::LevelPlan::new(w, h, u64::MAX / 4, false);
            let bands = h.div_ceil(band_h) as usize;
            let levels = Levels::new(w, h, plan.deepest, band_h, bands).expect("levels");
            assert!(levels.want());
            assert_eq!(levels.whole, band_h % (1 << plan.deepest) != 0);
            // Build every unit from plain rows (no Frame / Status here): the
            // same code path as `build`, unit by unit, in a shuffled order.
            let mut order: Vec<usize> = (0..levels.units()).collect();
            order.reverse();
            for u in order {
                let y0 = u as u32 * levels.unit_h;
                let y1 = (y0 + levels.unit_h).min(h);
                let mut n = y1 - y0;
                let mut above: (Vec<u8>, usize) = (img[(y0 * w * 3) as usize..(y1 * w * 3) as usize].to_vec(), w as usize * 3);
                for k in 1..=levels.deepest {
                    let buf = levels.buf(k).unwrap();
                    let r0 = y0 >> k;
                    let rows = (n / 2).min(buf.h.saturating_sub(r0));
                    if rows == 0 {
                        break;
                    }
                    let st = buf.stride();
                    let out = unsafe { std::slice::from_raw_parts_mut(buf.ptr.add(r0 as usize * st), rows as usize * st) };
                    dfv_core::api::half_rgb8(&above.0, above.1, buf.w, rows, out, st).unwrap();
                    above = (out.to_vec(), st);
                    n = rows;
                }
                levels.built[u].store(true, Ordering::Release);
            }
            let (mut cur, mut cw, mut ch) = (img.clone(), w, h);
            for k in 1..=levels.deepest {
                let (next, nw, nh) = half(&cur, cw, ch);
                assert_eq!(levels.size(k), (nw, nh), "{w} x {h} level {k}");
                assert_eq!(levels.rows(k, 0, nh).expect("built"), &next[..], "{w} x {h} bands of {band_h}: level {k}");
                (cur, cw, ch) = (next, nw, nh);
            }
        }
    }

    #[test]
    fn rows_need_every_unit_they_come_from() {
        let levels = Levels::new(1024, 1024, 2, 128, 8).unwrap();
        assert!(levels.want());
        assert_eq!(levels.units(), 8);
        levels.built[1].store(true, Ordering::Release);
        // Level 2 rows 32..64 come from level-0 rows 128..256: band 1.
        assert!(levels.rows(2, 32, 64).is_some());
        assert!(levels.rows(2, 31, 64).is_none(), "row 31 is band 0's");
        assert!(levels.rows(2, 32, 65).is_none(), "row 64 is band 2's");
        assert!(levels.rows(1, 64, 128).is_some() && levels.rows(1, 64, 129).is_none());
        assert!(levels.rows(0, 0, 1).is_none() && levels.rows(3, 0, 1).is_none(), "levels 1..=2 only");
        levels.clear();
        assert!(levels.rows(2, 32, 64).is_none());
        assert_eq!(levels.cleared.load(Ordering::Acquire), 1);
        // No levels for a small picture.
        assert!(Levels::new(400, 300, 0, 128, 3).is_none());
    }
}
