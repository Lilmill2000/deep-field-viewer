//! The next-picture cache (PHASE3_DESIGN §9, SPEED_PLAN 3.3).
//!
//! Once the picture on screen has made its first frame and its load has
//! ended, a worker thread (`dfv-prefetch`, `THREAD_PRIORITY_BELOW_NORMAL`)
//! opens the next and then the previous file of the folder (`neighbour`,
//! §6.3) with `Store::open` (headers only), and decodes one only if its frame,
//! its levels and its pre-made view fit the budget: at most [`MAX_PICTURES`]
//! pictures, together at most a tenth of `available_ram()` at the time. The
//! load runs on at most a quarter of `worker_count()` (the store's workers),
//! the levels are built as in §5.2 (all at once: the load has ended), and the
//! fitted view for the canvas as it is now is resampled ahead (with the
//! screen colour conversion, §11) into a BGRX buffer of the canvas's size, so
//! that showing it is a copy into the back buffer and one `SetDIBitsToDevice`.
//!
//! A camera RAW's sensor picture (of one only the JPEG
//! in it is held, see P6-V13 below) and files the
//! engine refuses are never prefetched. HEIC and JPEG XR are, one
//! picture ahead (PHASE5_DESIGN 4.2 step 4, P5-2b): the next picture in the
//! paging direction (the last page key's; before one, the folder's next),
//! never the one behind. A decode of one costs about what a large JPEG's does.
//!
//! The window looks entries up by "the file paged from, and the step"
//! (`take`): the worker records, for the picture on screen, which file is
//! its next and which its previous, so a hit costs no folder listing in the
//! key's handler, unless a file was added, renamed or deleted there since
//! (P6-F22: the folder's own time says so). Everything is dropped at once (`drop_all`) when anything
//! else is opened; a prefetch still running then is told to stop
//! (`Status::cancel`), and the next open doesn't wait for it (P5-9): not every
//! reader can (dav1d inside a picture, Windows' codecs), and it holds a tenth
//! of the free memory at most. An entry whose file has changed on disk
//! (size or last write time) or is gone since it was read is no hit (P3-10
//! fix: never a stale picture). A change of the canvas's size keeps the
//! pixels and has the worker make the views again. A memory-allocation
//! failure drops everything.
//!
//! `DFV_NO_PREFETCH=1` or `prefetch=off` in window.ini: nothing of this runs
//! (the worker thread is never started).
//!
//! P4-11, the prefetch rule (PHASE4_DESIGN §7, decision 6):
//! - **Weak PC** (`weak_pc`): under [`WEAK_CPUS`] usable CPUs or under
//!   [`WEAK_FREE`] free memory, as the small-PC switches see them, checked at
//!   every `set_current`. Nothing is prefetched at open (the worker is not
//!   even started); after a page key, only the next picture in that key's
//!   direction (`only`); the picture a hit replaced is not kept (`keep_old`).
//! - **Size cap**: a picture above [`SIZE_CAP_PX`] is never prefetched, nor
//!   kept after a hit (`size_skipped`).
//! - The worker runs in background mode (`THREAD_MODE_BACKGROUND_BEGIN`:
//!   lower CPU, I/O and memory priority, for this thread only; else
//!   `THREAD_PRIORITY_BELOW_NORMAL`; on Linux and macOS as `os::give_way` has
//!   it, the disk too). The store's decode workers are the
//!   pool's and keep their priority; they are a quarter of `worker_count()`,
//!   which counts the usable CPUs.
//!
//! P6-V9: a picture held here may be shown straight from its file, which then
//! can't be replaced: a save over one has the cache let go of it first (`let_go`).
//!
//! P6-V13: a camera RAW is held by the JPEG in it, where that is what is looked at
//! (`opener::sensor`); its sensor data is never read ahead, nor kept.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use dfv_engine::export::target::same_file;
use dfv_engine::budget::worker_count_for;
use dfv_engine::work::stopping;
use dfv_engine::{available_ram, Budget, Frame, Header, How, Kind, Store};

use super::bands::Levels;
use super::colour::Screen;
use super::drawn::OnFrame;
use super::folder::{self, Listing};
use super::opener::{self, Opener, Raw, Sensor, SensorCell};
use super::render::{self, Rect, CANVAS};
use super::trace;
use super::view::{level_for, Geom, View};

/// At most this many pictures are held (§9).
pub const MAX_PICTURES: usize = 2;
/// Together they hold at most 1 / RAM_PART of `available_ram()`.
pub const RAM_PART: u64 = 10;
/// Under this many usable CPUs a PC is weak (decision 6).
pub const WEAK_CPUS: usize = 4;
/// Under this much free memory a PC is weak (decision 6: 2 GB, taken as GiB).
pub const WEAK_FREE: u64 = 2 << 30;
/// A picture of more pixels than this is never prefetched (PHASE4_DESIGN §7).
pub const SIZE_CAP_PX: u64 = 100_000_000;

/// Whether a PC with `cpus` usable CPUs (None: 4, as `worker_count_for`
/// takes it) and `free` bytes of free memory is weak by decision 6.
pub fn weak_pc_for(cpus: Option<usize>, free: u64) -> bool {
    cpus.unwrap_or(4) < WEAK_CPUS || free < WEAK_FREE
}

/// Whether this PC is weak now (usable CPUs and free memory as the
/// small-PC switches see them).
pub fn weak_pc() -> bool {
    weak_pc_for(dfv_engine::budget::usable_cpus(), available_ram())
}

/// Whether a `w` x `h` picture is above the size cap.
pub fn too_big(w: u32, h: u32) -> bool {
    w as u64 * h as u64 > SIZE_CAP_PX
}

/// The canvas the views are made for: device px and the DPI (`s` = dpi / 96).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub dpi: u32,
}

impl Canvas {
    pub fn geom(&self, w: u32, h: u32) -> Geom {
        Geom { w, h, cw: self.w.max(0) as f64, ch: self.h.max(0) as f64, s: self.dpi as f64 / 96.0, grows: false }
    }

    /// `geom` for the picture of `h`.
    pub fn geom_of(&self, h: &Header) -> Geom {
        Geom { grows: h.sizeless.is_some(), ..self.geom(h.width, h.height) }
    }
}

/// The fitted view of an entry, resampled ahead for `canvas`: BGRX rows of
/// `canvas.w * 4` bytes, as the back buffer's canvas rows hold them.
pub struct Premade {
    pub canvas: Canvas,
    pub view: View,
    pub px: Vec<u8>,
}

/// One picture held: loaded to the end, its levels built.
pub struct Entry {
    /// The path as `neighbour` gives it (what paging asks for).
    pub path: PathBuf,
    pub store: Arc<Store>,
    pub frame: Arc<Frame>,
    pub levels: Option<Arc<Levels>>,
    pub colour: Option<Arc<Screen>>,
    /// (decode_done, decode_ms) of its load.
    pub times: Arc<OnceLock<(f64, f64)>>,
    /// A RAW's preview, and what else its file has; or any other picture.
    pub raw: Raw,
    pub sensor: SensorCell,
    pub premade: Option<Premade>,
    /// Frame, levels and pre-made view.
    pub bytes: u64,
    /// The file as it was just before it was read (`stamp`): a file changed or
    /// gone since is no hit, so a cached picture is never a stale one. (None:
    /// it couldn't be looked at then, and is no hit either.)
    pub stamp: Option<Stamp>,
}

/// A file's size and last write time (FILETIME ticks; elsewhere ns).
pub type Stamp = (u64, u64);

/// A second in it.
const TICKS: u64 = if cfg!(windows) { 10_000_000 } else { 1_000_000_000 };

/// The `Stamp` of `path` now; None: it cannot be read (gone).
pub fn stamp(path: &Path) -> Option<Stamp> {
    #[cfg(test)]
    folder::slow::wait(path);
    let md = std::fs::metadata(dfv_engine::paths::long_path(path)).ok()?;
    #[cfg(windows)]
    let at = {
        use std::os::windows::fs::MetadataExt;
        md.last_write_time()
    };
    #[cfg(unix)]
    let at = md.modified().ok()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_else(|e| e.duration()).as_nanos() as u64;
    md.is_file().then(|| (md.len(), at))
}

