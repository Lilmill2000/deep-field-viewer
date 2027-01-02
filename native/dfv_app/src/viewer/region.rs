//! A picture held reduced, seen finer than the level it is held at
//! (PHASE4_DESIGN 9, P4-13): the part of level 0 the view needs, read again
//! from the file on a thread of its own (`dfv-region`), kept (one region at
//! a time), and drawn from as level 0 is (halved on the fly for a level
//! between 0 and `top`). Until it is in, the held level stands in, as
//! Python shows it at every zoom. A picture without pixels goes the same way:
//! the part of it that is seen is drawn at the very zoom (`drawn.rs`, P6-F19).

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use dfv_engine::sizeless::same;
use dfv_engine::{Budget, Error, RegionReader, Store};

use super::os::{Msg, Win};
use super::render::Rect;
use super::view::View;

/// The most bytes of level 0 a region may hold: a view needing more (one
/// just finer than a deep `top`) shows the held level instead.
pub const REGION_MAX: u64 = 128 << 20;

/// Regions read so far (the test pipe's `region_reads`).
pub static READS: AtomicU64 = AtomicU64::new(0);

/// Columns `x0..x1`, rows `y0..y1` of level 0, or of a picture without pixels as
/// large as it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl Span {
    pub fn covers(&self, o: &Span) -> bool {
        self.x0 <= o.x0 && self.y0 <= o.y0 && self.x1 >= o.x1 && self.y1 >= o.y1
    }

    pub fn bytes(&self) -> u64 {
        (self.x1 - self.x0) as u64 * (self.y1 - self.y0) as u64 * 3
    }
}

/// What a view of a `w` x `h` picture held at level `top` needs of level 0
/// on `canvas` (`need`: what it shows, with three pixels round it for the
/// filters), and the region to ask for (`ask`: that with a quarter of the
/// canvas more each way, so a short pan stays inside). Both start on a
/// multiple of `2**top`, so a level halved from them is the stored one
/// exactly. None when the region would hold more than `REGION_MAX`.
pub fn wanted(v: &View, canvas: Rect, w: u32, h: u32, top: u32) -> Option<(Span, Span)> {
    let (cw, ch) = (canvas.w.max(0) as f64, canvas.h.max(0) as f64);
    if cw <= 0.0 || ch <= 0.0 || v.zoom <= 0.0 {
        return None;
    }
    let (ax, ay) = v.to_image(0.0, 0.0, cw, ch);
    let (bx, by) = v.to_image(cw, ch, cw, ch);
    let g = 1u64 << top;
    let span = |m: f64| -> Option<Span> {
        let (mx, my) = (m * cw / v.zoom, m * ch / v.zoom);
        let lo = |a: f64, mm: f64| ((a - mm - 3.0).floor().max(0.0) as u64 / g * g) as u32;
        let hi = |b: f64, mm: f64, n: u32| ((b + mm + 3.0).ceil().max(0.0) as u64).div_ceil(g).saturating_mul(g).min(n as u64) as u32;
        let s = Span { x0: lo(ax, mx), y0: lo(ay, my), x1: hi(bx, mx, w), y1: hi(by, my, h) };
        (s.x0 < s.x1 && s.y0 < s.y1).then_some(s)
    };
    let (need, ask) = (span(0.0)?, span(0.25)?);
    (ask.bytes() <= REGION_MAX).then_some((need, ask))
}

/// A region read.
pub struct Have {
    pub span: Span,
    /// How many times its own size the picture is there: 1, or a drawing's.
    pub scale: f64,
    pub rgb: Arc<Vec<u8>>,
    /// How long it took to be read or drawn.
    pub ms: f64,
}

impl Have {
    /// The pixel at (`x`, `y`) of level 0 or of the drawing, when the region holds it.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        let s = &self.span;
        if !(s.x0..s.x1).contains(&x) || !(s.y0..s.y1).contains(&y) {
            return None;
        }
        let i = (((y - s.y0) * (s.x1 - s.x0) + (x - s.x0)) * 3) as usize;
        self.rgb.get(i..i + 3).map(|p| [p[0], p[1], p[2]])
    }
}

/// What a `dfv-region` thread hands back: what told it to stop, and the pixels.
type Done = (Arc<AtomicI32>, Result<Have, Why>);

/// Why there are none.
#[derive(Debug)]
struct Why {
    words: String,
    /// For want of memory: another time there may be enough.
    memory: bool,
}

impl From<&str> for Why {
    fn from(words: &str) -> Why {
        Why { words: words.into(), memory: false }
    }
}

