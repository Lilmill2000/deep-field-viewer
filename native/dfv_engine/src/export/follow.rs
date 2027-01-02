//! Encoding while the picture is still decoding (PHASE2_DESIGN §6).
//!
//! On the shortest road (level, no colour conversion, the crop's own size)
//! to JPEG, TIFF or JPEG XL, with the picture stored upright, the writer does
//! not wait for the load: a strip's tasks start as soon as the bands under its
//! rows (offset by the crop's `y`) are done. JPEG counts its sampled strips
//! first (the tables need all of them), then encodes; TIFF encodes its strips
//! in order; libjxl waits for the rows of each piece it fetches. The bytes are
//! the ones the writer makes from the finished frame:
//!
//! - steps 3-8 of the decision tree are worked out while the load runs, with
//!   free memory less the frame bytes not yet written; any other answer is
//!   worked out again after the load (`export`), so a refusal comes after
//!   the load's error, as in Python;
//! - the load's error (or cancel) is the answer whatever the writer did, and
//!   the `.part` file is removed;
//! - when a road gave up part-way and its rows were drawn again
//!   (`Status::resets` went up after rows were read), what was written is
//!   thrown away: the `.part` file is written again from the finished frame;
//! - `replace` comes only after the load has ended, so the source file is
//!   let go by then (§4.7).
//!
//! A level crop that is made smaller goes the same way, for every format: its
//! rows are made as those of the picture come (`shrunk`, P6-R5z), and a writer
//! that isn't one of these has them when they are all there.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use dfv_core::api::CoreError;

use super::geometry::{axis_crop_pixels, is_level, resized_plan, smaller_plan, View};
use super::jpeg::Stop;
use super::made::Whole;
use super::progress::Stage;
use super::shrunk::Smaller;
use super::tiff::Shape;
use super::{cancelled, loading_share, ms_since, refusal, steps, target, wait_for_load, Job, Loading, Refusal, Request, Road, Saved, Steps};
use crate::budget::ram_for_an_open;
use crate::error::Error;
use crate::png::png_decode_work;
use crate::sink::Frame;
use crate::sniff::Kind;
use crate::store::{Status, Store};

/// How long to wait for the load before looking again (§6 step 2).
pub(super) const LOOK_AGAIN: Duration = Duration::from_millis(10);

/// Rows for a writer: a picture held whole, or one still loading.
pub(super) trait Source: Sync {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    /// What a pixel is. (Only TIFF's writer takes any other.)
    fn shape(&self) -> Shape {
        Shape::RGB8
    }
    /// Bytes from one row to the next.
    fn stride(&self) -> usize;
    /// Rows `y0..y1` (`y0 < y1 <= height`): from the first pixel of row
    /// `y0` to the last of row `y1 - 1`. Only once `ready(y0, y1)` said so.
    fn rows(&self, y0: u32, y1: u32) -> &[u8];
    /// Whether rows `y0..y1` may be read yet.
    fn ready(&self, _y0: u32, _y1: u32) -> bool {
        true
    }
    /// Block until more rows may be ready (or a while has passed). An error
    /// stops the writer.
    fn wait(&self) -> Result<(), Stop> {
        Ok(())
    }
    /// Its load goes on, and this is the only picture that is converted: a core that has
    /// no rows to encode would wait. Not beside libjxl, which takes for each of its steps
    /// what threads of the pool are free: from it they would be taken (a detailed picture
    /// of 24 megapixels, 8 cores: 124 ms, and 143 so; on 3 to 6 nothing was gained).
    fn follows_alone(&self) -> bool {
        false
    }
    /// Where row 0 is, or would be.
    fn first_row(&self) -> *const u8;

    // For rows that are read from the file as they are asked for (`parts`).
    // From elsewhere they are there already, once `ready`.

    /// Whether each row is decoded again whenever it is asked for.
    fn made_anew(&self) -> bool {
        false
    }
    /// Each of `reads` is about to be read once, by a task of its own that asks
    /// for it with `need`, and says `read` when it is done with it.
    fn pass(&self, _reads: &mut dyn Iterator<Item = (u32, u32)>) {}
    fn need(&self, _y0: u32, _y1: u32) -> Result<(), CoreError> {
        Ok(())
    }
    fn read(&self, _y0: u32, _y1: u32) {}
    /// Have rows `y0..y1` there, on `threads` threads (so not from a task on
    /// the pool); they stay until `passed` them.
    fn fetch(&self, _y0: u32, _y1: u32, _threads: usize) -> Result<(), CoreError> {
        Ok(())
    }
    /// No row above `y` is read any more.
    fn passed(&self, _y: u32) {}
}