/// When a file was last added to, renamed in or taken from the folder of
/// `path`. (None: it can't be asked. A stick's FAT doesn't keep it: always the same.)
fn folder_time(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(dfv_engine::paths::long_path(path.parent()?)).ok()?.modified().ok()
}

/// What the cache has done, for the test pipe.
#[derive(Default, Clone)]
pub struct Stats {
    /// Pictures prefetched and kept.
    pub made: u64,
    pub hits: u64,
    /// Times everything was dropped (anything else opened, a failed allocation).
    pub drops: u64,
    /// Prefetches not made: over the budget; a kind not prefetched; refused by the engine.
    pub over_budget: u64,
    pub kinds_skipped: u64,
    pub refused: u64,
    /// Prefetches told to stop (by `drop_all`) while running.
    pub cancelled: u64,
    /// Pre-made views made again for a new canvas size.
    pub remade: u64,
    /// Entries found changed or gone on disk at a key press (no hit; dropped).
    pub stale: u64,
    /// The most pictures and bytes ever held at once, and the budget then.
    pub peak_count: usize,
    pub peak_bytes: u64,
    /// The budget (a tenth of `available_ram()`) at the last check.
    pub limit: u64,
    /// Times an entry went in with the count or the bytes over the budget
    /// of its check (never, if the rules hold).
    pub violations: u64,
    /// Failed allocations.
    pub alloc_failures: u64,
    /// P4-11: pictures above the size cap not prefetched or not kept.
    pub size_skipped: u64,
    /// P4-11: on a weak PC, opens with nothing prefetched (no page key yet)
    /// and pictures replaced by a hit not kept.
    pub weak_skipped: u64,
}

struct Inflight {
    path: PathBuf,
    store: Arc<Store>,
    /// Its load has started.
    decoding: bool,
    /// What it will hold (reserved in the budget).
    bytes: u64,
}

#[derive(Default)]
struct Shared {
    /// The file paged from (the picture on screen) and the canvas; None: idle.
    current: Option<PathBuf>,
    canvas: Option<Canvas>,
    /// +1 at every `drop_all` (and every new `current`): work for an older
    /// generation is thrown away.
    gen: u64,
    /// The worker has something to look at.
    dirty: bool,
    entries: Vec<Entry>,
    /// (from, step, to): `to` is the neighbour `step` of `from`.
    links: Vec<(PathBuf, i64, PathBuf)>,
    /// The time of their folder just before it was listed for them (`folder_time`).
    listed: Option<SystemTime>,
    /// The hit whose file didn't answer in time (`take`): what it was, and
    /// where its `Stamp` of now comes.
    late: Option<(PathBuf, Option<Stamp>, folder::Coming<Option<Stamp>>)>,
    inflight: Option<Inflight>,
    /// The picture that is being opened for that, by the flag that stops it.
    opening: Option<Arc<AtomicI32>>,
    /// The file whose picture the worker has in its hands now, not in `entries`:
    /// it reads it, or makes its view.
    at: Option<PathBuf>,
    /// That picture's memory, and how much (`Opener::leaves`): from when it is opened (its
    /// file may be read whole for that) until its reader has let go of all it had.
    at_holds: Option<(Weak<()>, u64)>,
    /// Above 0: it reads no other one ahead (`let_go`).
    off: u32,
    running: bool,
    /// The weak-PC rule held at the last `set_current`.
    weak: bool,
    /// On a weak PC: the one step prefetched (the last page key's); None:
    /// both (next first).
    only: Option<i64>,
    /// The paging direction, 1 or -1 (`ahead`), at the last `set_current`.
    ahead: i64,
    /// The worker runs in background mode.
    background: bool,
    /// Test only: a prefetch running when everything is dropped is not told
    /// to stop (it runs to its end and is thrown away): the foreground open
    /// then shares the machine with it the whole time (the slowdown measure).
    keep_running: bool,
    stats: Stats,
}

impl Shared {
    fn held(&self) -> u64 {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    fn note_peak(&mut self) {
        let (n, b) = (self.entries.len(), self.held());
        self.stats.peak_count = self.stats.peak_count.max(n);
        self.stats.peak_bytes = self.stats.peak_bytes.max(b);
    }
}

pub struct Cache {
    shared: Mutex<Shared>,
    changed: Condvar,
    opener: &'static Opener,
    on: AtomicBool,
    /// Test only: ms the worker waits before each prefetch's load.
    delay_ms: AtomicU64,
    /// While set, a prefetch's load runs on, whatever it is told.
    #[cfg(test)]
    deaf: AtomicBool,
    /// Test only: an open for it hears nothing but its stop flag.
    #[cfg(test)]
    deaf_open: AtomicBool,
}

/// While one lives the cache reads nothing ahead (`Cache::let_go`); then it goes on
/// where it was.
pub struct HandsOff(&'static Cache);

impl Drop for HandsOff {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        g.off -= 1;
        g.dirty = true;
        drop(g);
        self.0.changed.notify_all();
    }
}

/// While one lives the worker has the picture of `Shared::at` in its hands. (Made
/// before that picture is, so that it goes after it.)
struct At<'a>(&'a Cache, Option<Arc<()>>);

impl Drop for At<'_> {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        (g.at, g.at_holds) = (None, None);
        self.1 = None;
        drop(g);
        self.0.changed.notify_all();
    }
}

static CACHE: OnceLock<Cache> = OnceLock::new();