impl From<Error> for Why {
    fn from(e: Error) -> Why {
        Why { memory: super::opener::for_memory(&e), words: e.reason }
    }
}

/// What is being read: the scale, the span, and what tells it to stop.
type Asked = (f64, Span, Arc<AtomicI32>);

/// The regions of the picture on screen.
#[derive(Default)]
pub struct Regions {
    token: u64,
    reader: Arc<Mutex<Slot<RegionReader>>>,
    /// The picture's reader can't read a region: the held level is shown.
    cant: Arc<AtomicBool>,
    pub have: Option<Have>,
    asked: Option<Asked>,
    /// Drawings are drawn one after the other: one told to stop has let go of its
    /// memory before the next takes its own.
    turn: Arc<Mutex<()>>,
    /// What couldn't be drawn, at which scale: the last two, since a view is asked
    /// for with more around it, and then without.
    undrawn: Option<(f64, [Option<Span>; 2])>,
    done: Arc<Mutex<Option<Done>>>,
    /// The memory there is for a drawing, in place of the PC's.
    #[cfg(test)]
    pub ram: Option<u64>,
    /// A drawing takes long, as on a slow PC: nothing is drawn wider than it is seen.
    #[cfg(test)]
    pub slow: bool,
    /// The last region read failed (it is not asked for again until the view moves).
    pub failed: Option<String>,
    /// It failed for want of memory, and the user has been told so.
    pub short: bool,
    pub told: bool,
}

impl Regions {
    /// Forget everything of another picture.
    fn picture(&mut self, token: u64) {
        if self.token != token {
            self.stop();
            *self = Regions { token, turn: self.turn.clone(), ..Regions::default() };
        }
    }

    /// Whatever is being read stops, and what there is goes.
    pub fn stop(&mut self) {
        if let Some((.., c)) = self.asked.take() {
            c.store(1, Ordering::Release);
        }
        self.have = None;
        self.undrawn = None;
    }

    /// The region there is of picture `token`.
    pub fn of(&self, token: u64) -> Option<&Have> {
        self.have.as_ref().filter(|_| self.token == token)
    }

    /// Whether `span` was asked for at this scale, and couldn't be drawn.
    pub fn cant_draw(&self, scale: f64, span: Span) -> bool {
        self.undrawn.is_some_and(|(s, u)| same(s, scale) && u.contains(&Some(span)))
    }

    /// The picture (its token) the regions are of.
    pub fn token(&self) -> u64 {
        self.token
    }

    pub fn cant(&self) -> bool {
        self.cant.load(Ordering::Acquire)
    }

    /// The region read for `token` that covers `need`, taking a finished
    /// read in first.
    pub fn covering(&mut self, token: u64, need: &Span) -> Option<&Have> {
        self.picture(token);
        self.take_done();
        self.have.as_ref().filter(|h| h.span.covers(need))
    }

    /// Take a finished read in: true when a new region came. (One that isn't waited
    /// for any more is let go.)
    pub fn take_done(&mut self) -> bool {
        let done = self.done.lock().unwrap_or_else(|p| p.into_inner()).take();
        let Some((of, got)) = done else { return false };
        let Some((scale, span, _)) = self.asked.take_if(|(.., c)| Arc::ptr_eq(c, &of)) else { return false };
        match got {
            Ok(have) => {
                self.have = Some(have);
                (self.failed, self.short) = (None, false);
                true
            }
            Err(e) => {
                (self.failed, self.short) = (Some(e.words), e.memory);
                let last = self.undrawn.filter(|(s, _)| same(*s, scale)).and_then(|(_, [last, _])| last);
                self.undrawn = Some((scale, [Some(span), last]));
                false
            }
        }
    }

    /// Ask for `span` of `store`'s level 0 (unless it is being read): a read
    /// asked for before is told to stop. `win` is told when it is in (`Msg::Region`).
    pub fn ask(&mut self, token: u64, store: &Arc<Store>, span: Span, win: Win) {
        self.picture(token);
        if self.cant() || self.asked.as_ref().is_some_and(|(_, s, _)| s.covers(&span)) {
            return;
        }
        // The last region goes now: the new one takes its place.
        self.stop();
        let (reader, cant, store) = (self.reader.clone(), self.cant.clone(), store.clone());
        self.start(1.0, span, win, move |cancel| {
            let r = reader_in(&reader, &cant, cancel, || store.region_reader())?;
            if cancel.load(Ordering::Acquire) != 0 {
                return Err("cancelled".into());
            }
            READS.fetch_add(1, Ordering::Relaxed);
            r.read(span.x0, span.y0, span.x1, span.y1, cancel, beside_the_window(dfv_engine::worker_count())).map_err(Why::from)
        });
    }