impl Source for View<'_> {
    fn first_row(&self) -> *const u8 {
        self.data.as_ptr()
    }
    fn width(&self) -> u32 {
        self.w
    }
    fn height(&self) -> u32 {
        self.h
    }
    fn stride(&self) -> usize {
        self.stride
    }
    fn rows(&self, y0: u32, y1: u32) -> &[u8] {
        let at = y0 as usize * self.stride;
        &self.data[at..at + (y1 - y0 - 1) as usize * self.stride + self.w as usize * 3]
    }
}

/// The crop `(x, y, w, h)` of a frame that is loading: rows are ready when
/// every band under them is done.
pub(super) struct Follower<'a> {
    status: &'a Status,
    frame: &'a Frame,
    crop: (u32, u32, u32, u32),
    band_h: u32,
    cancel: &'a AtomicI32,
    /// `resets()` when the rows taken so far were read.
    resets: AtomicU64,
    /// Whether any rows have been taken.
    taken: AtomicBool,
    /// `version()` when the bands were last looked at.
    seen: AtomicU64,
    /// Time spent in `wait`.
    waited: Mutex<Duration>,
    /// The bar until the first rows are taken; the writer tells it from then on.
    loading: Loading<'a>,
    alone: bool,
}

impl<'a> Follower<'a> {
    pub(super) fn new(store: &'a Store, frame: &'a Frame, crop: (u32, u32, u32, u32), cancel: &'a AtomicI32, stage: Stage<'a>, alone: bool) -> Follower<'a> {
        let status = store.status();
        Follower {
            status,
            frame,
            crop,
            band_h: store.header().band_h.max(1),
            cancel,
            resets: AtomicU64::new(status.resets()),
            taken: AtomicBool::new(false),
            seen: AtomicU64::new(status.version()),
            waited: Mutex::new(Duration::ZERO),
            loading: Loading::new(store, stage),
            alone,
        }
    }

    /// Whether what was taken is still good: no road has started again since.
    pub(super) fn kept(&self) -> bool {
        !self.taken.load(Ordering::Acquire) || self.status.resets() == self.resets.load(Ordering::Acquire)
    }

    pub(super) fn cancel(&self) -> &AtomicI32 {
        self.cancel
    }

    pub(super) fn waited(&self) -> Duration {
        *self.waited.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Source for Follower<'_> {
    fn follows_alone(&self) -> bool {
        self.alone
    }
    fn first_row(&self) -> *const u8 {
        let at = self.crop.1 as usize * self.stride() + self.crop.0 as usize * 3;
        // SAFETY: the crop lies inside the frame.
        unsafe { self.frame.as_ptr().add(at) }
    }
    fn width(&self) -> u32 {
        self.crop.2
    }
    fn height(&self) -> u32 {
        self.crop.3
    }
    fn stride(&self) -> usize {
        self.frame.stride()
    }
    fn rows(&self, y0: u32, y1: u32) -> &[u8] {
        let (x, y, w, _) = self.crop;
        let stride = self.frame.stride();
        // SAFETY: `ready(y0, y1)` found every band under these rows done, so
        // the load writes them no more, unless a road starts again: then
        // `resets` goes up and what is made of them is thrown away (`kept`).
        let rows = unsafe { self.frame.rows_at(y + y0, y + y1) };
        let at = x as usize * 3;
        &rows[at..at + (y1 - y0 - 1) as usize * stride + w as usize * 3]
    }

    fn ready(&self, y0: u32, y1: u32) -> bool {
        // `resets` first: the load clears the flags before it counts a reset.
        let r = self.status.resets();
        if r != self.resets.load(Ordering::Acquire) {
            if self.taken.load(Ordering::Acquire) {
                return false; // (`wait` says why)
            }
            self.resets.store(r, Ordering::Release);
        }
        // The version before the flags, so that a band marked after this
        // look wakes `wait`.
        self.seen.store(self.status.version(), Ordering::Release);
        let (top, bottom) = (self.crop.1 + y0, self.crop.1 + y1 - 1);
        let ready = (top / self.band_h..=bottom / self.band_h).all(|b| self.status.band_done(b as usize));
        if ready {
            self.taken.store(true, Ordering::Release);
        }
        ready
    }

    fn wait(&self) -> Result<(), Stop> {
        if cancelled(self.cancel) {
            self.status.cancel();
            return Err(Stop::Cancelled);
        }
        if !self.kept() {
            return Err(Stop::Again);
        }
        if self.status.done() {
            if self.status.error().is_some() || self.status.cancelled() || self.status.bands_left() != 0 {
                return Err(Stop::LoadEnded);
            }
            // Every row is ready now, or never will be.
            if self.crop.1 as u64 + self.crop.3 as u64 > self.status.bands() as u64 * self.band_h as u64 {
                return Err(Stop::Words(Error::internal("the load has fewer rows than the picture")));
            }
            return Ok(());
        }
        let t = Instant::now();
        self.status.wait_change(self.seen.load(Ordering::Acquire), LOOK_AGAIN);
        *self.waited.lock().unwrap_or_else(|p| p.into_inner()) += t.elapsed();
        if !self.taken.load(Ordering::Acquire) {
            self.loading.tell();
        }
        Ok(())
    }
}