/// The process's cache; `on`: prefetching is allowed (set once, at start).
pub fn get(opener: &'static Opener, on: bool) -> &'static Cache {
    CACHE.get_or_init(|| Cache::new(opener, on))
}

/// The store's workers for a prefetch: a quarter of the pool, of a PC of up to 8 CPUs one.
pub fn workers() -> usize {
    workers_for(dfv_engine::budget::usable_cpus())
}

fn workers_for(cpus: Option<usize>) -> usize {
    if cpus.unwrap_or(4) <= 8 { 1 } else { worker_count_for(cpus) / 4 }
}

/// Whether a file of `kind` is prefetched, `ahead` saying that it is the
/// next picture in the paging direction. Never: camera RAW (a long
/// decode in the background; §9), and anything not a picture. HEIC, and JPEG XR, whose
/// decode can't be stopped: only ahead (PHASE5_DESIGN 4.2 step 4).
fn kind_prefetched(kind: Option<Kind>, ahead: bool) -> bool {
    match kind {
        None | Some(Kind::Raw | Kind::RawMaybe) => false,
        Some(Kind::Heif | Kind::JpegXr) => ahead,
        Some(_) => true,
    }
}

/// The paging direction after page key `key` (its step; None: no page key
/// yet, and the folder's next picture is ahead).
fn ahead(key: Option<i64>) -> i64 {
    match key {
        Some(step) if step < 0 => -1,
        _ => 1,
    }
}

/// Bytes that the picture of `h` takes with levels 1..=`deepest`: its frame, and what
/// draws one without pixels.
pub fn bytes_of(h: &Header, deepest: u32) -> u64 {
    let (w, h_) = h.held_size();
    picture_bytes(w, h_, deepest) + h.sizeless.as_ref().map_or(0, |s| s.by.holds())
}

/// Bytes of a `w` x `h` picture's frame and levels 1..=deepest.
pub fn picture_bytes(w: u32, h: u32, deepest: u32) -> u64 {
    let mut n = w as u64 * h as u64 * 3;
    for k in 1..=deepest {
        n += (w >> k) as u64 * (h >> k) as u64 * 3;
    }
    n
}

fn view_bytes(c: Canvas) -> u64 {
    c.w.max(0) as u64 * c.h.max(0) as u64 * 4
}

/// The fitted view of a loaded picture for `canvas`, resampled as the
/// window would draw it (`App::render`: the level `level_for` gives, the
/// screen conversion), on `workers` of the pool. None: no memory.
pub fn make_view(
    store: &Store,
    frame: &Frame,
    levels: Option<&Levels>,
    colour: Option<&Screen>,
    canvas: Canvas,
    workers: usize,
) -> Option<Premade> {
    let h = store.header();
    let g = canvas.geom_of(h);
    let view = View::fitted(&g);
    let (cw, ch) = (canvas.w.max(0) as usize, canvas.h.max(0) as usize);
    let len = cw.checked_mul(ch)?.checked_mul(4)?;
    let mut px: Vec<u8> = Vec::new();
    px.try_reserve_exact(len).ok()?;
    let fill = [CANVAS[2], CANVAS[1], CANVAS[0], 0];
    for _ in 0..cw * ch {
        px.extend_from_slice(&fill);
    }
    if cw == 0 || ch == 0 {
        return Some(Premade { canvas, view, px });
    }
    let rect = Rect { x: 0, y: 0, w: canvas.w, h: canvas.h };
    let todo: Vec<std::sync::atomic::AtomicBool> = (0..ch).map(|_| AtomicBool::new(true)).collect();
    let drawn: Vec<std::sync::atomic::AtomicBool> = (0..ch).map(|_| AtomicBool::new(false)).collect();
    // (A picture held reduced: from its held level, `top`, or below; P4-13.)
    let top = h.top as u32;
    let k = level_for(view.zoom, h.deepest as u32).max(top);
    match levels.filter(|l| k > top && l.all_in()) {
        Some(l) => {
            let (lw, lh) = l.size(k - top);
            let rows = move |y0: u32, y1: u32| l.rows(k - top, y0, y1);
            let src = render::Source::new(lw, lh, lw as usize * 3, &rows);
            let v = view.at_level(k);
            // At most `workers`, as many as the work fills (PHASE4_DESIGN 3.6).
            let workers = dfv_engine::work::draw_workers_in(ch, cw, v.zoom, workers);
            render::draw_canvas_with(&src, &v, &mut px, cw * 4, rect, (0, cw), &todo, &drawn, workers, colour);
        }
        None => {
            // Level k made from level 0 as it is drawn (the stored level's pixels).
            let status = store.status();
            let on = OnFrame::new(h, &view, (g.cw, g.ch));
            let workers = dfv_engine::work::draw_workers_in(ch, cw, on.zoom, workers);
            render::draw_from_level0(frame, status, on.halved, false, &on.view, &mut px, cw * 4, rect, (0, cw), &todo, &drawn, workers, colour);
        }
    }
    drawn.iter().all(|d| d.load(Ordering::Relaxed)).then_some(Premade { canvas, view, px })
}

/// What `take` gives the window.
pub struct Hit {
    pub entry: Entry,
}

/// The cache's state for the test pipe.
pub struct Report {
    pub on: bool,
    pub entries: Vec<(String, u64, Option<Canvas>)>,
    pub bytes: u64,
    pub inflight: Option<(String, bool)>,
    pub current: Option<String>,
    pub running: bool,
    pub weak: bool,
    pub only: Option<i64>,
    pub background: bool,
    pub stats: Stats,
}

impl Cache {
    /// (One of a test's own, too; the viewer's is `get`'s.)
    pub fn new(opener: &'static Opener, on: bool) -> Cache {
        Cache {
            shared: Mutex::new(Shared::default()),
            changed: Condvar::new(),
            opener,
            on: AtomicBool::new(on),
            delay_ms: AtomicU64::new(0),
            #[cfg(test)]
            deaf: AtomicBool::new(false),
            #[cfg(test)]
            deaf_open: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn on(&self) -> bool {
        self.on.load(Ordering::Acquire)
    }

    /// The picture paged from (`from`, the picture on screen) has made its
    /// first frame and its load has ended: prefetch its neighbours for
    /// `canvas`. The worker is started if it is not running. `key`: the
    /// step of the page key that led here since the last other open (None:
    /// no page key yet); on a weak PC only that step is prefetched, and
    /// nothing without one.
    pub fn set_current(&'static self, from: PathBuf, canvas: Canvas, key: Option<i64>) {
        if !self.on() {
            return;
        }
        let weak = weak_pc();
        let start = {
            let mut g = self.lock();
            g.weak = weak;
            let only = if weak { key.map(i64::signum) } else { None };
            if weak && only.is_none() {
                // Nothing at open on a weak PC (decision 6): wait for a page key.
                g.only = None;
                g.stats.weak_skipped += 1;
                return;
            }
            let ahead = ahead(key);
            if g.current.as_ref() != Some(&from) || g.only != only || g.ahead != ahead {
                g.gen += 1;
            }
            g.only = only;
            g.ahead = ahead;
            g.current = Some(from);
            g.canvas = Some(canvas);
            g.dirty = true;
            let start = !g.running;
            g.running = true;
            start
        };
        self.changed.notify_all();
        if start {
            let spawned = std::thread::Builder::new().name("dfv-prefetch".into()).spawn(move || self.run());
            if spawned.is_ok() {
                super::steps::spawned();
            }
            if spawned.is_err() {
                self.lock().running = false;
            }
        }
    }

    /// The canvas has a new size (or DPI): the views are made again, the
    /// pixels kept.
    pub fn set_canvas(&self, canvas: Canvas) {
        if !self.on() {
            return;
        }
        let mut g = self.lock();
        if g.canvas == Some(canvas) {
            return;
        }
        g.canvas = Some(canvas);
        g.dirty = true;
        drop(g);
        self.changed.notify_all();
    }

    /// The entry `step` from `from`, taken out of the cache (a hit), or None.
    /// A file that takes longer than `patience` to look at is shown as it was
    /// read, and looked at when it answers: then `tell` is called, and
    /// `late` says whether it has changed.
    pub fn take(&self, from: &Path, step: i64, patience: Option<Duration>, tell: impl FnOnce() + Send + 'static) -> Option<Hit> {
        if !self.on() {
            return None;
        }
        let mut g = self.lock();
        let to = g.links.iter().find(|(f, s, _)| f == from && *s == step).map(|(_, _, t)| t.clone())?;
        let i = g.entries.iter().position(|e| e.path == to)?;
        // The file as it was read, still (one look at its size and time):
        // else the entry is stale and goes, and the key opens the file anew.
        let read = g.entries[i].stamp;
        // Nor is it one if another has come between the two since.
        let (file, beside, listed) = (to.clone(), from.to_path_buf(), g.listed);
        let look = move || {
            let now = stamp(&file)?;
            let next = folder_time(&beside) == listed || folder::neighbour(&beside, step).as_ref() == Some(&file);
            next.then_some(now)
        };
        let now = if read.is_none() { Ok(None) } else { folder::look(patience, look, tell) };
        if read.is_none() || now.as_ref().is_ok_and(|now| *now != read) {
            let gone = g.entries.swap_remove(i);
            g.links.retain(|(f, s, _)| !(f == from && *s == step));
            g.stats.stale += 1;
            drop(g);
            self.let_leave(vec![gone]);
            return None;
        }
        g.late = now.err().flatten().map(|rx| (to, read, rx));
        let entry = g.entries.swap_remove(i);
        g.stats.hits += 1;
        // The picture paged to is the one on screen from now on: nothing is
        // prefetched for the old one any more (the window says when to start).
        g.current = None;
        g.gen += 1;
        // A prefetch still running was for the old picture's neighbours.
        self.stop_inflight(&mut g);
        Some(Hit { entry })
    }

    /// Whether the picture last given without its look (`take`) turns out
    /// to be another file by now; `here` is the one on the screen.
    pub fn late(&self, here: Option<&Path>) -> bool {
        let mut g = self.lock();
        let Some((path, read, rx)) = &g.late else { return false };
        if here == Some(&**path) {
            let Some(now) = rx.now() else { return false };
            let now = now.flatten();
            // (One that is gone stays: it is still the picture that was there.)
            let changed = now.is_some() && now != *read;
            g.stats.stale += u64::from(changed);
            g.late = None;
            return changed;
        }
        g.late = None;
        false
    }

    /// After a hit: the picture that was on screen (`old`, paged from
    /// `old_path`) is kept as the entry `step` from `from` (the picture now
    /// on screen), if it fits the budget; else it is given back (None:
    /// kept). Entries that are no neighbour of `from` go.
    pub fn keep_old(&self, from: &Path, step: i64, old: Entry) -> Option<Entry> {
        if !self.on() {
            return Some(old);
        }
        let (w, h) = old.store.held_size();
        let weak = weak_pc();
        let mut g = self.lock();
        g.weak = weak;
        // P4-11: never kept above the size cap, nor on a weak PC (only the
        // next picture is held there); the entries left go too.
        if weak || too_big(w, h) {
            if weak {
                g.stats.weak_skipped += 1;
            } else {
                g.stats.size_skipped += 1;
            }
            g.links.retain(|(f, _, _)| f == from);
            let gone = std::mem::take(&mut g.entries);
            drop(g);
            self.let_leave(gone);
            return Some(old);
        }
        let to = old.path.clone();
        // Only what is one step from the picture on screen stays; the link
        // the other way is the worker's to find (it lists the folder).
        g.links.retain(|(f, _, _)| f == from);
        g.links.push((from.into(), step, to.clone()));
        let (stay, gone) = std::mem::take(&mut g.entries).into_iter().partition(|e| e.path == to);
        g.entries = stay;
        self.let_leave(gone);
        let limit = available_ram() / RAM_PART;
        g.stats.limit = limit;
        let reserved = g.inflight.as_ref().map_or(0, |f| f.bytes);
        let fits = g.entries.len() + usize::from(g.inflight.is_some()) < MAX_PICTURES
            && g.held() + reserved + old.bytes <= limit;
        if !fits {
            g.stats.over_budget += 1;
            return Some(old);
        }
        g.entries.push(old);
        let (n, b) = (g.entries.len(), g.held());
        if n > MAX_PICTURES || b > limit {
            g.stats.violations += 1;
        }
        g.note_peak();
        None
    }

    /// Anything else is being opened (Ctrl+O, a drop, a page that is not a
    /// hit), or memory ran out: everything goes, and a prefetch running is
    /// told to stop.
    pub fn drop_all(&self) {
        if !self.on() {
            return;
        }
        let dropped = {
            let mut g = self.lock();
            g.gen += 1;
            g.current = None;
            g.links.clear();
            self.stop_inflight(&mut g);
            if !g.entries.is_empty() {
                g.stats.drops += 1;
            }
            // (The worker may take a while to notice.)
            if let Some((gone, bytes)) = g.at_holds.take() {
                self.opener.leaves(gone, bytes);
            }
            std::mem::take(&mut g.entries)
        };
        // Their memory is given back here, outside the lock; but for one whose preview
        // is still being written.
        self.let_leave(dropped);
    }

    /// Entries no longer held; where one is in use for a moment yet, the opener knows
    /// what is still to come free.
    fn let_leave(&self, gone: Vec<Entry>) {
        for e in &gone {
            self.opener.leaves(e.frame.gone(), e.frame.stride() as u64 * e.frame.height() as u64);
            if let Some(l) = &e.levels {
                self.opener.leaves(l.gone(), l.bytes());
            }
        }
    }

    /// Have the picture of `file` let go of, by the cache and the worker, and none
    /// read ahead until what this gives is dropped: another file is to take the
    /// place of that one, and Windows lets nobody replace a file that a picture is
    /// shown straight from (`Plan::View`). None: nothing to do for a name there is no
    /// file of. It may wait for the worker, so it isn't for the window's thread;
    /// `stop`: no longer.
    pub fn let_go(&'static self, file: &Path, stop: &dyn Fn() -> bool) -> Option<HandsOff> {
        /// Longer than any picture read ahead takes to stop.
        const LONGEST: Duration = Duration::from_secs(10);
        const LOOK: Duration = Duration::from_millis(10);
        if !self.on() || std::fs::metadata(file).is_err() {
            return None;
        }
        let limit = Instant::now() + LONGEST;
        let enough = || stop() || Instant::now() > limit;
        self.lock().off += 1;
        let off = HandsOff(self);
        // (The files are looked at outside the lock, which the window's thread takes
        // too. Once the worker begins no other, both only get fewer.)
        // (Without memory to look it is let go of: it is read again then.)
        let is = |path: &Path| same_file(path, file).unwrap_or(true);
        while !enough() {
            let (held, at) = {
                let g = self.lock();
                (g.entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>(), g.at.clone())
            };
            if let Some(path) = held.into_iter().find(|p| is(p)) {
                let gone = {
                    let mut g = self.lock();
                    let i = g.entries.iter().position(|e| e.path == path);
                    i.map(|i| g.entries.swap_remove(i))
                };
                // (Of the picture shown before, what built its levels or wrote its
                // preview may be stopping still.)
                let mut frame = gone.map(|e| e.frame);
                while let Some(f) = frame.take_if(|_| !enough()) {
                    frame = Arc::try_unwrap(f).err();
                    if frame.is_some() {
                        std::thread::sleep(LOOK);
                    }
                }
                continue;
            }
            let Some(at) = at.filter(|p| is(p)) else { break };
            let mut g = self.lock();
            if g.opening.is_some() || g.inflight.as_ref().is_some_and(|f| f.path == at) {
                self.stop_inflight(&mut g);
            }
            if g.at.as_ref() == Some(&at) {
                drop(self.changed.wait_timeout(g, LOOK));
            }
        }
        Some(off)
    }

    /// The worker takes up the picture of `path`. None: not now (`let_go`).
    fn begin(&self, path: &Path) -> Option<At<'_>> {
        let size = std::fs::metadata(dfv_engine::paths::long_path(path)).map_or(0, |m| m.len());
        let mut g = self.lock();
        if g.off > 0 {
            return None;
        }
        let held = Arc::new(());
        g.at = Some(path.into());
        g.at_holds = Some((Arc::downgrade(&held), size));
        Some(At(self, Some(held)))
    }

    /// Tell a prefetch running to stop (unless the test keeps it running).
    /// One not started yet never loads (its worker sees the flag before it
    /// would start, under the same lock). One whose load has started is not
    /// waited for: it may be deaf to it for half a second (dav1d). Only where
    /// memory has got short is it handed to the opener, whose next open waits.
    /// One that is still being opened is told, too.
    fn stop_inflight(&self, g: &mut Shared) {
        if let Some(stop) = &g.opening {
            stop.store(1, Ordering::Release);
        }
        let Some(f) = &g.inflight else { return };
        if g.keep_running && f.decoding {
            return;
        }
        if f.store.status().cancelled() {
            return;
        }
        f.store.status().cancel();
        if f.decoding && available_ram() / 4 < f.bytes {
            self.opener.retire(&f.store);
        }
        g.stats.cancelled += 1;
    }

    pub fn report(&self) -> Report {
        let text = |p: &Path| p.to_string_lossy().into_owned();
        let g = self.lock();
        Report {
            on: self.on(),
            entries: g.entries.iter().map(|e| (text(&e.path), e.bytes, e.premade.as_ref().map(|p| p.canvas))).collect(),
            bytes: g.held(),
            inflight: g.inflight.as_ref().map(|f| (text(&f.path), f.decoding)),
            current: g.current.as_deref().map(text),
            running: g.running,
            weak: g.weak,
            only: g.only,
            background: g.background,
            stats: g.stats.clone(),
        }
    }

    // -------------------------------------------------------------- test hooks

    pub fn set_keep_running(&self, on: bool) {
        self.lock().keep_running = on;
    }

    pub fn set_delay(&self, ms: u64) {
        self.delay_ms.store(ms.min(60_000), Ordering::Release);
    }

    /// Forget the counts (the peaks start from what is held now).
    pub fn reset_stats(&self) {
        let mut g = self.lock();
        g.stats = Stats::default();
        g.note_peak();
    }

    // -------------------------------------------------------------- the worker

    /// The worker gives way to everything else from now on. True: Windows'
    /// background mode (P4-11), which is lower CPU, I/O and memory priority for
    /// this thread only (allowed for the calling thread's handle alone); if
    /// Windows refuses it, below normal as before. The thread never leaves it.
    #[cfg(windows)]
    fn give_way() -> bool {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_PRIORITY_BELOW_NORMAL,
        };
        // SAFETY: this thread's own pseudo-handle.
        let background = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.is_ok();
        if !background {
            // SAFETY: as above.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
        }
        background
    }

    #[cfg(unix)]
    fn give_way() -> bool {
        super::os::give_way();
        true
    }

    fn run(&'static self) {
        let background = Cache::give_way();
        self.lock().background = background;
        loop {
            let (gen, current, canvas, only, ahead) = {
                let mut g = self.lock();
                while !g.dirty {
                    g = self.changed.wait(g).unwrap_or_else(|p| p.into_inner());
                }
                g.dirty = false;
                (g.gen, g.current.clone(), g.canvas, g.only, g.ahead)
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(canvas) = canvas {
                    self.remake_views(gen, canvas);
                    if let Some(from) = current {
                        if self.pass(gen, &from, canvas, only, ahead) {
                            // P4-1: the first pass that ran to its end.
                            super::steps::stamp(super::steps::Step::PrefetchDone);
                        }
                    }
                }
            }));
        }
    }

    /// Prefetch the next, then the previous picture of `from` (`only`: just
    /// the one step, the weak-PC rule; `ahead`: the paging direction). True
    /// when the pass ran to its end (nothing else was asked for meanwhile).
    fn pass(&self, gen: u64, from: &Path, canvas: Canvas, only: Option<i64>, ahead: i64) -> bool {
        let wanted = |step: i64| only.is_none_or(|o| o == step);
        let listed = folder_time(from);
        let beside = Listing::beside(from);
        let at = |step: i64| beside.as_ref().filter(|_| wanted(step))?.step(from, step).filter(|p| p != from);
        let (next, prev) = (at(1), at(-1));
        {
            let mut g = self.lock();
            if g.gen != gen {
                return false;
            }
            g.links.clear();
            g.listed = listed;
            for (step, to) in [(1, &next), (-1, &prev)] {
                if let Some(to) = to {
                    g.links.push((from.into(), step, to.clone()));
                }
            }
            let keep: Vec<&PathBuf> = [&next, &prev].into_iter().flatten().collect();
            let gone: Vec<Entry> = {
                let (stay, gone): (Vec<Entry>, Vec<Entry>) =
                    std::mem::take(&mut g.entries).into_iter().partition(|e| keep.contains(&&e.path));
                g.entries = stay;
                gone
            };
            drop(g);
            self.let_leave(gone);
        }
        // (In a folder of two files the one ahead is also the one behind.)
        let next_ahead = if ahead < 0 { prev.clone() } else { next.clone() };
        let mut seen: Vec<PathBuf> = Vec::new();
        for to in [next, prev].into_iter().flatten() {
            if seen.contains(&to) {
                continue;
            }
            seen.push(to.clone());
            let have = self.lock().entries.iter().any(|e| e.path == to);
            if !have {
                let Some(_at) = self.begin(&to) else { return false };
                self.prefetch(gen, &to, canvas, next_ahead.as_ref() == Some(&to));
            }
            if self.lock().gen != gen {
                return false;
            }
        }
        true
    }

    /// Make the views of entries whose view is not for `canvas`.
    fn remake_views(&self, gen: u64, canvas: Canvas) {
        loop {
            // One entry at a time, taken out while its view is made.
            let _at = At(self, None);
            let entry = {
                let mut g = self.lock();
                if g.gen != gen {
                    return;
                }
                match g.entries.iter().position(|e| e.premade.as_ref().is_none_or(|p| p.canvas != canvas)) {
                    Some(i) => {
                        let entry = g.entries.swap_remove(i);
                        g.at = Some(entry.path.clone());
                        g.at_holds = Some((entry.frame.gone(), entry.bytes));
                        entry
                    }
                    None => return,
                }
            };
            let mut entry = entry;
            let old = entry.premade.take().map_or(0, |p| p.px.len() as u64);
            let made = make_view(&entry.store, &entry.frame, entry.levels.as_deref(), entry.colour.as_deref(), canvas, workers());
            let mut g = self.lock();
            match made {
                Some(p) => {
                    entry.bytes = entry.bytes - old + p.px.len() as u64;
                    entry.premade = Some(p);
                    g.stats.remade += 1;
                    let limit = available_ram() / RAM_PART;
                    g.stats.limit = limit;
                    if g.gen != gen || g.held() + entry.bytes > limit {
                        // (A larger view that no longer fits: the entry goes.)
                        g.stats.over_budget += u64::from(g.gen == gen);
                        drop(g);
                        drop(entry);
                        continue;
                    }
                    g.entries.push(entry);
                    g.note_peak();
                }
                None => {
                    // No memory: everything goes.
                    g.stats.alloc_failures += 1;
                    drop(g);
                    self.drop_all();
                    return;
                }
            }
        }
    }

    fn prefetch(&self, gen: u64, path: &Path, canvas: Canvas, ahead: bool) {
        let file = dfv_engine::paths::long_path(path);
        // Taken before anything is read: a change while it is read makes it stale. (One that
        // wouldn't show in it, on a stick in the same two seconds, can't: not read ahead.)
        let shows = |s: &Stamp| s.1 % TICKS != 0 || std::fs::metadata(&file).and_then(|m| m.modified()).is_ok_and(super::previews::settled);
        let Some(stamped) = stamp(path).filter(shows) else {
            self.lock().stats.refused += 1;
            return;
        };
        let kind = dfv_engine::identify(&file).ok().flatten();
        let raw = if kind == Some(Kind::Raw) { Raw::Preview } else { Raw::No };
        if raw == Raw::No && !kind_prefetched(kind, ahead) {
            self.lock().stats.kinds_skipped += 1;
            return;
        }
        let quarter = workers();
        let sensor = SensorCell::default();
        let stop = Arc::new(AtomicI32::new(0));
        {
            let mut g = self.lock();
            if g.gen != gen {
                return;
            }
            g.opening = Some(stop.clone());
        }
        let open = || {
            #[cfg(test)]
            while self.deaf_open.load(Ordering::Acquire) && stop.load(Ordering::Acquire) == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            let budget = Budget { ram: dfv_engine::budget::ram_for_an_open(), workers: quarter };
            if raw == Raw::No {
                let room = canvas.geom(0, 0).room();
                return Store::open_shown(path, budget, How::default(), Arc::new(move || room)).ok();
            }
            let store = opener::raw_preview(path, budget)?;
            let known = opener::sensor(path, (store.header().width, store.header().height));
            let _ = sensor.set(known);
            matches!(known, Sensor::Rests(..)).then_some(store)
        };
        let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| stopping(&stop, open)));
        self.lock().opening = None;
        if stop.load(Ordering::Acquire) != 0 {
            return;
        }
        let store = match opened {
            Ok(Some(s)) => Arc::new(s),
            _ if raw == Raw::Preview => {
                self.lock().stats.kinds_skipped += 1;
                return;
            }
            _ => {
                // Refused, damaged, not a picture: never prefetched.
                self.lock().stats.refused += 1;
                return;
            }
        };
        let colour = match Screen::for_header(store.header()) {
            Ok(c) => c,
            Err(_) => {
                self.lock().stats.refused += 1;
                return;
            }
        };
        let h = store.header();
        // P4-11: never above the size cap (a key that may never come is not
        // worth gigabytes and seconds of CPU; such a picture shows a coarse
        // look at once anyway).
        let (w, h_) = h.held_size();
        if too_big(w, h_) || h.top > 0 {
            self.lock().stats.size_skipped += 1;
            return;
        }
        // Its levels count only when they are built with it (above 100 MP, P4-6).
        let held_levels = if super::bands::eager(h.width, h.height) { h.deepest as u32 } else { 0 };
        let need = bytes_of(h, held_levels) + view_bytes(canvas);
        {
            let mut g = self.lock();
            if g.gen != gen {
                return;
            }
            let limit = available_ram() / RAM_PART;
            g.stats.limit = limit;
            if g.entries.len() + 1 > MAX_PICTURES || g.held() + need > limit {
                g.stats.over_budget += 1;
                return;
            }
            g.inflight = Some(Inflight { path: path.into(), store: store.clone(), decoding: false, bytes: need });
        }
        // Test only: `delay_ms`, and the opener's `linger` (every load sleeps
        // first), before the load starts (a prefetch told to stop meanwhile
        // never loads).
        let delay = self.delay_ms.load(Ordering::Acquire).max(self.opener.linger_ms());
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        let made = self.load(gen, path, store.clone(), colour, canvas, quarter, need, stamped);
        let made = made.map(|e| e.map(|e| Entry { raw, sensor, ..e }));
        let mut g = self.lock();
        g.inflight = None;
        match made {
            Ok(Some(entry)) if g.gen == gen => {
                let limit = g.stats.limit;
                g.entries.push(entry);
                g.stats.made += 1;
                if g.entries.len() > MAX_PICTURES || g.held() > limit {
                    g.stats.violations += 1;
                }
                g.note_peak();
            }
            Ok(_) => {}
            Err(()) => {
                g.stats.alloc_failures += 1;
                drop(g);
                self.drop_all();
            }
        }
    }

    /// Load the store to its end, build its levels and make its view. Ok(None):
    /// stopped or failed (thrown away); Err: no memory.
    #[allow(clippy::too_many_arguments)]
    fn load(
        &self,
        gen: u64,
        path: &Path,
        store: Arc<Store>,
        colour: Option<Arc<Screen>>,
        canvas: Canvas,
        workers: usize,
        bytes: u64,
        stamp: Stamp,
    ) -> Result<Option<Entry>, ()> {
        let h = store.header();
        // The store's frame: new, or the file's mapping (PHASE4_DESIGN 6.1).
        let Ok(frame) = store.frame() else { return Err(()) };
        let frame = Arc::new(frame);
        {
            // From here on the load is run (and so ends, also if told to stop).
            let mut g = self.lock();
            if g.gen != gen || store.status().cancelled() {
                return Ok(None);
            }
            if let Some(f) = g.inflight.as_mut() {
                f.decoding = true;
            }
            if let Some(at) = g.at_holds.as_mut() {
                at.1 += bytes;
            }
        }
        let t1 = Instant::now();
        #[cfg(test)]
        while self.deaf.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| store.load(&*frame)));
        let times = Arc::new(OnceLock::new());
        let _ = times.set((trace::now(), t1.elapsed().as_secs_f64() * 1e3));
        let st = store.status();
        if st.cancelled() || st.error().is_some() || !st.done() || st.warning().is_some() || self.lock().gen != gen {
            // (A damaged file's warning is shown by an open of its own.)
            return Ok(None);
        }
        // Its levels as the window would have them (P4-6): built now only
        // for a picture above 100 MP; the view below draws level
        // `level_for` gives from level 0 on the fly.
        let levels = if h.deepest > 0 {
            let Some(l) = Levels::for_frame(&frame, (h.deepest - h.top) as u32, st.band_h(), st.bands()) else { return Err(()) };
            if super::bands::eager(h.width, h.height) && !(l.want() && l.build_all(&frame, st, workers)) {
                return Ok(None);
            }
            Some(Arc::new(l))
        } else {
            None
        };
        if self.lock().gen != gen {
            return Ok(None);
        }
        let Some(premade) = make_view(&store, &frame, levels.as_deref(), colour.as_deref(), canvas, workers) else { return Err(()) };
        let (raw, sensor) = (Raw::No, SensorCell::default());
        Ok(Some(Entry { path: path.into(), store, frame, levels, colour, times, raw, sensor, premade: Some(premade), bytes, stamp: Some(stamp) }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::app_events::key;
    use super::super::app_start::{pictures, Viewer};
    use super::super::opener::Trigger;
    use super::super::os::{Key, Mods};
    use super::*;

    const NONE: Mods = Mods { shift: false, ctrl: false };

    fn reads_ahead() -> bool {
        // (A weak PC reads nothing ahead when a picture is opened.)
        !weak_pc() || Some(eprintln!("what is read ahead, which a weak PC doesn't: skipped")).is_none()
    }

    /// The picture `file`, 90 x 60 of one colour. (No TIFF: those stay in use.)
    fn paint(file: &Path, colour: [u8; 3]) {
        std::fs::write(file, [b"P6 90 60 255\n".to_vec(), colour.repeat(90 * 60)].concat()).unwrap();
    }

    impl Cache {
        /// Nothing left to read ahead of the picture on the screen.
        pub fn idle(&self) -> bool {
            let g = self.lock();
            !self.on() || g.weak || g.current.is_some() && !g.dirty && g.inflight.is_none() && g.at.is_none() && !g.links.is_empty()
        }
    }

    /// Until `n` pictures are held and nothing more is on its way.
    fn until_held(v: &Viewer, n: usize) {
        v.until("the pictures ahead", |a| {
            let g = a.cache.lock();
            g.entries.len() == n && !g.dirty && g.inflight.is_none() && g.entries.iter().all(|e| e.premade.is_some())
        });
    }

    /// Paging to what has been read ahead: shown in the key's own handler,
    /// the one left kept, and one that has changed on the disk read anew.
    #[test]
    fn the_next_picture_is_there() {
        if !reads_ahead() {
            return;
        }
        let dir = pictures("ahead", &[("1.tif", 90, 60, [200, 0, 0]), ("2.tif", 90, 60, [0, 200, 0]), ("4.tif", 90, 60, [9, 9, 9])]);
        paint(&dir.join("3.ppm"), [0, 0, 200]);
        let v = Viewer::open_ahead(dir.join("1.tif"), (300, 241));
        v.until_shown("1.tif");
        until_held(&v, 2);
        for (k, name, colour) in [(Key::PageDown, "2.tif", [0, 200, 0]), (Key::PageDown, "3.ppm", [0, 0, 200]), (Key::PageUp, "2.tif", [0, 200, 0])] {
            assert!(key(v.win, k, NONE, false));
            assert_eq!(v.colour_at(150, 120), colour, "{name}: at once");
            v.until_shown(name);
            until_held(&v, 2);
        }
        let stats = |v: &Viewer| v.app(|a| a.cache.report().stats);
        assert_eq!((stats(&v).hits, stats(&v).stale, stats(&v).violations), (3, 0, 0));
        paint(&dir.join("3.ppm"), [1, 2, 3]);
        assert!(key(v.win, Key::PageDown, NONE, false));
        v.until_shown("3.ppm");
        assert_eq!(v.colour_at(150, 120), [1, 2, 3]);
        assert_eq!((stats(&v).hits, stats(&v).stale), (3, 1));
        v.end(dir);
    }

    /// A picture saved anew by another program is read anew: while it was on the
    /// screen, and in the same second as before.
    #[test]
    fn a_picture_changed_on_the_disk() {
        if !reads_ahead() {
            return;
        }
        let dir = pictures("changed", &[]);
        let file = |n: u32| dir.join(format!("{n}.ppm"));
        let save = |n: u32, colour, ms: u64| {
            paint(&file(n), colour);
            let at = std::time::UNIX_EPOCH + Duration::from_millis(1_700_000_000_100 + ms);
            std::fs::File::options().write(true).open(file(n)).unwrap().set_modified(at).unwrap();
        };
        for (n, colour) in [(1, [200, 0, 0]), (2, [0, 200, 0]), (3, [0, 0, 200])] {
            save(n, colour, 0);
        }
        let v = Viewer::open_ahead(file(1), (300, 241));
        v.until_shown("1.ppm");
        until_held(&v, 2);
        save(1, [1, 2, 3], 1);
        let to = |k: Key, name: &str| {
            assert!(key(v.win, k, NONE, false));
            v.until_shown(name);
            until_held(&v, 2);
            let stats = v.app(|a| a.cache.report().stats);
            (v.colour_at(150, 120), stats.hits, stats.stale)
        };
        assert_eq!(to(Key::PageDown, "2.ppm"), ([0, 200, 0], 1, 0));
        assert_eq!(to(Key::PageUp, "1.ppm"), ([1, 2, 3], 1, 1), "not as it was read");
        save(2, [4, 5, 6], 1);
        assert_eq!(to(Key::PageDown, "2.ppm"), ([4, 5, 6], 1, 2));
        // What hasn't changed is there at once.
        assert_eq!(to(Key::PageUp, "1.ppm"), ([1, 2, 3], 2, 2));
        v.end(dir);
    }

    /// A file on a slow network is shown as it was read, without waiting; that
    /// it has changed since is seen once it answers.
    #[test]
    fn a_slow_file_is_shown_and_then_looked_at() {
        if !reads_ahead() {
            return;
        }
        let dir = pictures("lateness", &[("1.tif", 90, 60, [200, 0, 0]), ("2.tif", 90, 60, [0, 200, 0])]);
        paint(&dir.join("3.ppm"), [0, 0, 200]);
        let v = Viewer::open_ahead(dir.join("1.tif"), (300, 241));
        v.until_shown("1.tif");
        until_held(&v, 2);
        let long = Duration::from_secs(1);
        folder::slow::set(&dir, Some(long));
        let t = Instant::now();
        assert!(key(v.win, Key::PageDown, NONE, false));
        assert_eq!(v.colour_at(150, 120), [0, 200, 0]);
        assert!(t.elapsed() < long / 2, "{:?}", t.elapsed());
        v.until("its look", |a| a.cache.lock().late.is_none());
        assert_eq!(v.app(|a| (a.cache.report().stats.hits, a.cache.report().stats.stale, a.pending_path.is_some())), (1, 0, false));
        folder::slow::set(&dir, None);
        v.until_shown("2.tif");
        until_held(&v, 2);
        paint(&dir.join("3.ppm"), [1, 2, 3]);
        folder::slow::set(&dir, Some(long));
        assert!(key(v.win, Key::PageDown, NONE, false));
        assert_eq!(v.colour_at(150, 120), [0, 0, 200], "as it was read");
        v.until("the file as it is now", |a| a.cache.report().stats.stale == 1);
        folder::slow::set(&dir, None);
        v.until("it opened anew", |a| a.pending_path.is_none());
        v.until_shown("3.ppm");
        assert_eq!(v.colour_at(150, 120), [1, 2, 3]);
        v.end(dir);
    }

    /// The picture asked for comes first: what is being read ahead is told to
    /// stop, and its thread has less of the processor all along (Linux: that is
    /// looked at; Windows' background mode is asked for the same way).
    #[test]
    fn reading_ahead_gives_way() {
        if !reads_ahead() {
            return;
        }
        let dir = pictures("yield", &[("1.tif", 90, 60, [200, 0, 0]), ("2.tif", 90, 60, [0, 200, 0]), ("3.tif", 90, 60, [0, 0, 200]), ("4.tif", 90, 60, [9, 9, 9])]);
        let v = Viewer::open_ahead(dir.join("1.tif"), (300, 241));
        // It has the next picture open, and waits a long time before it reads it.
        v.app(|a| a.cache.set_delay(3_000));
        v.until("reading ahead", |a| a.cache.report().inflight.is_some());
        assert!(v.app(|a| a.cache.report().background));
        #[cfg(target_os = "linux")]
        {
            // (And those of other tests.)
            let all = nice("dfv-prefetch");
            assert!(!all.is_empty() && all.iter().all(|n| *n == 10), "{all:?}");
        }
        let store = v.app(|a| a.cache.lock().inflight.as_ref().map(|f| f.store.clone())).unwrap();
        v.app(|a| a.open_path(dir.join("3.tif"), Trigger::Open));
        assert!(store.status().cancelled());
        v.until_shown("3.tif");
        let r = v.app(|a| a.cache.report());
        assert_eq!((r.stats.cancelled, r.stats.made, store.status().done()), (1, 0, false));
        drop(store);
        v.app(|a| a.cache.set_delay(0));
        v.until("its end", |a| a.cache.report().inflight.is_none());
        v.end(dir);
    }

    /// A picture read ahead by a reader that can't be stopped holds up nothing:
    /// neither another picture asked for, nor itself, nor what is read ahead next.
    #[test]
    fn a_deaf_reader_holds_nobody_up() {
        if !reads_ahead() {
            return;
        }
        for to in ["3.tif", "2.tif"] {
            let dir = pictures("deaf", &[("1.tif", 90, 60, [200, 0, 0]), ("2.tif", 90, 60, [0, 200, 0]), ("3.tif", 90, 60, [0, 0, 200]), ("4.tif", 90, 60, [9, 9, 9])]);
            let v = Viewer::open_ahead(dir.join("1.tif"), (300, 241));
            v.app(|a| a.cache.deaf.store(true, Ordering::Release));
            v.until("reading ahead", |a| a.cache.report().inflight.is_some_and(|f| f.1));
            let reader = v.app(|a| a.cache.lock().inflight.as_ref().map(|f| f.store.clone())).unwrap();
            if to == "2.tif" {
                assert!(key(v.win, Key::PageDown, NONE, false));
            } else {
                v.app(|a| a.open_path(dir.join(to), Trigger::Open));
            }
            v.until_shown(to);
            let r = v.app(|a| a.cache.report());
            assert!(reader.status().cancelled() && !reader.status().done(), "{to}: it runs on");
            assert_eq!((r.stats.cancelled, r.stats.made, r.stats.hits), (1, 0, 0), "{to}");
            v.app(|a| a.cache.deaf.store(false, Ordering::Release));
            drop(reader);
            until_held(&v, 2);
            v.end(dir);
        }
    }

    /// One that is still being opened is told to stop, too (P6-N3h: on a Mac an open may wait for ImageIO for half a minute).
    #[test]
    fn what_is_being_opened_ahead_is_told_to_stop() {
        if !reads_ahead() {
            return;
        }
        for to in ["3.tif", "2.tif"] {
            let dir = pictures("opened_ahead", &[("1.tif", 90, 60, [200, 0, 0]), ("2.tif", 90, 60, [0, 200, 0]), ("3.tif", 90, 60, [0, 0, 200]), ("4.tif", 90, 60, [9, 9, 9])]);
            let v = Viewer::open_ahead(dir.join("1.tif"), (300, 241));
            v.app(|a| a.cache.deaf_open.store(true, Ordering::Release));
            v.until("opening ahead", |a| a.cache.lock().opening.is_some());
            let stop = v.app(|a| a.cache.lock().opening.clone()).unwrap();
            if to == "2.tif" {
                assert!(key(v.win, Key::PageDown, NONE, false));
            } else {
                v.app(|a| a.open_path(dir.join(to), Trigger::Open));
            }
            v.until_shown(to);
            assert_eq!(stop.load(Ordering::Acquire), 1, "{to}");
            v.app(|a| a.cache.deaf_open.store(false, Ordering::Release));
            until_held(&v, 2);
            v.end(dir);
        }
    }

    /// For the record (P5-9): from the key to the picture on screen, in the folder
    /// `DFV_PAGED`: its first two pictures with nothing read ahead, with the second
    /// there, and pressed in the middle of its fetch; and that last as it was while
    /// an open waited for the fetch's end. Alone, plain `--release`:
    /// `cargo test --release -p dfv_app measure_paging -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn measure_paging() {
        let Some(dir) = std::env::var_os("DFV_PAGED").map(PathBuf::from) else { return };
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        let name = files[1].file_name().unwrap().to_string_lossy().into_owned();
        let once = |how: &str| {
            let client = (1900, 1000);
            let v = if how == "nothing read ahead" { Viewer::open(Some(files[0].clone()), client) } else { Viewer::open_ahead(files[0].clone(), client) };
            v.until_shown(&files[0].file_name().unwrap().to_string_lossy());
            match how {
                "nothing read ahead" => {}
                "read ahead" => v.until("the next", |a| a.cache.lock().entries.iter().any(|e| e.path.ends_with(&name) && e.premade.is_some())),
                _ => {
                    // (Or it is there already: a small one.)
                    v.until("its fetch", |a| a.cache.report().inflight.is_some_and(|f| f.1) || a.cache.report().stats.made > 0);
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            if how == "in its fetch, waited for" {
                v.app(|a| {
                    let store = a.cache.lock().inflight.as_ref().map(|f| f.store.clone());
                    store.inspect(|s| a.opener.retire(s));
                });
            }
            let t = Instant::now();
            assert!(key(v.win, Key::PageDown, NONE, false));
            v.until_shown(&name);
            t.elapsed().as_secs_f64() * 1e3
        };
        let ways = ["nothing read ahead", "read ahead", "in its fetch, waited for", "in its fetch"];
        let mut ms = [const { Vec::new() }; 4];
        for _ in 0..9 {
            ways.iter().zip(&mut ms).for_each(|(how, ms)| ms.push(once(how)));
        }
        for (how, ms) in ways.iter().zip(&mut ms) {
            ms.sort_by(f64::total_cmp);
            println!("{how:26} {:7.1} ms (median of 9), {:7.1} to {:7.1}", ms[4], ms[0], ms[8]);
        }
    }

    /// The `nice` values of the threads whose names start so.
    #[cfg(target_os = "linux")]
    fn nice(name: &str) -> Vec<i32> {
        let of = |t: u32| {
            let stat = std::fs::read_to_string(format!("/proc/self/task/{t}/stat")).ok()?;
            stat[stat.rfind(')')? + 1..].split_whitespace().nth(16)?.parse().ok()
        };
        super::super::steps::threads_now().iter().filter(|t| t.1.starts_with(name)).filter_map(|t| of(t.0)).collect()
    }

    /// The threads that decode for reading ahead decode what the user asks for, too:
    /// they give way to nobody. (In a process of its own: here nothing else has
    /// started them.)
    #[cfg(target_os = "linux")]
    #[test]
    fn the_shared_threads_do_not_give_way() {
        if !super::super::steps::alone("viewer::cache::tests::the_shared_threads_do_not_give_way") || !reads_ahead() {
            return;
        }
        let dir = pictures("shared", &[("1.tif", 90, 60, [200, 0, 0])]);
        std::fs::write(dir.join("2.ppm"), [b"P6 6000 4000 255\n".to_vec(), [0, 200, 0].repeat(6000 * 4000)].concat()).unwrap();
        let v = Viewer::open_ahead(dir.join("1.tif"), (900, 641));
        v.until_shown("1.tif");
        until_held(&v, 1);
        assert_eq!(nice("dfv-prefetch"), [10]);
        let shared = nice("dfv-core-");
        println!("{} shared threads: {shared:?}", shared.len());
        assert_eq!(shared, vec![0; dfv_core::api::pool_threads()]);
        assert!(key(v.win, Key::PageDown, NONE, false));
        v.until_shown("2.ppm");
        assert!(nice("dfv-").iter().filter(|n| **n != 0).count() <= 2, "reading ahead, and writing a preview");
        assert_eq!(nice("dfv-core-"), shared);
        v.end(dir);
    }

    #[test]
    fn picture_bytes_count_the_frame_and_every_level() {
        assert_eq!(picture_bytes(5184, 3456, 0), 5184 * 3456 * 3);
        let want: u64 = (0..=3).map(|k| (5184u64 >> k) * (3456u64 >> k) * 3).sum();
        assert_eq!(picture_bytes(5184, 3456, 3), want);
        // Odd sizes halve down (as Levels::new's buffers).
        assert_eq!(picture_bytes(5, 3, 1), 5 * 3 * 3 + 2 * 1 * 3);
    }

    #[test]
    fn kinds_that_take_long_are_not_prefetched() {
        for ahead in [true, false] {
            for k in [Kind::Raw, Kind::RawMaybe] {
                assert!(!kind_prefetched(Some(k), ahead), "{k:?}");
            }
            assert!(!kind_prefetched(None, ahead));
            for k in [Kind::Jpeg, Kind::Png, Kind::Tiff, Kind::Webp, Kind::Gif, Kind::Fits, Kind::Bmp, Kind::Avif, Kind::JpegXl] {
                assert!(kind_prefetched(Some(k), ahead), "{k:?}");
            }
        }
    }

    #[test]
    fn heic_and_jpeg_xr_are_prefetched_only_ahead() {
        for k in [Kind::Heif, Kind::JpegXr] {
            assert!(kind_prefetched(Some(k), true));
            assert!(!kind_prefetched(Some(k), false));
        }
        // Ahead: the last page key's direction; the folder's next before one.
        assert_eq!([None, Some(1), Some(3), Some(0), Some(-1), Some(-2)].map(ahead), [1, 1, 1, 1, -1, -1]);
    }

    /// The worker's own pass over a folder of HEIC files, no window: only
    /// the file ahead is opened and kept; on a weak PC's one step too.
    #[test]
    fn a_pass_takes_the_heic_ahead_and_no_other() {
        let data = std::env::var_os("DFV_BENCH_DATA").map(PathBuf::from);
        let data = data.unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data"));
        let photo = data.join("corpus/open/photo_heic/photo.heic");
        if !photo.is_file() {
            eprintln!("photo.heic not in the corpus: skipped");
            return;
        }
        if !dfv_engine::small::heif_ready() {
            eprintln!("nothing here decodes HEVC: skipped");
            return;
        }
        let dir = std::env::temp_dir().join(format!("dfv-ahead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |n: &str| dir.join(n);
        for n in ["1.heic", "2.heic", "3.heic"] {
            std::fs::copy(&photo, file(n)).unwrap();
        }
        let canvas = Canvas { w: 300, h: 200, dpi: 96 };
        let opener = super::super::opener::get();
        for (only, step, kept, skipped) in [(None, 1, "3.heic", 1), (None, -1, "1.heic", 1), (Some(-1), -1, "1.heic", 0)] {
            let cache = Cache::new(opener, true);
            assert!(cache.pass(0, &file("2.heic"), canvas, only, step));
            let r = cache.report();
            let held: Vec<PathBuf> = r.entries.iter().map(|e| PathBuf::from(&e.0)).collect();
            assert_eq!(held, [file(kept)], "{only:?} {step}");
            assert_eq!((r.stats.made, r.stats.kinds_skipped), (1, skipped), "{only:?} {step}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_weak_pc_rule() {
        assert!(weak_pc_for(Some(2), 8 << 30));
        assert!(weak_pc_for(Some(3), 8 << 30));
        assert!(!weak_pc_for(Some(4), 8 << 30));
        assert!(!weak_pc_for(Some(32), WEAK_FREE));
        assert!(weak_pc_for(Some(32), WEAK_FREE - 1));
        // DFV_SIM_RAM_MB=1024: 45 % of 1 GiB free.
        assert!(weak_pc_for(Some(32), 1024 * (1 << 20) * 45 / 100));
        // Unknown CPUs count as 4 (as worker_count_for).
        assert!(!weak_pc_for(None, 8 << 30));
    }

    #[test]
    fn the_size_cap() {
        assert!(!too_big(10_000, 10_000));
        assert!(too_big(10_001, 10_000));
        assert!(too_big(31_000, 21_000));
        assert!(!too_big(5184, 3456));
    }

    #[test]
    fn a_quarter_of_the_workers() {
        assert_eq!([None, Some(2), Some(8), Some(9), Some(16), Some(32)].map(workers_for), [1, 1, 1, 2, 3, 7]);
    }

    #[test]
    fn the_view_of_a_canvas_of_nothing_is_empty() {
        let c = Canvas { w: 900, h: 641, dpi: 144 };
        let g = c.geom(5184, 3456);
        assert_eq!((g.cw, g.ch, g.s), (900.0, 641.0, 1.5));
        assert_eq!(view_bytes(c), 900 * 641 * 4);
        assert_eq!(view_bytes(Canvas { w: -1, h: 5, dpi: 96 }), 0);
    }
}
