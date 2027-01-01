//! The opener thread (PHASE3_DESIGN §6.3; `Main.open_path` 1844-1886,
//! `_open_next` 1888-1914, `_open_one` 1916-1934, `_retire` 1936-1941,
//! `_settle` 1943-1955).
//!
//! Only the newest picture asked for is opened. A request bumps the token
//! and replaces the one waiting (`want`); the opener thread (`dfv-open`,
//! started when none is running) takes the newest, waits until every store told
//! to stop has stopped (`settle`: their memory is back before the next is
//! budgeted; for one whose reader can't be stopped it waits only where memory
//! is short), skips it if a newer one has been asked for, opens it (`Store::open` with `ram_for_an_open()` plus what the picture on
//! screen holds, which it gives back when replaced) and starts its load on a
//! thread of its own (`dfv-load`), then hands it to the window and waits (up
//! to 10 s) until the window has taken it before opening the next. A store
//! opened for a request that is no longer the newest is retired at once.
//!
//! The window is told through `inbox` + `Msg::Opened`; a load's end through
//! `Msg::Loaded` (its token) once `times` is set. Before the window
//! exists (the picture named at start, §3.1 step 2) nothing is posted; the
//! window looks at the inbox when it publishes its handle.
//!
//! Test hooks (DFV_TEST=1, §15.1): `hold` (an open waits before `Store::open`
//! until released), `linger` (every load sleeps first and cannot be
//! interrupted; every open sleeps first) and the counts the paging test
//! checks (opens, most at once, a store opened while one told to stop was
//! still loading).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use dfv_engine::budget::ram_for_an_open;
use dfv_engine::how::Count;
use dfv_engine::raw_preview::RawPreview;
use dfv_engine::work::stopping;
use dfv_engine::{worker_count, Budget, Error, ErrorKind, Frame, How, Kind, Look, Store};

use super::cache::{self, Stamp};
use super::colour::Screen;
use super::os::{Msg, Win};
use super::{previews, trace};

/// What asked for a picture (the trace's `trigger`, §3.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Argv,
    Key,
    Arrow,
    Open,
    Drop,
    /// A camera RAW's real decode, needed while its embedded preview is shown (§12b).
    Raw,
}

impl Sensor {
    /// Of a sensor's picture of `size` beside a JPEG of `shown` pixels.
    pub fn beside(size: (u32, u32), shown: (u32, u32)) -> Sensor {
        let as_good = shown.0.max(shown.1) as u64 * 100 >= size.0.max(size.1) as u64 * AS_GOOD;
        if as_good { Sensor::Rests(size.0, size.1) } else { Sensor::AtOnce }
    }

    /// The picture is much smaller than the JPEG (Canon's sRAW and mRAW).
    pub fn smaller(self, shown: (u32, u32)) -> bool {
        matches!(self, Sensor::Rests(w, h) if (w.max(h) as u64) * 100 < shown.0.max(shown.1) as u64 * AS_GOOD)
    }
}

impl Trigger {
    pub fn name(self) -> &'static str {
        match self {
            Trigger::Argv => "argv",
            Trigger::Key => "key",
            Trigger::Arrow => "arrow",
            Trigger::Open => "open",
            Trigger::Drop => "drop",
            Trigger::Raw => "raw",
        }
    }
}

/// What a store is of a camera RAW (§12b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Raw {
    /// Not a RAW's preview or its real decode: any picture.
    No,
    /// The RAW's embedded JPEG; `Sensor` says whether it stays.
    Preview,
    /// The RAW's real decode, loaded to the end before it is handed over, to
    /// replace the preview.
    Real,
}

/// What a RAW file has besides the JPEG it is shown by (PHASE6_DESIGN 5.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sensor {
    /// A picture of this size, and the JPEG is as good to look at: it stays
    /// until the picture itself is needed.
    Rests(u32, u32),
    /// A picture much larger than the JPEG, or something is wrong with the file,
    /// which only reading it tells: it is read at once.
    AtOnce,
}

/// Once it is known.
pub type SensorCell = Arc<OnceLock<Sensor>>;

/// A JPEG of at least this many hundredths of the sensor picture's length is as good to look at.
const AS_GOOD: u64 = 90;

/// `Sensor` for the RAW file `path`, shown by a JPEG of `shown` pixels, by the
/// file's header: nothing is developed.
pub fn sensor(path: &std::path::Path, shown: (u32, u32)) -> Sensor {
    // (This takes no memory: where there is too little to develop the picture, the
    // JPEG is what is wanted.)
    let budget = Budget { ram: 1 << 50, workers: 1 };
    let looked = std::panic::catch_unwind(|| match Store::look(path, budget) {
        Ok(Look::Opened(store)) if store.header().note.is_none() => Some((store.header().width, store.header().height)),
        _ => None,
    });
    match looked {
        Ok(Some(size)) => Sensor::beside(size, shown),
        _ => Sensor::AtOnce,
    }
}

/// A picture waits so long at most for the memory of those before it, all its waits
/// together: `Opener::wait_gone`.
const GONE: Duration = Duration::from_secs(3);
/// And so much more for what is let go of after that (the levels given back, say).
const GONE_SINCE: Duration = Duration::from_millis(500);