/// The export of §6, when it applies: `None` when the request or the
/// picture is not for it, or steps 3-8 lead elsewhere (the caller then
/// waits for the load and decides again).
pub(super) fn try_follow(
    store: &Store,
    frame: &Frame,
    req: &Request,
    out: &Path,
    cancel: &AtomicI32,
) -> Option<Result<Saved, Refusal>> {
    let h = store.header();
    let status = store.status();
    let follows = matches!(req.fmt.key, "jpeg" | "tiff" | "jxl" | "webp" | "avif");
    if !req.overlap
        || h.turn != 1
        || !(follows || req.out_size.is_some())
        || req.dump_pixels.is_some()
        || (frame.width(), frame.height()) != (h.width, h.height)
    {
        return None;
    }
    // Free memory as it will be once the load has touched every page of the
    // frame (§6, "Free memory during the overlap").
    let ram = req.ram.or_else(|| {
        let frame_bytes = h.width as u128 * h.height as u128 * 3;
        // (A scratch file takes none.)
        let frame_bytes = if store.on_disk() { 0 } else { frame_bytes };
        let left = frame_bytes * status.bands_left() as u128 / status.bands().max(1) as u128;
        Some(ram_for_an_open().saturating_sub(left.min(u64::MAX as u128) as u64))
    });
    let s = steps(h, req, out, ram, None).ok()?;
    if !is_level(s.angle) || s.convert {
        return None;
    }
    let held = (h.width, h.height);
    let mut crop = axis_crop_pixels(s.b, held.0, held.1);
    // (WebP's encoder has the rows of a picture with loss as they land, so it
    // holds all it takes while the load holds its own. The others' memory comes
    // after that, or is small beside it: PHASE6_DESIGN 9.5, note of N4.)
    let own = (crop.2, crop.3) == (s.out_w, s.out_h);
    let both = if req.fmt.key == "webp" || !own { loading_holds(store) as f64 } else { 0.0 };
    let small = if own { 0.0 } else { s.raw as f64 };
    if !(follows || !own) || s.working + small + both > s.room() {
        return None;
    }
    let smaller = if own {
        None
    } else {
        // (On one thread, or once they are all there, its rows are made as well all at once.)
        let plan;
        (crop, plan) = match h.full {
            None => (crop, resized_plan(crop.2, crop.3, s.out_w, s.out_h, req.linear)),
            Some(_) => smaller_plan(s.b, held, (s.out_w, s.out_h), req.linear),
        };
        let large = h.width as u64 * h.height as u64 >= LARGE;
        let call = plan.resize.filter(|_| plan.affine.is_none() && req.threads > 1 && large && !status.done())?;
        Some(Smaller::new(&call)?)
    };
    Some(Job::new(store, req, out, &s, cancel).and_then(|job| follow(store, frame, job, &s, crop, smaller, follows)))
}

/// Pixels of a picture that is worth a thread of its own to follow it.
const LARGE: u64 = 2 << 20;

/// What the load holds besides the frame while it runs, about.
fn loading_holds(store: &Store) -> u64 {
    let h = store.header();
    let raw = h.width as u64 * h.height as u64 * 3;
    let own = store.scratch().min(raw as u128) as u64 * store.workers().min(store.status().bands()) as u64;
    match h.kind {
        Kind::Png | Kind::Apng => own + (png_decode_work(store.workers()) as u64).min(raw * 12 / 5),
        _ => own + store.holds(),
    }
}