    /// What is being drawn at another scale than this stops; what couldn't be there
    /// may be asked for again.
    pub fn only_for(&mut self, scale: f64) {
        self.undrawn = self.undrawn.filter(|(s, _)| same(*s, scale));
        if let Some((.., c)) = self.asked.take_if(|(of, ..)| !same(*of, scale)) {
            c.store(1, Ordering::Release);
        }
    }

    /// Have `span` of a picture without pixels drawn `scale` times its size, `need`
    /// being what is seen of it (unless that is being drawn). Till it is there what
    /// was drawn last stays.
    pub fn draw(&mut self, token: u64, store: &Arc<Store>, scale: f64, (need, span): (Span, Span), win: Win) {
        self.picture(token);
        let coming = |(of, s, _): &Asked| same(*of, scale) && s.covers(&need);
        if self.asked.as_ref().is_some_and(coming) || self.cant_draw(scale, span) {
            return;
        }
        if let Some((.., c)) = self.asked.take() {
            c.store(1, Ordering::Release);
        }
        let (turn, store) = (self.turn.clone(), store.clone());
        #[cfg(test)]
        let told = self.ram;
        #[cfg(not(test))]
        let told = None;
        self.start(scale, span, win, move |cancel| {
            let _turn = in_turn(&turn, cancel).ok_or("cancelled")?;
            let sizeless = store.header().sizeless.as_ref().ok_or("it has pixels")?;
            READS.fetch_add(1, Ordering::Relaxed);
            // (A quarter of the threads is the window's, for what is drawn meanwhile.)
            let all = dfv_engine::worker_count();
            let budget = Budget { ram: told.unwrap_or_else(dfv_engine::budget::ram_for_an_open), workers: (all - all.div_ceil(4)).max(1) };
            sizeless.by.draw(scale, [span.x0, span.y0, span.x1, span.y1], budget, cancel).map_err(Why::from)
        });
    }

    /// `read` on a thread of its own; then the window is told.
    fn start(&mut self, scale: f64, span: Span, win: Win, read: impl FnOnce(&AtomicI32) -> Result<Vec<u8>, Why> + Send + 'static) {
        let cancel = Arc::new(AtomicI32::new(0));
        self.asked = Some((scale, span, cancel.clone()));
        let done = self.done.clone();
        let spawned = std::thread::Builder::new().name("dfv-region".into()).spawn(move || {
            let t = Instant::now();
            let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read(&cancel)))
                .unwrap_or_else(|_| Err("the region's reader failed".into()));
            let ms = t.elapsed().as_secs_f64() * 1e3;
            let got = got.map(|rgb| Have { span, scale, rgb: Arc::new(rgb), ms });
            let mut done = done.lock().unwrap_or_else(|p| p.into_inner());
            // (Looked at here: whoever was asked after this one was told to stop finds
            // its own result in the place for it, not this one over it.)
            if cancel.load(Ordering::Acquire) != 0 {
                return;
            }
            *done = Some((cancel, got));
            drop(done);
            win.post(Msg::Region);
        });
        if spawned.is_err() {
            self.asked = None;
        }
    }

    /// A read that ends with `e`.
    #[cfg(test)]
    pub fn refused(&mut self, e: Error, win: Win) {
        self.start(1.0, Span { x0: 0, y0: 0, x1: 8, y1: 8 }, win, move |_| Err(e.into()));
    }

    /// What stops the one being read.
    #[cfg(test)]
    pub fn stops(&self) -> Option<Arc<AtomicI32>> {
        self.asked.as_ref().map(|(.., c)| c.clone())
    }

    /// The span being read, if one is.
    pub fn asked(&self) -> Option<Span> {
        self.asked.as_ref().map(|(_, s, _)| *s)
    }
}

/// A picture's reader, once it is made, and when it was refused memory last.
struct Slot<T> {
    made: Option<Arc<T>>,
    refused: Option<Instant>,
}

impl<T> Default for Slot<T> {
    fn default() -> Slot<T> {
        Slot { made: None, refused: None }
    }
}

/// After a refusal of memory so long goes by before the reader is asked for again: that
/// plans the file anew, and while the view is moved each frame asks.
const AGAIN: Duration = Duration::from_millis(500);