/// What a picture has waited for memory.
#[derive(Clone, Copy, Default)]
struct Waited {
    token: u64,
    spent: Duration,
    /// Once that was `GONE`: what had been let go of till then (`Inner::left`) and
    /// isn't gone is not expected any more.
    over: Option<u64>,
}

/// A store told to stop has so long to do so before the next picture is opened beside it.
const STOPS: Duration = Duration::from_millis(300);
/// And no more than so many run on like that: they take the processor from it.
const DEAF: usize = 3;

/// A store told to stop whose load runs on.
struct Retiring {
    store: Arc<Store>,
    since: Instant,
    /// Another was opened meanwhile (`settle`).
    passed: bool,
}

/// A store being loaded, and when its load ended.
pub struct Loading {
    pub store: Arc<Store>,
    pub frame: Arc<Frame>,
    /// How its colours get to the screen (§11): None when shown as they are.
    pub colour: Option<Arc<Screen>>,
    /// (decode_done, decode_ms), set when the load has returned.
    pub times: Arc<OnceLock<(f64, f64)>>,
    /// The file as it was just before it was opened: what the next-picture
    /// cache knows the picture by when it is kept.
    pub stamp: Option<Stamp>,
    /// Of a RAW's preview: empty yet (`Opener::want_look`).
    pub sensor: SensorCell,
}

/// What the opener hands the window.
pub struct Opened {
    pub token: u64,
    pub path: PathBuf,
    pub result: Result<Loading, Error>,
    pub decode_started: f64,
    pub read_ms: f64,
    pub raw: Raw,
}

#[derive(Default)]
struct Stats {
    opens: u64,
    /// How many of these were a RAW's real decode.
    reals: u64,
    made: u64,
    at_once: u32,
    most: u32,
    problems: Vec<String>,
    /// The stores opened since the counts were reset that are in use still.
    stores: Vec<Weak<Store>>,
}

/// Which page of a file, and how many it has if that was counted, with the
/// `Stamp` the file had then.
#[derive(Clone, Copy, Debug, Default)]
pub struct Page {
    /// From 0.
    pub page: u32,
    pub known: Option<(Stamp, Count)>,
}

/// What is wanted of a file.
enum Want {
    /// The picture; of a RAW with a JPEG in it that (`Raw::Preview`).
    Picture(Page),
    /// The RAW's real decode (`want_real`).
    Real,
    /// `Sensor`, for the size of the JPEG shown (`want_look`).
    Look((u32, u32), SensorCell),
}

#[derive(Default)]
struct Inner {
    /// The newest asked for: its token, its path, and what of it.
    wanted: Option<(u64, PathBuf, Want)>,
    /// The real decode under way: told to stop as soon as anything else is asked for.
    real: Option<Arc<Store>>,
    running: bool,
    retiring: Vec<Retiring>,
    /// Large things let go, with their bytes and number (`leaves`); how many there ever were.
    leaving: Vec<(Weak<()>, u64, u64)>,
    left: u64,
    /// Of the newest picture that had to.
    waited: Waited,
    /// The picture whose load was refused memory while some was about to come free.
    refused: u64,
    /// The pictures opened, and loaded, once more for that.
    opened_again: u64,
    loaded_again: u64,
    /// The window has taken the last result handed over (`_taken`).
    taken: bool,
    inbox: VecDeque<Opened>,
    hold: bool,
    /// Test only: a RAW's real decode waits while this is on.
    hold_raw: bool,
    stats: Stats,
    /// The first frame's thread (P4-5) waits for the next hand-over
    /// (`arm_first`); `first_slot` keeps it for that thread even when the
    /// window has drained the inbox first, until the thread takes it or
    /// stops (`disarm_first`). `first_handed`: a picture was handed over
    /// while armed.
    first_armed: bool,
    first_handed: bool,
    first_slot: Option<Handed>,
}

impl Inner {
    fn stop_real(&mut self) {
        if let Some(store) = self.real.take() {
            store.status().cancel();
        }
    }
}

/// What was leaving the memory, in bytes, and how much ever left: `Opener::coming`.
type Coming = (u64, u64);

/// What the first frame's thread gets: token, store, frame, colour.
pub type Handed = (u64, Arc<Store>, Arc<Frame>, Option<Arc<Screen>>);

pub struct Opener {
    inner: Mutex<Inner>,
    changed: Condvar,
    /// The newest token asked for (`open_token`).
    token: AtomicU64,
    /// Not 0 once the picture that is being opened isn't the newest: its reader may be told so
    /// (a Mac's codec may take long at open, or never answer: P6-N3h).
    passed: AtomicI32,
    /// The window to post to (`Win`); 0 until it exists.
    win: AtomicIsize,
    /// Bytes the picture on screen holds (frame and levels).
    held: AtomicU64,
    /// Test only: ms every load sleeps before decoding, and every open before `Store::open`.
    linger_ms: AtomicU64,
    open_delay_ms: AtomicU64,
    /// Test only: `DFV_TEST_BAND_MS` (the slow sink of bands.rs).
    band_ms: AtomicU64,
    /// Test only: `DFV_TEST_SPREAD=1`, every picture whose plan decodes band
    /// by band loads in the spread order (PHASE4_DESIGN 8.1), whatever its size.
    spread: AtomicBool,
    /// The room a picture will have (for one without pixels).
    pub canvas: Arc<super::drawn::Canvas>,
}