/// Encode the crop as its rows land, or what is made `smaller` of it, then put it in
/// place once the load has ended well (§6 step 3). `follows`: the writer takes rows as they come.
fn follow(
    store: &Store,
    frame: &Frame,
    mut job: Job,
    s: &Steps,
    crop: (u32, u32, u32, u32),
    mut smaller: Option<Smaller>,
    follows: bool,
) -> Result<Saved, Refusal> {
    let (req, cancel) = (job.req, job.cancel);
    let all = Stage::all(req.progress.as_deref());
    let alone = req.part.is_none() && store.header().kind != Kind::JpegXl;
    let rows = Follower::new(store, frame, crop, cancel, all.upto(loading_share(store, req)), alone);
    job.phases.road = if store.on_disk() { Road::Scratch } else { Road::Memory };
    let t = Instant::now();
    // (From where the bar stands when the first rows are there: of a decoder that
    // gives them all at the end that is well on.)
    let rest = OnceLock::new();
    let told = |x| rest.get_or_init(|| all.upto(1.0)).at(x);
    let written = match &mut smaller {
        None => job.write_rows(&rows, &told),
        Some(smaller) => {
            job.most = job.most.saturating_sub(s.raw);
            let (written, ms) = smaller.made_for(&rows, req.threads, |made| {
                if follows {
                    return job.write_rows(made, &told);
                }
                while !made.ready(0, made.height()) {
                    made.wait()?;
                }
                Ok(())
            });
            job.phases.resample_ms = Some(ms);
            written
        }
    };
    job.phases.encode_ms = Some(ms_since(t));

    // The load's end: its error, or a cancel, is the answer (the writer has
    // removed the part on any stop; a finished part is removed here).
    let waited = Instant::now();
    let ended = wait_for_load(store, cancel, Stage::NONE);
    job.phases.wait_ms = Some((rows.waited() + waited.elapsed()).as_secs_f64() * 1000.0);
    if let Err(refusal) = ended {
        if written.is_ok() {
            target::remove(&job.part);
        }
        return Err(refusal);
    }
    // (Of a file, scratch or the picture's own, whose pages may have been lost.)
    if let Err(e) = frame.kept() {
        if written.is_ok() {
            target::remove(&job.part);
        }
        return Err(Refusal::Words(e));
    }
    // (Rows that are there at once, as a mapped file's, are written after it.)
    job.started = store.status().loaded_at().map_or_else(Instant::now, |at| at.max(job.started));
    match written {
        Ok(_) if rows.kept() => {
            job.phases.followed = true;
            if let (Some(smaller), false) = (&smaller, follows) {
                job.save_pixels(&smaller.view(), all.upto(1.0))?;
            }
        }
        // Rows were drawn again after they were read (or the writer saw the
        // load end without them, which wait_for_load has ruled out): write
        // the part again from the finished frame.
        Ok(_) | Err(Stop::Again) | Err(Stop::LoadEnded) => {
            // SAFETY: the load that writes the frame has finished (wait_for_load).
            let full = View { data: unsafe { frame.rows_shared() }, stride: frame.stride(), w: frame.width(), h: frame.height() };
            let (x, y, w, h) = crop;
            if smaller.take().is_some() {
                job.make_and_write(s, &Whole::Held(full), store.header().grey, all)?;
            } else {
                job.save_pixels(&full.crop(x, y, w, h), all)?;
            }
            job.phases.redone = true;
        }
        Err(stop) => return Err(refusal(req.fmt.key, stop, cancel)),
    }
    let resampler = job.phases.resample_ms.map(|_| "dfv_core");
    job.finish(resampler)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::Budget;
    use crate::error::ErrorKind;
    use crate::export::{export, formats, Progress, NOT_LOADED};
    use crate::store::{Fill, Header, Plan, Whole};
    use std::path::PathBuf;
    use std::sync::{Arc, Weak};

    const W: u32 = 4000;
    /// (Over two of the pieces libjxl fetches, of 2048 rows and a few more.)
    const H: u32 = 4352;
    const BAND_H: u32 = 128;

    fn pixel(y: u32, x: u32) -> [u8; 3] {
        [((x * 7 + y * 3) % 256) as u8, ((x ^ y) % 251) as u8, ((x / 16 + y / 5) % 256) as u8]
    }

    type Hook = Box<dyn Fn(&Store, u32) -> Result<(), Error> + Send + Sync>;

    /// A planner's plan for the tests: a pattern, a band at a time, with a
    /// hook that runs before each band and can reach the store.
    struct Pattern {
        me: Arc<OnceLock<Weak<Store>>>,
        hook: Hook,
    }

    impl Fill for Pattern {
        fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
            let store = self.me.get().and_then(|w| w.upgrade()).expect("the store");
            (self.hook)(&store, y0 / BAND_H)?;
            for y in y0..y1 {
                let r = &mut rows[(y - y0) as usize * stride..];
                for x in 0..W {
                    r[x as usize * 3..x as usize * 3 + 3].copy_from_slice(&pixel(y, x));
                }
            }
            Ok(())
        }
    }

    fn folder() -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("dfv-follow-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn request(key: &str, overlap: bool, box_: Option<[f64; 4]>) -> Request {
        Request {
            box_,
            ppi: Some(300.0),
            threads: 4,
            overlap,
            ..Request::new(formats::save(key).unwrap())
        }
    }

    /// Load the pattern (one worker: bands in order) and export it to `out`
    /// while it loads.
    fn save(req: &Request, out: &Path, cancel: &AtomicI32, hook: Hook) -> Result<Saved, Refusal> {
        save_of(H, req, out, cancel, hook)
    }

    fn save_of(height: u32, req: &Request, out: &Path, cancel: &AtomicI32, hook: Hook) -> Result<Saved, Refusal> {
        let store = opened(height, hook);
        let frame = Arc::new(Frame::new(W, height).unwrap());
        let loading = store.clone().start(frame.clone());
        let saved = export(&store, &frame, req, out, cancel);
        loading.join().unwrap();
        saved
    }

    fn opened(height: u32, hook: Hook) -> Arc<Store> {
        let me = Arc::new(OnceLock::new());
        let header = Header {
            width: W,
            height,
            band_h: BAND_H,
            how: "pattern".into(),
            ..Header::new(Path::new("pattern.png"), Kind::Png)
        };
        let plan = Plan::Bands { fill: Box::new(Pattern { me: me.clone(), hook }), scratch: 0 };
        let store = Arc::new(Store::with_plan(header, plan, Budget { ram: 64 << 30, workers: 1 }).unwrap());
        me.set(Arc::downgrade(&store)).unwrap();
        store
    }

    fn slow(ms: u64) -> Hook {
        Box::new(move |_, _| {
            std::thread::sleep(Duration::from_millis(ms));
            Ok(())
        })
    }

    fn leftovers(d: &Path) -> Vec<String> {
        std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn the_same_bytes_with_and_without_following() {
        let d = folder();
        let never = AtomicI32::new(0);
        for key in ["jpeg", "tiff", "jxl", "webp", "avif"] {
            for box_ in [None, Some([2001.5, 1100.0, 2999.0, 1500.0])] {
                let (a, b) = (d.join(format!("{key}-a")), d.join(format!("{key}-b")));
                let followed = save(&request(key, true, box_), &a, &never, slow(3)).map_err(|e| format!("{e:?}")).unwrap();
                assert!(followed.phases.followed && !followed.phases.redone, "{key} {box_:?}");
                let waited = save(&request(key, false, box_), &b, &never, slow(0)).unwrap();
                assert!(!waited.phases.followed);
                assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap(), "{key} {box_:?}");
                assert_eq!((followed.width, followed.height), (waited.width, waited.height));
                if key == "jpeg" {
                    // (Counting began before the last band was in.)
                    assert!(followed.phases.count_start.is_some() && followed.phases.count_ms.is_some());
                }
            }
        }
        let mut left = leftovers(&d);
        left.sort();
        assert!(left.iter().all(|n| !n.ends_with(".part")), "{left:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A picture made smaller follows its load too, for every format.
    #[test]
    fn a_smaller_picture_has_the_same_bytes_with_and_without_following() {
        let (d, never) = (folder(), AtomicI32::new(0));
        let sizes = [(None, (W / 2, H / 2)), (Some([2001.5, 1100.0, 2999.0, 1500.0]), (1411, 333)), (None, (W, 77)), (None, (61, 40))];
        for key in ["jpeg", "tiff", "jxl", "webp", "avif", "png", "bmp", "pdf"] {
            for (box_, size) in sizes {
                for linear in [false, true] {
                    if (linear || size.1 < 100) && !matches!(key, "png" | "jpeg") {
                        continue;
                    }
                    let asked = |overlap| Request { out_size: Some(size), linear, ..request(key, overlap, box_) };
                    let (a, b) = (d.join(format!("{key}-a")), d.join(format!("{key}-b")));
                    let followed = save(&asked(true), &a, &never, slow(2)).map_err(|e| format!("{e:?}")).unwrap();
                    assert!(followed.phases.followed && !followed.phases.redone, "{key} {size:?}");
                    let waited = save(&asked(false), &b, &never, slow(0)).unwrap();
                    assert!(!waited.phases.followed);
                    assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap(), "{key} {size:?} {linear}");
                    assert_eq!((followed.width, followed.height, followed.resampler), (size.0, size.1, waited.resampler));
                }
            }
        }
        // Made larger, on one thread, or a small picture: as before.
        let larger = Request { out_size: Some((W + 1, H)), ..request("bmp", true, None) };
        assert!(!save(&larger, &d.join("c"), &never, slow(0)).unwrap().phases.followed);
        let alone = Request { out_size: Some((W / 2, H / 2)), threads: 1, ..request("bmp", true, None) };
        assert!(!save(&alone, &d.join("c"), &never, slow(0)).unwrap().phases.followed);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Its load that begins anew, fails, or is cancelled; and a writer that fails while it goes on.
    #[test]
    fn a_smaller_picture_ends_as_its_load_does() {
        let (d, never) = (folder(), AtomicI32::new(0));
        for key in ["jpeg", "jxl", "png"] {
            let small = Request { out_size: Some((W / 2, H / 2)), ..request(key, true, None) };
            let again: Hook = Box::new(|store, b| {
                std::thread::sleep(Duration::from_millis(3));
                if b == 20 && store.status().resets() == 0 {
                    std::thread::sleep(Duration::from_millis(50));
                    store.status().reset_bands();
                    (0..20).for_each(|k| store.status().mark_band(k));
                }
                Ok(())
            });
            let (a, b) = (d.join("a"), d.join("b"));
            let saved = save(&small, &a, &never, again).map_err(|e| format!("{e:?}")).unwrap();
            assert!(saved.phases.redone && !saved.phases.followed, "{key}");
            save(&Request { overlap: false, ..small.clone() }, &b, &never, slow(0)).unwrap();
            assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap(), "{key}");
            std::fs::remove_file(&a).unwrap();
            std::fs::remove_file(&b).unwrap();

            let fail: Hook = Box::new(|_, b| if b == 11 { Err(Error::damaged("band 11 is damaged")) } else { Ok(()) });
            assert!(matches!(save(&small, &a, &never, fail), Err(Refusal::Load(e)) if e.reason == "band 11 is damaged"), "{key}");
            let cancel = Arc::new(AtomicI32::new(0));
            let flag = cancel.clone();
            let stop: Hook = Box::new(move |_, b| {
                std::thread::sleep(Duration::from_millis(3));
                if b == 9 {
                    flag.store(1, Ordering::Release);
                }
                Ok(())
            });
            assert!(matches!(save(&small, &a, &cancel, stop), Err(Refusal::Cancelled)), "{key}");
            assert_eq!(leftovers(&d), Vec::<String>::new(), "{key}");
        }
        // The writer stops first: nobody makes the rest, and the load is waited for.
        let store = opened(H, slow(1));
        let frame = Arc::new(Frame::new(W, H).unwrap());
        let loading = store.clone().start(frame.clone());
        let rows = Follower::new(&store, &frame, (0, 0, W, H), &never, Stage::NONE, true);
        let call = resized_plan(W, H, W / 2, H / 2, false).resize.unwrap();
        let (written, _) = Smaller::new(&call).unwrap().made_for(&rows, 2, |made| {
            while !made.ready(0, 40) {
                made.wait()?;
            }
            Err(Stop::Again)
        });
        assert!(matches!(written, Err(Stop::Again)));
        loading.join().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rows_drawn_again_after_they_were_read_are_written_again() {
        let d = folder();
        let never = AtomicI32::new(0);
        for key in ["jpeg", "tiff", "jxl", "webp", "avif"] {
            // At band 8 the road "gives up" and starts again: every band
            // done before is done once more (the same rows, here). For
            // libjxl at band 24: it has its first 2056 rows then.
            let at = if key == "jxl" { 24 } else { 8 };
            let again: Hook = Box::new(move |store, b| {
                std::thread::sleep(Duration::from_millis(3));
                if b == at && store.status().resets() == 0 {
                    std::thread::sleep(Duration::from_millis(150)); // (strips above are taken)
                    store.status().reset_bands();
                    for k in 0..at {
                        store.status().mark_band(k as usize);
                    }
                }
                Ok(())
            });
            let (a, b) = (d.join(format!("{key}-a")), d.join(format!("{key}-b")));
            let saved = save(&request(key, true, None), &a, &never, again).map_err(|e| format!("{e:?}")).unwrap();
            assert!(saved.phases.redone && !saved.phases.followed, "{key}");
            save(&request(key, false, None), &b, &never, slow(0)).unwrap();
            assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap(), "{key}");
            let left = std::fs::read_dir(&d).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "part"));
            assert_eq!(left.count(), 0, "{key}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A JPEG of so many strips that every 8th is counted: what the threads do with those
    /// between them while they wait for the last (`jpeg::AHEAD`) changes no byte, nor does
    /// a load that begins anew meanwhile.
    #[test]
    fn a_large_jpeg_is_the_same_on_any_number_of_threads() {
        const HIGH: u32 = 47 * BAND_H;
        assert_eq!(super::super::jpeg::strip_layout(W, HIGH, 2, 2).every, 8);
        let (d, never) = (folder(), AtomicI32::new(0));
        let (a, b) = (d.join("a.jpg"), d.join("b.jpg"));
        save_of(HIGH, &request("jpeg", false, None), &b, &never, slow(0)).unwrap();
        for threads in [1, 2, 3, 6, 7] {
            let followed = save_of(HIGH, &Request { threads, ..request("jpeg", true, None) }, &a, &never, slow(3)).unwrap();
            assert!(followed.phases.followed && !followed.phases.redone);
            assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap(), "{threads} threads");
        }
        let anew = std::sync::atomic::AtomicBool::new(false);
        let again: Hook = Box::new(move |store, at| {
            std::thread::sleep(Duration::from_millis(3));
            if at == 30 && !anew.swap(true, Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(150)); // (strips above are taken)
                store.status().reset_bands();
                (0..at).for_each(|k| store.status().mark_band(k as usize));
            }
            Ok(())
        });
        assert!(save_of(HIGH, &request("jpeg", true, None), &a, &never, again).unwrap().phases.redone);
        assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_loads_end_is_the_answer() {
        let d = folder();
        for key in ["jpeg", "tiff", "jxl", "webp", "avif"] {
            let out = d.join(format!("{key}.out"));
            // A load error: "Couldn't read", the part removed.
            let never = AtomicI32::new(0);
            let fail: Hook = Box::new(|_, b| {
                std::thread::sleep(Duration::from_millis(3));
                if b == 11 {
                    return Err(Error::damaged("band 11 is damaged"));
                }
                Ok(())
            });
            match save(&request(key, true, None), &out, &never, fail) {
                Err(Refusal::Load(e)) => assert_eq!((e.kind, e.reason.as_str()), (ErrorKind::Damaged, "band 11 is damaged")),
                other => panic!("{key}: {other:?}"),
            }
            assert_eq!(leftovers(&d), Vec::<String>::new(), "{key}");
            // A road that starts again and never finishes: not loaded.
            let lost: Hook = Box::new(|store, b| {
                if b == 6 {
                    std::thread::sleep(Duration::from_millis(100));
                    store.status().reset_bands();
                }
                Ok(())
            });
            match save(&request(key, true, None), &out, &never, lost) {
                Err(Refusal::Words(e)) => assert_eq!(e.reason, NOT_LOADED),
                other => panic!("{key}: {other:?}"),
            }
            assert_eq!(leftovers(&d), Vec::<String>::new(), "{key}");
            // A cancel while it follows.
            let cancel = Arc::new(AtomicI32::new(0));
            let flag = cancel.clone();
            let stop: Hook = Box::new(move |_, b| {
                std::thread::sleep(Duration::from_millis(3));
                if b == 9 {
                    flag.store(1, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(100));
                }
                Ok(())
            });
            assert!(matches!(save(&request(key, true, None), &out, &cancel, stop), Err(Refusal::Cancelled)), "{key}");
            assert_eq!(leftovers(&d), Vec::<String>::new(), "{key}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A decoder that takes its time and gives all rows at the end.
    struct AtOnce(Arc<Mutex<Option<usize>>>, Arc<Mutex<Vec<f64>>>);

    impl Whole for AtOnce {
        fn decode(&self, out: &mut [u8], _: &AtomicI32, _: usize) -> Result<Option<String>, Error> {
            std::thread::sleep(Duration::from_millis(400));
            out.iter_mut().enumerate().for_each(|(i, v)| *v = (i / 7 % 251) as u8);
            *self.0.lock().unwrap() = Some(self.1.lock().unwrap().len());
            Ok(None)
        }
    }

    #[test]
    fn the_bar_goes_on_while_a_decoder_says_nothing() {
        let d = folder();
        let never = AtomicI32::new(0);
        for key in ["jpeg", "tiff", "jxl", "webp", "avif"] {
            // (On a busy PC the threads may wait for their turn: the best of a few tries.)
            let mut said = String::new();
            let even = (0..4).any(|_| {
                let (seen, loaded) = (Arc::new(Mutex::new(Vec::new())), Arc::default());
                let header = Header { width: W, height: H, band_h: BAND_H, ..Header::new(Path::new("slow.jpg"), Kind::Jpeg) };
                let plan = Plan::Whole { decode: Box::new(AtOnce(Arc::clone(&loaded), Arc::clone(&seen))), scratch: 0 };
                let store = Arc::new(Store::with_plan(header, plan, Budget { ram: 64 << 30, workers: 1 }).unwrap());
                let frame = Arc::new(Frame::new(W, H).unwrap());
                let loading = store.clone().start(frame.clone());
                let s = Arc::clone(&seen);
                let progress = Some(Arc::new(Progress::telling(move |x| s.lock().unwrap().push(x))));
                let saved = export(&store, &frame, &Request { progress, ..request(key, true, None) }, &d.join(key), &never).unwrap();
                loading.join().unwrap();
                assert!(saved.phases.followed, "{key}");
                let seen = [vec![0.0], seen.lock().unwrap().clone()].concat();
                let before = loaded.lock().unwrap().unwrap();
                let most = seen.windows(2).map(|w| w[1] - w[0]).fold(0.0, f64::max);
                said = format!("{key}: {before} steps to {:.3} while it loads, the largest of all {most:.3}", seen[before]);
                before > 8 && seen[before] > 0.03 && most <= 0.05
            });
            assert!(even, "{said}");
            println!("{said}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rows_that_never_come_are_an_error_not_a_wait() {
        // A picture said to be lower than it is: its last rows are no band's.
        let store = opened(H, slow(0));
        store.load(&Frame::new(W, H).unwrap()).unwrap();
        let frame = Frame::new(W, H + BAND_H).unwrap();
        let never = AtomicI32::new(0);
        assert!(Follower::new(&store, &frame, (0, 0, W, H), &never, Stage::NONE, true).wait().is_ok());
        let rows = Follower::new(&store, &frame, (0, 0, W, H + BAND_H), &never, Stage::NONE, true);
        assert!(rows.ready(0, H) && !rows.ready(H, H + BAND_H));
        assert!(matches!(rows.wait(), Err(Stop::Words(e)) if e.kind == ErrorKind::Internal));
    }

    #[test]
    fn a_refusal_comes_after_the_load() {
        // A folder in the way of the target: found while the load runs, said
        // after it; a load error comes first.
        let d = folder();
        let out = d.join("taken");
        std::fs::create_dir(&out).unwrap();
        let never = AtomicI32::new(0);
        match save(&request("jpeg", true, None), &out, &never, slow(1)) {
            Err(Refusal::Words(e)) => assert!(e.reason.contains("is a folder, not a file"), "{}", e.reason),
            other => panic!("{other:?}"),
        }
        let fail: Hook = Box::new(|_, b| if b == 3 { Err(Error::damaged("band 3 is damaged")) } else { Ok(()) });
        assert!(matches!(save(&request("jpeg", true, None), &out, &never, fail), Err(Refusal::Load(_))));
        let _ = std::fs::remove_dir_all(&d);
    }
}