/// The threads for the pixels that somebody looks at and moves over: of a PC of up to
/// 8 CPUs, which `all` are, one stays free for the window (P6-N4).
fn beside_the_window(all: usize) -> usize {
    if all <= 8 { (all - 1).max(2) } else { all }
}

/// The reader in `slot`, made now if there is none; `cant`: there never will be.
fn reader_in<T>(slot: &Mutex<Slot<T>>, cant: &AtomicBool, cancel: &AtomicI32, make: impl Fn() -> Result<T, Error>) -> Result<Arc<T>, Why> {
    let mut slot = in_turn(slot, cancel).ok_or("cancelled")?;
    if let Some(r) = &slot.made {
        return Ok(r.clone());
    }
    while slot.refused.is_some_and(|t| t.elapsed() < AGAIN) {
        if cancel.load(Ordering::Acquire) != 0 {
            return Err("cancelled".into());
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    match make() {
        Ok(r) => Ok(slot.made.insert(Arc::new(r)).clone()),
        Err(e) => {
            let why = Why::from(e);
            cant.store(!why.memory, Ordering::Release);
            slot.refused = Some(Instant::now());
            Err(why)
        }
    }
}

/// `turn`, once whoever has it is done; None: told to stop before.
fn in_turn<'a, T>(turn: &'a Mutex<T>, cancel: &AtomicI32) -> Option<MutexGuard<'a, T>> {
    while cancel.load(Ordering::Acquire) == 0 {
        match turn.try_lock() {
            Ok(turn) => return Some(turn),
            Err(TryLockError::Poisoned(p)) => return Some(p.into_inner()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While the view is moved every frame asks for another part, and each tells the one
    /// before to stop: a picture whose reader is refused memory isn't planned for each.
    #[test]
    fn a_reader_refused_memory_is_not_asked_for_with_every_frame() {
        let (slot, cant, plans) = (Mutex::default(), AtomicBool::new(false), AtomicI32::new(0));
        let refuse = || -> Result<u8, Error> {
            plans.fetch_add(1, Ordering::Relaxed);
            Err(Error::memory("none"))
        };
        let begun = Instant::now();
        assert!(reader_in(&slot, &cant, &AtomicI32::new(0), refuse).is_err_and(|e| e.memory));
        for _ in 0..12 {
            let cancel = AtomicI32::new(0);
            std::thread::scope(|s| {
                let one = s.spawn(|| reader_in(&slot, &cant, &cancel, refuse));
                std::thread::sleep(Duration::from_millis(16));
                cancel.store(1, Ordering::Release);
                assert!(one.join().unwrap().is_err());
            });
        }
        let most = 1 + (begun.elapsed().as_millis() / AGAIN.as_millis()) as i32;
        assert!(plans.load(Ordering::Relaxed) <= most && !cant.load(Ordering::Relaxed), "{plans:?} plans, {most} at most");
        // One told to stop already plans nothing; the last one asked for gets its reader.
        let asked = plans.load(Ordering::Relaxed);
        assert!(reader_in(&slot, &cant, &AtomicI32::new(1), refuse).is_err() && plans.load(Ordering::Relaxed) == asked);
        assert_eq!(reader_in(&slot, &cant, &AtomicI32::new(0), || Ok(7)).map(|r| *r).ok(), Some(7));
        assert!(begun.elapsed() >= AGAIN);
    }

    #[test]
    fn wanted_covers_the_view_on_whole_groups() {
        let c = Rect { x: 0, y: 0, w: 900, h: 600 };
        // 100 % at the picture's top-left corner.
        let v = View { zoom: 1.0, cx: 450.0, cy: 300.0, fitted: false };
        let (need, ask) = wanted(&v, c, 30000, 20000, 2).unwrap();
        assert_eq!((need.x0, need.y0), (0, 0));
        assert!(need.x1 >= 900 && need.y1 >= 600 && need.x1 % 4 == 0);
        assert!(ask.covers(&need) && ask.x1 >= 900 + 225);
        // The far corner: clamped to the picture.
        let v = View { zoom: 1.0, cx: 30000.0 - 450.0, cy: 20000.0 - 300.0, fitted: false };
        let (need, _) = wanted(&v, c, 30001, 20000, 2).unwrap();
        assert_eq!((need.x1, need.y1), (30001, 20000));
        assert_eq!(need.x0 % 4, 0);
        // Too much of level 0 for one region.
        let v = View { zoom: 0.02, cx: 15000.0, cy: 10000.0, fitted: false };
        assert!(wanted(&v, c, 30000, 20000, 7).is_none());
    }
}