static OPENER: OnceLock<Opener> = OnceLock::new();

/// The process's opener (made on first use).
pub fn get() -> &'static Opener {
    OPENER.get_or_init(Opener::new)
}

/// The opener's counts, for the test pipe.
pub struct Counts {
    pub opens: u64,
    pub reals: u64,
    pub made: u64,
    pub most: u32,
    pub problems: Vec<String>,
    pub running: bool,
    pub retiring: usize,
    pub hold: bool,
    pub hold_raw: bool,
    pub wanted: bool,
}

impl Opener {
    /// (One of a test's own, too; the viewer's is `get`'s.)
    pub fn new() -> Opener {
        Opener {
            inner: Mutex::new(Inner::default()),
            changed: Condvar::new(),
            token: AtomicU64::new(0),
            passed: AtomicI32::new(0),
            win: AtomicIsize::new(0),
            held: AtomicU64::new(0),
            linger_ms: AtomicU64::new(0),
            open_delay_ms: AtomicU64::new(0),
            band_ms: AtomicU64::new(0),
            spread: AtomicBool::new(false),
            canvas: Arc::default(),
        }
    }

    /// Tell the window, if there is one yet.
    fn post(&self, msg: Msg) {
        Win(self.win.load(Ordering::Acquire)).post(msg);
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The newest token asked for.
    pub fn token(&self) -> u64 {
        self.token.load(Ordering::Acquire)
    }

    /// `open_path`'s part on the opener: a new token for `path`, which
    /// replaces any request still waiting; the thread is started if it is
    /// not running. Gives the token.
    pub fn want(&'static self, path: PathBuf) -> u64 {
        self.want_page(path, Page::default())
    }

    /// The same for one page of the file.
    pub fn want_page(&'static self, path: PathBuf, page: Page) -> u64 {
        let token = self.newer();
        self.ask(token, path, Want::Picture(page));
        token
    }

    /// A new token; what is being opened is no longer wanted.
    fn newer(&self) -> u64 {
        let token = self.token.fetch_add(1, Ordering::AcqRel) + 1;
        self.passed.store(1, Ordering::Release);
        token
    }

    /// A picture put on screen without the opener (a next-picture cache hit,
    /// §9): a new token, so that anything the opener still hands over (a
    /// RAW's real decode) is for an older picture and let go; a request
    /// still waiting is forgotten. Gives the token.
    pub fn bump(&self) -> u64 {
        let token = self.newer();
        let mut g = self.lock();
        g.wanted = None;
        g.stop_real();
        self.changed.notify_all();
        token
    }

    /// The real decode of the camera RAW whose preview is on screen (§12b),
    /// under the preview's token: nothing when a newer picture has been
    /// asked for meanwhile.
    pub fn want_real(&'static self, token: u64, path: PathBuf) {
        if token == self.token() {
            self.ask(token, path, Want::Real);
        }
    }

    /// The picture `token` once more, that there was no memory for (P6-W5).
    pub fn again(&'static self, token: u64, path: PathBuf, page: u32) {
        if token == self.token() {
            self.ask(token, path, Want::Picture(Page { page, known: None }));
        }
    }

    /// Whether the picture `token`, whose load was refused memory, is loaded once more:
    /// when some was about to come free then, or some has been `given` back. Once.
    pub fn load_again(&self, token: u64, given: bool) -> bool {
        let mut g = self.lock();
        let worth = token == self.token() && (given || g.refused == token) && g.loaded_again != token;
        if worth {
            g.loaded_again = token;
        }
        worth
    }

    /// `Sensor` of the RAW whose preview of `shown` pixels is on screen, into
    /// `told`; then `Msg::Opened`. A real decode wanted meanwhile comes instead.
    pub fn want_look(&'static self, token: u64, path: PathBuf, shown: (u32, u32), told: SensorCell) {
        if token == self.token() {
            self.ask(token, path, Want::Look(shown, told));
        }
    }

    fn ask(&'static self, token: u64, path: PathBuf, what: Want) {
        let start = {
            let mut g = self.lock();
            g.stop_real();
            g.wanted = Some((token, path, what));
            let start = !g.running;
            g.running = true;
            start
        };
        self.changed.notify_all();
        if start {
            let spawned = std::thread::Builder::new().name("dfv-open".into()).spawn(move || self.run());
            if spawned.is_ok() {
                super::steps::spawned();
            }
            if spawned.is_err() {
                let mut g = self.lock();
                g.running = false;
                if let Some((t, p, what)) = g.wanted.take() {
                    if let Want::Look(_, told) = what {
                        let _ = told.set(Sensor::AtOnce);
                        return self.post(Msg::Opened);
                    }
                    g.inbox.push_back(Opened {
                        token: t,
                        path: p,
                        // (No thread to be had: there is no memory for its stack.)
                        result: Err(Error::memory(dfv_engine::messages::NO_MEMORY_OPEN)),
                        decode_started: trace::now(),
                        read_ms: 0.0,
                        raw: if matches!(what, Want::Real) { Raw::Real } else { Raw::No },
                    });
                    self.post(Msg::Opened);
                }
            }
        }
    }

    /// The window exists: post to it from now on, and now if something is
    /// waiting already.
    pub fn publish(&self, win: Win) {
        let g = self.lock();
        self.win.store(win.0, Ordering::Release);
        if !g.inbox.is_empty() {
            win.post(Msg::Opened);
        }
    }

    /// The first frame's thread (P4-5, `first.rs`): wait, `limit` at most,
    /// until the opener has handed over the newest picture asked for, and
    /// give its store, frame and colour without taking it (the window takes
    /// it as before). None when it failed, a newer one was asked for, `stop`
    /// says so, or the time is up.
    pub fn wait_handed(&self, limit: Duration, stop: &dyn Fn() -> bool) -> Option<Handed> {
        let end = Instant::now() + limit;
        let mut g = self.lock();
        loop {
            if stop() {
                return None;
            }
            let token = self.token();
            // Handed over while armed: kept for this thread even if the
            // window has taken the inbox already (the race P4-5's verify
            // found: the window drew the first frame itself).
            if let Some(h) = g.first_slot.take() {
                return (h.0 == token).then_some(h);
            }
            if let Some(o) = g.inbox.iter().rev().find(|o| o.token == token) {
                return match &o.result {
                    Ok(l) if o.raw == Raw::No || o.raw == Raw::Preview => {
                        Some((token, l.store.clone(), l.frame.clone(), l.colour.clone()))
                    }
                    _ => None,
                };
            }
            let now = Instant::now();
            if now >= end {
                return None;
            }
            g = self.changed.wait_timeout(g, end - now).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Wake whatever waits on the opener (`wait_handed` told to stop).
    pub fn wake(&self) {
        let _g = self.lock();
        self.changed.notify_all();
    }

    /// The first frame's thread is started (P4-5): keep the hand-over for
    /// it (`first_slot`): the one in the inbox already (handed over before
    /// the window existed), else the next.
    pub fn arm_first(&self) {
        let mut g = self.lock();
        let token = self.token();
        let slot = g.inbox.iter().rev().find(|o| o.token == token).and_then(|o| match &o.result {
            Ok(l) if o.raw == Raw::No || o.raw == Raw::Preview => Some((token, l.store.clone(), l.frame.clone(), l.colour.clone())),
            _ => None,
        });
        g.first_armed = true;
        g.first_handed = slot.is_some();
        g.first_slot = slot;
    }

    /// The first frame's thread is done with the opener: nothing more is
    /// kept for it (the slot's store is not held past it).
    pub fn disarm_first(&self) {
        let mut g = self.lock();
        g.first_armed = false;
        g.first_slot = None;
        self.changed.notify_all();
    }

    /// The picture `token` was handed over while the first frame's thread
    /// was armed (it has it, or will at once).
    pub fn first_handed(&self, token: u64) -> bool {
        let g = self.lock();
        g.first_armed && g.first_handed && token == self.token()
    }

    /// What the opener has handed over since last asked.
    pub fn take(&self) -> Vec<Opened> {
        self.lock().inbox.drain(..).collect()
    }

    /// The window has put a result on screen or let it go (`_taken.set`).
    pub fn taken(&self) {
        self.lock().taken = true;
        self.changed.notify_all();
    }

    /// Tell a store no longer wanted to stop; the next open waits for it.
    pub fn retire(&self, store: &Arc<Store>) {
        store.status().cancel();
        let mut g = self.lock();
        if !store.status().done() && !g.retiring.iter().any(|r| Arc::ptr_eq(&r.store, store)) {
            g.retiring.push(Retiring { store: store.clone(), since: Instant::now(), passed: false });
        }
        // (Its load may be waiting.)
        self.changed.notify_all();
    }

    /// Something large that is let go, but may be in use for a moment yet (a
    /// preview written from it, its levels' builder): `wait_gone` waits until its
    /// memory is `gone` (`Frame::gone`, `Levels::gone`).
    pub fn leaves(&self, gone: Weak<()>, bytes: u64) {
        let mut g = self.lock();
        g.leaving.retain(|l| l.0.strong_count() > 0);
        if bytes > 0 {
            g.left += 1;
            let number = g.left;
            g.leaving.push((gone, bytes, number));
        }
    }

    /// (Without what the picture `token` has waited for in vain.)
    fn coming(&self, token: u64) -> Coming {
        let mut g = self.lock();
        g.leaving.retain(|l| l.0.strong_count() > 0);
        let over = Some(g.waited).filter(|w| w.token == token).and_then(|w| w.over).unwrap_or(0);
        (g.leaving.iter().filter(|l| l.2 > over).map(|l| l.1).sum(), g.left)
    }

    /// Whether memory has come free since `then`, or is about to: what was refused in
    /// between may be had now.
    fn came_since(&self, then: Coming) -> bool {
        then.0 > 0 || self.coming(0).1 != then.1
    }

    /// The memory the picture on screen holds (given back when it is replaced).
    pub fn set_held(&self, bytes: u64) {
        self.held.store(bytes, Ordering::Release);
    }

    // -------------------------------------------------------------- test hooks

    pub fn set_hold(&self, on: bool) {
        self.lock().hold = on;
        self.changed.notify_all();
    }

    pub fn set_hold_raw(&self, on: bool) {
        self.lock().hold_raw = on;
        self.changed.notify_all();
    }

    /// `linger`. Turned on (either time above 0), the counts start again
    /// (the test's `made`, `opening`, `problems`); turned off, they are kept.
    pub fn set_linger(&self, ms: u64, open_delay_ms: u64) {
        self.linger_ms.store(ms.min(60_000), Ordering::Release);
        self.open_delay_ms.store(open_delay_ms.min(60_000), Ordering::Release);
        if ms > 0 || open_delay_ms > 0 {
            self.lock().stats = Stats::default();
        }
    }

    /// Test only: the ms every load sleeps first (`linger`; the
    /// next-picture cache's prefetches wait as long, §9).
    pub fn linger_ms(&self) -> u64 {
        self.linger_ms.load(Ordering::Acquire)
    }

    pub fn set_band_ms(&self, ms: u64) {
        self.band_ms.store(ms, Ordering::Release);
    }

    pub fn set_spread(&self, on: bool) {
        self.spread.store(on, Ordering::Release);
    }

    pub fn counts(&self) -> Counts {
        let g = self.lock();
        Counts {
            opens: g.stats.opens,
            reals: g.stats.reals,
            made: g.stats.made,
            most: g.stats.most,
            problems: g.stats.problems.clone(),
            running: g.running,
            retiring: g.retiring.iter().filter(|r| !r.store.status().done()).count(),
            hold: g.hold,
            hold_raw: g.hold_raw,
            wanted: g.wanted.is_some(),
        }
    }

    // -------------------------------------------------------------- the thread

    fn run(&'static self) {
        loop {
            let (token, path, what) = {
                let mut g = self.lock();
                match g.wanted.take() {
                    Some(w) => {
                        g.taken = false;
                        w
                    }
                    None => {
                        g.running = false;
                        self.changed.notify_all();
                        return;
                    }
                }
            };
            if let Want::Look(shown, told) = &what {
                let _ = told.set(sensor(&path, *shown));
                self.post(Msg::Opened);
                continue;
            }
            let real = matches!(what, Want::Real);
            let page = if let Want::Picture(page) = what { page } else { Page::default() };
            // The pictures replaced or skipped are read until their loaders
            // notice they have been told to stop; until then their memory isn't free.
            self.settle(token, Duration::from_secs(30));
            self.wait_gone(token, 0, &|| token == self.token(), &|| !real && fits(&path, page.page));
            // (In this order, and not a plain store: a newer token taken from here on is told by `passed`, one before is seen here.)
            self.passed.swap(0, Ordering::AcqRel);
            if token != self.token() {
                continue; // a newer picture has been asked for since: that one, then
            }
            let decode_started = trace::now();
            let t0 = Instant::now();
            let stamp = cache::stamp(&path);
            let coming = self.coming(token);
            let result = self.open_one(&path, page.page, real);
            if self.once_more(token, &path, page, real, coming, result.as_ref().err()) {
                continue;
            }
            let read_ms = t0.elapsed().as_secs_f64() * 1e3;
            let mut raw = if real { Raw::Real } else { Raw::No };
            let result = match result {
                Ok((store, frame, preview)) => {
                    if let Some((_, count)) = page.known.filter(|k| stamp == Some(k.0)) {
                        store.pages_known(count);
                    }
                    if preview {
                        raw = Raw::Preview;
                    }
                    let times = Arc::new(OnceLock::new());
                    // The real decode is handed over once it is all in (it
                    // replaces a preview that is whole): the window is not
                    // told of its load's end, it is given it ended.
                    let token_told = if real { 0 } else { token };
                    if real {
                        self.lock().real = Some(store.clone());
                    }
                    self.start_load(token_told, store.clone(), frame.clone(), times.clone());
                    if real && !self.wait_loaded(token, &store, &times) {
                        self.retire(&store);
                        continue;
                    }
                    // A RAW is developed as it loads: one that fails there is
                    // handed over as failed, and the preview stays.
                    let went_wrong = if real { store.status().error() } else { None };
                    if self.once_more(token, &path, page, real, coming, went_wrong.as_ref()) {
                        continue;
                    }
                    // Still off the window's thread, while the load runs: how
                    // its colours get to the screen (`_open_one` 1927-1934).
                    let colour = went_wrong.map_or_else(|| Screen::for_header(store.header()), Err);
                    if token != self.token() {
                        self.retire(&store);
                        continue;
                    }
                    match colour {
                        Ok(colour) => Ok(Loading { store, frame, colour, times, stamp, sensor: SensorCell::default() }),
                        Err(e) => {
                            self.retire(&store);
                            Err(e)
                        }
                    }
                }
                Err(e) => Err(e),
            };
            let ok = result.is_ok();
            {
                let mut g = self.lock();
                if g.first_armed && !g.first_handed {
                    if let Ok(l) = &result {
                        if raw == Raw::No || raw == Raw::Preview {
                            g.first_slot = Some((token, l.store.clone(), l.frame.clone(), l.colour.clone()));
                            g.first_handed = true;
                        }
                    }
                }
                g.inbox.push_back(Opened { token, path, result, decode_started, read_ms, raw });
                self.post(Msg::Opened);
            }
            // The first frame's thread may be waiting for it (`wait_handed`).
            self.changed.notify_all();
            if ok {
                // Until the window has put it on screen (and told the one it
                // replaces to stop), or let it go, the next can't be budgeted.
                self.wait_taken(Duration::from_secs(10), &|| true);
            }
        }
    }

    /// A picture that was refused memory, while what those before it held was about to
    /// come free, is asked for once more: `wait_gone` waits for all of that then.
    fn once_more(&self, token: u64, path: &std::path::Path, page: Page, real: bool, coming: Coming, e: Option<&Error>) -> bool {
        if !e.is_some_and(for_memory) || !self.came_since(coming) {
            return false;
        }
        let mut g = self.lock();
        if token != self.token() || g.opened_again == token {
            return false;
        }
        g.opened_again = token;
        if g.wanted.is_none() {
            g.wanted = Some((token, path.into(), if real { Want::Real } else { Want::Picture(page) }));
        }
        true
    }

    /// Wait until the real decode's load has returned (true), or a newer
    /// picture has been asked for (false).
    fn wait_loaded(&self, token: u64, store: &Store, times: &OnceLock<(f64, f64)>) -> bool {
        loop {
            if token != self.token() || times.get().is_some() {
                self.lock().real = None;
                return token == self.token();
            }
            store.status().wait_timeout(Duration::from_millis(50));
            if store.status().done() {
                // `times` is set just after the load returns.
                let end = Instant::now() + Duration::from_secs(5);
                while times.get().is_none() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// Wait until the window has put the last picture handed over on screen, or let
    /// it go; `limit` at most, and as long as it is `wanted`, whose change is told
    /// (`changed`).
    fn wait_taken(&self, limit: Duration, wanted: &dyn Fn() -> bool) {
        let end = Instant::now() + limit;
        let mut g = self.lock();
        while !g.taken && wanted() {
            let now = Instant::now();
            if now >= end {
                return;
            }
            g = self.changed.wait_timeout(g, end - now).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Wait while another picture than `token` is being opened; `GONE` at most, and as
    /// long as this one is `wanted`.
    fn wait_others(&self, token: u64, wanted: &dyn Fn() -> bool) {
        let end = Instant::now() + GONE;
        let mut g = self.lock();
        while token != self.token() && g.running && wanted() {
            let now = Instant::now();
            if now >= end {
                return;
            }
            g = self.changed.wait_timeout(g, end - now).unwrap_or_else(|p| p.into_inner()).0;
        }
    }

    /// Wait until the pictures before have left the memory, where it is short for
    /// another like them or for `bytes` more, or the picture `token` was refused some;
    /// `GONE` at most in all that this picture waits, and no longer than it is `wanted`.
    /// (P6-W5. With enough of it: no wait.) Nor for a picture that `fits` in what is left:
    /// asked only where there would be a wait. (Should it be refused some nevertheless, it is
    /// asked for once more and waits then.)
    fn wait_gone(&self, token: u64, bytes: u64, wanted: &dyn Fn() -> bool, fits: &dyn Fn() -> bool) {
        let begun = Instant::now();
        let (refused, mut waited) = {
            let g = self.lock();
            let before = Some(g.waited).filter(|w| w.token == token);
            (g.opened_again == token || g.loaded_again == token, before.unwrap_or(Waited { token, ..Waited::default() }))
        };
        let before = waited.spent;
        let mut wait = || {
            waited.spent = before + begun.elapsed();
            let coming: u64 = {
                let mut g = self.lock();
                g.leaving.retain(|l| l.0.strong_count() > 0);
                if waited.spent >= GONE && !g.leaving.is_empty() {
                    waited.over.get_or_insert(g.left);
                }
                g.leaving.iter().filter(|l| waited.over.is_none_or(|over| l.2 > over)).map(|l| l.1).sum()
            };
            coming > 0 && waited.spent < GONE + GONE_SINCE && wanted() && (refused || short_for(coming.max(bytes)))
        };
        if !wait() || !refused && fits() {
            return;
        }
        // (Counted: a load may wait beside the next open.)
        previews::LET_GO.fetch_add(1, Ordering::AcqRel);
        while wait() {
            std::thread::sleep(Duration::from_millis(2));
        }
        previews::LET_GO.fetch_sub(1, Ordering::AcqRel);
        let mut g = self.lock();
        if token >= g.waited.token {
            g.waited = waited;
        }
    }

    /// Wait until every store told to stop has stopped, `limit` at most. Not every reader
    /// can be (one of a stranger's library's may be deaf for a while): after `STOPS` the
    /// picture `token` is opened beside it, unless memory is short for that or it was refused some.
    /// (A store that ImageIO reads on a Mac stops at once, but what ImageIO holds goes only when the thread left
    /// in it is back, and nobody here knows of that memory: PHASE6_DESIGN 5.1, P6-N3h.)
    fn settle(&self, token: u64, limit: Duration) {
        let end = Instant::now() + limit;
        loop {
            let (first, now) = {
                let mut g = self.lock();
                g.retiring.retain(|r| !r.store.status().done());
                if g.retiring.is_empty() {
                    return;
                }
                let now = Instant::now();
                let held = g.retiring.iter().map(|r| cache::bytes_of(r.store.header(), 0)).sum();
                let deaf = g.retiring.iter().all(|r| now >= r.since + STOPS);
                if deaf && g.opened_again != token && g.loaded_again != token && g.retiring.len() <= DEAF && !short_for(held) {
                    g.retiring.iter_mut().for_each(|r| r.passed = true);
                    return;
                }
                (g.retiring[0].store.clone(), now)
            };
            if now >= end {
                return;
            }
            first.status().wait_timeout((end - now).min(Duration::from_millis(50)));
        }
    }

    /// `ImageStore.open` on the opener thread, and the frame for it; for a
    /// camera RAW its embedded preview first (§12b; true: it is the
    /// preview). `real`: the RAW's real decode, with the preview on screen
    /// (whose memory is not given back to it: both are held until it is in).
    fn open_one(&self, path: &std::path::Path, page: u32, real: bool) -> Result<(Arc<Store>, Arc<Frame>, bool), Error> {
        {
            // `hold_open` (test only): wait here until released.
            let mut g = self.lock();
            while g.hold || (real && g.hold_raw) {
                g = self.changed.wait(g).unwrap_or_else(|p| p.into_inner());
            }
            g.stats.opens += 1;
            g.stats.reals += u64::from(real);
            g.stats.at_once += 1;
            g.stats.most = g.stats.most.max(g.stats.at_once);
            // Nothing told to stop may still be loading when the next picture is budgeted,
            // but for what `settle` let run on.
            let still: Vec<String> = g
                .stats
                .stores
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|s| s.status().cancelled() && !s.status().done())
                .filter(|s| !g.retiring.iter().any(|r| r.passed && Arc::ptr_eq(&r.store, s)))
                .map(|s| super::base_name(&s.header().path))
                .collect();
            if !still.is_empty() {
                let name = super::base_name(path);
                g.stats.problems.push(format!("{name} opened while {still:?} still loading"));
            }
        }
        let delay = self.open_delay_ms.load(Ordering::Acquire);
        if delay > 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        let result = std::panic::catch_unwind(|| -> Result<(Arc<Store>, Arc<Frame>, bool), Error> {
            // The picture on screen gives its memory back when this one replaces it.
            let held = if real { 0 } else { self.held.load(Ordering::Acquire) };
            let budget = Budget { ram: spare().saturating_add(held), workers: store_workers() };
            let (store, preview) = match (!real).then(|| raw_preview(path, budget)).flatten() {
                Some(store) => (store, true),
                // (A picture too big for memory is held reduced: P4-13.)
                None => {
                    let canvas = self.canvas.clone();
                    let how = How { page, ..How::default() };
                    (stopping(&self.passed, || Store::open_shown(path, budget, how, Arc::new(move || canvas.room())))?, false)
                }
            };
            // Level 0 in memory of its own, or for an uncompressed RGB TIFF
            // the file's mapping (P4-8, PHASE4_DESIGN 6.1).
            let frame = store.frame()?;
            Ok((Arc::new(store), Arc::new(frame), preview))
        })
        .unwrap_or_else(|_| Err(Error::internal("the picture's reader stopped unexpectedly")));
        let mut g = self.lock();
        g.stats.at_once -= 1;
        if let Ok((store, _, _)) = &result {
            g.stats.made += 1;
            // (One nobody has any more has ended.)
            g.stats.stores.retain(|s| s.strong_count() > 0);
            g.stats.stores.push(Arc::downgrade(store));
        }
        result
    }

    /// The load, on a thread of its own (`dfv-load`); `times` set and the
    /// window told when it returns.
    fn start_load(&'static self, token: u64, store: Arc<Store>, frame: Arc<Frame>, times: Arc<OnceLock<(f64, f64)>>) {
        let linger = self.linger_ms.load(Ordering::Acquire);
        let band_ms = self.band_ms.load(Ordering::Acquire);
        let make = || {
            let (store, frame, times) = (store.clone(), frame.clone(), times.clone());
            move || self.load(token, linger, band_ms, &store, frame, &times)
        };
        if std::thread::Builder::new().name("dfv-load".into()).spawn(make()).is_err() {
            // No thread to load on: load here (the next open waits for it).
            make()();
        } else {
            super::steps::spawned();
        }
    }

    fn load(&self, token: u64, linger: u64, band_ms: u64, store: &Store, frame: Arc<Frame>, times: &OnceLock<(f64, f64)>) {
        {
            if linger > 0 {
                std::thread::sleep(Duration::from_millis(linger)); // can't be interrupted
            }
            if self.spread.load(Ordering::Acquire) {
                store.set_spread(true);
            }
            let bytes = frame.stride() as u64 * frame.height() as u64;
            if token != 0 && self.held.load(Ordering::Acquire) > 0 && short_for(bytes) {
                // The picture it replaces is to be gone before this one's reader takes its share.
                // (When another is asked for, `taken` may already speak of that one.)
                let wanted = || !store.status().cancelled();
                self.wait_taken(Duration::from_secs(1), &|| wanted() && token == self.token());
                // And that one's opening is to have the little there is: this one is told to
                // stop when it is there, or goes on when it isn't to be had.
                self.wait_others(token, &wanted);
                self.wait_gone(token, bytes, &wanted, &|| false);
            }
            // (What the window hasn't replaced yet is about to go, too: it is late on a busy PC.)
            let replaces = self.held.load(Ordering::Acquire) > 0 && !self.lock().taken;
            let coming = self.coming(token);
            let t1 = Instant::now();
            // The outcome is in `store.status()` (error, warning, bands).
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if band_ms > 0 {
                    store.load(&super::bands::Slow { frame: &frame, ms: band_ms })
                } else {
                    store.load(&*frame)
                }
            }));
            if token != 0 && store.status().error().is_some_and(|e| for_memory(&e)) && (replaces || self.came_since(coming)) {
                self.lock().refused = token;
            }
            let _ = times.set((trace::now(), t1.elapsed().as_secs_f64() * 1e3));
            drop(frame);
            self.post(Msg::Loaded { token });
            // The pages that the open left uncounted (until the next picture stops it).
            if store.pages().more {
                store.count_pages(Duration::from_secs(60));
                self.post(Msg::Loaded { token });
            }
        }
    }
}

/// The memory there is for more pictures.
fn left() -> Option<u64> {
    let left = dfv_engine::sys::memory();
    // (Windows and macOS have no such limit; a job's is in `memory`.)
    #[cfg(target_os = "linux")]
    let left = left.into_iter().chain(dfv_engine::sys::addresses()).min();
    left
}

/// Whether memory is short for one more picture like one that holds `bytes`: it
/// takes as much, and its reader at times twice that beside.
pub fn short_for(bytes: u64) -> bool {
    left().is_some_and(|left| left / 4 < bytes)
}

/// Whether it was refused for want of memory: it may be had once there is more. (A reader
/// that sees it beforehand, or knows how much it would have taken, says `TooBig`.)
pub fn for_memory(e: &Error) -> bool {
    matches!(e.kind, ErrorKind::Memory | ErrorKind::TooBig)
}

/// `ram_for_an_open`; in a test that says so, no more than its job leaves it.
fn spare() -> u64 {
    let ram = ram_for_an_open();
    #[cfg(test)]
    if super::memory_tests::FREE_TOO.load(Ordering::Relaxed) {
        return left().map_or(ram, |left| ram.min(left));
    }
    ram
}

/// Whether page `page` of `path` can be shown with the memory that is left, by its size (a
/// look at its header). No, when that isn't known without decoding it. The most any reader
/// takes is some 20 bytes a pixel, but for a JPEG XL that is unpacked whole: 33 with an
/// opacity (`unpacked_takes` in the engine's jxl/mod.rs).
fn fits(path: &std::path::Path, page: u32) -> bool {
    let budget = Budget { ram: 1 << 50, workers: 1 };
    let looked = std::panic::catch_unwind(|| match Store::look_how(path, budget, How { page, ..How::default() }) {
        Ok(Look::Opened(store)) if store.header().sizeless.is_none() => Some((store.header().width, store.header().height, store.header().kind)),
        _ => None,
    });
    let Ok(Some((w, h, kind))) = looked else { return false };
    let pixel = if kind == Kind::JpegXl { 40 } else { 24 };
    // (Both: what can be had, and what is free, which the readers go by.)
    w as u64 * h as u64 * pixel + (32 << 20) <= left().map_or(u64::MAX, |left| left.min(spare()))
}

/// A camera RAW's embedded JPEG opened as the picture (§12b), or None: not
/// a RAW, no JPEG the engine takes in it, or `DFV_RAW_PREVIEW=0` (decision
/// 3 is pending: the switch turns the preview off). No COM here: the
/// preview is read by the engine's JPEG readers.
pub fn raw_preview(path: &std::path::Path, budget: Budget) -> Option<Store> {
    Store::open_preview(path, &preview_in(path, budget.ram)?, budget).ok()
}

/// Where that JPEG is.
pub fn preview_in(path: &std::path::Path, ram: u64) -> Option<RawPreview> {
    if std::env::var("DFV_RAW_PREVIEW").is_ok_and(|v| v == "0") {
        return None;
    }
    let file = dfv_engine::paths::long_path(path);
    if dfv_engine::identify(&file).ok()? != Some(dfv_engine::Kind::Raw) {
        return None;
    }
    dfv_engine::raw_preview::find(&file, ram).ok()?
}

/// The store's decode workers for a picture opened in the window:
/// `worker_count()`, or `DFV_WORKERS=n` capped to it (the Gate 3 workers
/// sweep, PHASE3_DESIGN §16; a bench knob, unset in normal use). Read once.
pub fn store_workers() -> usize {
    static WORKERS: OnceLock<usize> = OnceLock::new();
    *WORKERS.get_or_init(|| workers_from(std::env::var("DFV_WORKERS").ok().as_deref(), worker_count()))
}

/// `DFV_WORKERS`'s value read against `all` workers: a whole number from 1
/// up, capped at `all`; anything else (absent, 0, junk) gives `all`.
fn workers_from(value: Option<&str>, all: usize) -> usize {
    value.and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| n >= 1).map_or(all, |n| n.min(all))
}

#[cfg(test)]
mod tests {
    use super::workers_from;

    #[test]
    fn the_workers_knob() {
        assert_eq!(workers_from(None, 28), 28);
        assert_eq!(workers_from(Some("4"), 28), 4);
        assert_eq!(workers_from(Some(" 16 "), 28), 16);
        assert_eq!(workers_from(Some("64"), 28), 28);
        for junk in ["", "0", "-3", "all", "8.5"] {
            assert_eq!(workers_from(Some(junk), 28), 28, "{junk:?}");
        }
    }
}
