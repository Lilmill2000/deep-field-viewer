//! A PDF that is open: parsed once, and kept while its pages are looked at. Its
//! pages are drawn on threads of its own, which keep the fonts and letters they
//! have read for the next page. Whoever waits for one is never held up by it:
//! hayro is asked to stop, and if it is slow to, it ends by itself.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use hayro::hayro_syntax::dfv::{limited, Ended, Limits};
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use hayro::RenderCache;

use super::no_memory;
use crate::budget::Budget;
use crate::error::Error;
use crate::first_look::{open_failed, read_failed, Stamp};
use crate::mapped::Mapped;
use crate::messages;
use crate::room::Room;
use crate::work::{panic_error, stopped};

/// A file up to this big is read, not mapped: it can be written and deleted while
/// a page of it is on the screen.
const READ: u64 = 32 << 20;
/// Whoever waits looks this often whether it is to stop.
const LOOK: Duration = Duration::from_millis(4);
/// The longest a file is worked on before its first page.
const OPENS_IN: Duration = Duration::from_secs(20);
/// The threads that draw at the same time.
const MOST: usize = 4;
/// Pages that a thread draws before it forgets the letters it has read.
const PAGES: usize = 64;
/// Forms in forms and arrays in arrays, as deep as hayro goes. (Only what is used of
/// it is taken.)
const STACK: usize = 32 << 20;
const NAME: &str = "pdf";

/// An open document.
pub(super) struct Doc {
    data: Arc<Mapped>,
    /// The file is mapped, not read.
    pub mapped: bool,
    pub pages: u32,
    /// The bytes it holds while it is open.
    pub holds: u64,
    opened: Opened,
    /// The threads that wait for work, by the way to each.
    idle: Mutex<Vec<Sender<Job>>>,
    /// Those there are.
    threads: AtomicUsize,
    alive: Arc<Alive>,
}

/// The threads that still hold the file.
#[derive(Default)]
struct Alive {
    threads: Mutex<usize>,
    fewer: Condvar,
}

impl Drop for Doc {
    /// The file can be replaced once this is done: its threads hold it too. (None is
    /// waited for that is still at work, one that was told to stop: whoever goes on to
    /// another picture isn't held up.)
    fn drop(&mut self) {
        const SOON: Duration = Duration::from_secs(1);
        let idle = std::mem::take(&mut *lock(&self.idle));
        let all = idle.len() == *self.threads.get_mut();
        drop(idle);
        if all && self.mapped && std::thread::current().name() != Some(NAME) {
            let threads = lock(&self.alive.threads);
            let _ = self.alive.fewer.wait_timeout_while(threads, SOON, |threads| *threads > 0);
        }
    }
}

#[derive(Clone)]
struct Opened {
    pdf: Arc<Pdf>,
    pages: u32,
    /// The pages can be found by the counts in the page tree.
    by_counts: bool,
}

/// Work for one of the threads.
type Job = Box<dyn for<'a> FnOnce(&'a Pdf, &RenderCache<'a>) + Send>;

/// Gives a thread back to its document once its work is done.
struct Back {
    doc: Weak<Doc>,
    thread: Sender<Job>,
}

impl Drop for Back {
    fn drop(&mut self) {
        if let Some(doc) = self.doc.upgrade() {
            lock(&doc.idle).push(self.thread.clone());
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What holds the work on one page: when it is to stop, and why it did.
#[derive(Clone)]
pub(super) struct Held {
    stop: Arc<AtomicI32>,
    end: Instant,
    ram: u64,
}

impl Held {
    fn new(longest: Duration, ram: u64) -> Held {
        Held { stop: Arc::new(AtomicI32::new(0)), end: Instant::now() + longest, ram }
    }

    /// Runs `work` held to that; None when `enough` said so first.
    pub fn run<T>(&self, enough: impl Fn() -> bool + 'static, work: impl FnOnce() -> T) -> Result<Option<T>, Error> {
        /// What is kept of a page while it is drawn, in bytes: twelve million shapes.
        const KEPT: u64 = 4 << 30;
        /// What a page of text and fonts takes, in many pieces that nobody asks for.
        const LEAST: u64 = 64 << 20;
        if Room::now(LEAST).is_none() {
            return Err(no_memory());
        }
        let enough = std::rc::Rc::new(enough);
        let (held, too) = (self.clone(), enough.clone());
        let asked = std::cell::Cell::new(0u32);
        let stop = move || {
            asked.set(asked.get().wrapping_add(1));
            // (A look at the clock costs more than one at a flag.)
            held.stop.load(Ordering::Relaxed) != 0 || too() || asked.get() % 32 == 0 && Instant::now() > held.end
        };
        let room = |bytes| Room::now(bytes).is_some();
        match limited(Limits { stop: Box::new(stop), room, kept: KEPT.min(self.ram / 4) }, work) {
            Ok(done) => Ok(Some(done)),
            Err(Ended::NoRoom) => Err(no_memory()),
            Err(Ended::TooMuch) => Err(too_much()),
            Err(Ended::Stopped) if self.stop.load(Ordering::Relaxed) != 0 => Err(Error::cancelled()),
            Err(Ended::Stopped) if enough() => Ok(None),
            Err(Ended::Stopped) => Err(too_much()),
        }
    }

    /// Between two steps of the work.
    pub fn check(&self) -> Result<(), Error> {
        self.run(|| false, hayro::hayro_syntax::dfv::check).map(|_| ())
    }
}

/// Tells the work to stop once nobody waits for it any more.
struct Waits(Arc<AtomicI32>);

impl Drop for Waits {
    fn drop(&mut self) {
        self.0.store(1, Ordering::Relaxed);
    }
}

fn too_much() -> Error {
    Error::too_big(messages::PDF_TOO_MUCH).final_()
}

/// A step of the work, or its end.
enum Said<T> {
    Part(T),
    End(Result<(), Error>),
}

/// Where the work puts what it has made.
pub(super) struct Out<T>(SyncSender<Said<T>>);

impl<T> Out<T> {
    pub fn give(&self, part: T) -> Result<(), Error> {
        self.0.send(Said::Part(part)).map_err(|_| Error::cancelled())
    }
}

/// Takes what the work gives until it ends, or `stop` says so.
fn wait<T>(parts: &Receiver<Said<T>>, held: Held, stop: impl Fn() -> bool, mut take: impl FnMut(T)) -> Result<(), Error> {
    /// It was told to stop, and hayro is in the middle of something.
    const GRACE: Duration = Duration::from_secs(2);
    let _waits = Waits(held.stop.clone());
    loop {
        if stop() {
            return Err(Error::cancelled());
        }
        match parts.recv_timeout(LOOK) {
            Ok(Said::Part(part)) => take(part),
            Ok(Said::End(how)) => return how,
            Err(RecvTimeoutError::Timeout) if Instant::now() > held.end + GRACE => return Err(too_much()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(Error::internal("the thread that draws the page ended")),
        }
    }
}

/// `work`, whose panics are errors in words.
fn caught<T>(work: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(work)).unwrap_or_else(|panic| Err(panic_error(panic)))
}

/// The document opened last.
struct Last {
    file: PathBuf,
    stamp: Stamp,
    doc: Weak<Doc>,
    /// Kept for its next page, if it isn't in anybody's way.
    _kept: Option<Arc<Doc>>,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// The document in `file`: the one opened last, if that is it.
pub(super) fn of(file: &Path, budget: Budget) -> Result<Arc<Doc>, Error> {
    let meta = std::fs::metadata(file).map_err(|e| open_failed(&e, file))?;
    let stamp = Stamp::of(&meta);
    if let Some(last) = &*lock(&LAST) {
        if let Some(doc) = last.doc.upgrade().filter(|_| last.file == file && last.stamp == stamp) {
            return Ok(doc);
        }
    }
    let doc = Doc::open(file, meta.len(), budget)?;
    let last = Last { file: file.to_path_buf(), stamp, doc: Arc::downgrade(&doc), _kept: (!doc.mapped).then(|| doc.clone()) };
    // (The one before is let go when the lock is.)
    let _before = lock(&LAST).replace(last);
    Ok(doc)
}

struct Bytes(Arc<Mapped>);

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self.0.bytes()
    }
}

fn read(file: &Path, size: u64, ram: u64) -> Result<Mapped, Error> {
    if size > READ {
        return Mapped::open_kept(file, true).map_or_else(|| Mapped::open(file, ram, "PDF"), Ok);
    }
    let mut data = Vec::new();
    data.try_reserve_exact(size as usize + 1).map_err(|_| no_memory())?;
    let from = std::fs::File::open(file).map_err(|e| open_failed(&e, file))?;
    // (No more than was asked for, though it grows meanwhile.)
    let read = std::io::Read::read_to_end(&mut std::io::Read::take(from, READ), &mut data);
    if let Some(e) = read.err().and_then(|e| read_failed(&e, file)) {
        return Err(e);
    }
    Ok(Mapped::from_vec(data))
}

impl Doc {
    fn open(file: &Path, size: u64, budget: Budget) -> Result<Arc<Doc>, Error> {
        let data = Arc::new(read(file, size, budget.ram)?);
        let held = Held::new(OPENS_IN, budget.ram);
        let (thread, jobs) = channel();
        let (out, said) = sync_channel(1);
        let (bytes, by) = (Arc::new(Bytes(data.clone())), held.clone());
        let alive = Arc::<Alive>::default();
        start(&alive, move || {
            let mut opened = None;
            let how = caught(|| {
                opened = Some(by.run(|| false, || opened_in(bytes))?.ok_or_else(|| Error::internal("not opened"))??);
                Ok(())
            });
            if let Some(opened) = &opened {
                let _ = out.send(Said::Part(opened.clone()));
            }
            let _ = out.send(Said::End(how));
            drop(out);
            if let Some(opened) = opened {
                draw_pages(&opened.pdf, &jobs);
            }
        })?;
        let mut opened: Option<Opened> = None;
        wait(&said, held, stopped, |o| opened = Some(o))?;
        let opened = opened.ok_or_else(|| Error::internal("not opened"))?;
        // (What is read of it is let go with the file; its tables and fonts are small.)
        let holds = if data.is_mapped() { 0 } else { data.len() as u64 };
        let idle = Mutex::new(vec![thread]);
        Ok(Arc::new(Doc { mapped: data.is_mapped(), data, pages: opened.pages, holds, opened, idle, threads: AtomicUsize::new(1), alive }))
    }

    /// The file.
    pub fn bytes(&self) -> &[u8] {
        self.data.bytes()
    }

    /// Runs `work` on a page (counted from 0) on one of the document's threads, and
    /// `take` on this one with what it gives; `Cancelled` as soon as `stop` is set.
    pub fn work<T: Send + 'static>(
        self: &Arc<Doc>,
        page: u32,
        (longest, ram): (Duration, u64),
        stop: &AtomicI32,
        work: impl for<'a> FnOnce(&Page<'a>, &RenderCache<'a>, &Held, &Out<T>) -> Result<(), Error> + Send + 'static,
        take: impl FnMut(T),
    ) -> Result<(), Error> {
        let is_stopped = || stop.load(Ordering::Relaxed) != 0;
        let thread = self.thread(&is_stopped)?;
        let held = Held::new(longest, ram);
        // (Two parts under way: one is drawn while the other is taken.)
        let (out, said) = sync_channel(1);
        let (by, by_counts) = (held.clone(), self.opened.by_counts);
        let back = Back { doc: Arc::downgrade(self), thread: thread.clone() };
        let job: Job = Box::new(move |pdf, cache| {
            let out = Out(out);
            let how = caught(|| {
                let found = by.run(|| false, || pdf.page(page as usize, by_counts))?;
                let page = found.flatten().ok_or_else(|| Error::damaged(messages::DAMAGED_PART))?;
                work(&page, cache, &by, &out)
            });
            // (First: whoever hears of the end may have more work for it.)
            drop(back);
            let _ = out.0.send(Said::End(how));
        });
        thread.send(job).map_err(|_| Error::internal("the thread that draws the page ended"))?;
        wait(&said, held, is_stopped, take)
    }

    /// A thread that has nothing to do: a new one if there may be one more.
    fn thread(&self, is_stopped: &dyn Fn() -> bool) -> Result<Sender<Job>, Error> {
        loop {
            if let Some(thread) = lock(&self.idle).pop() {
                return Ok(thread);
            }
            if self.threads.fetch_add(1, Ordering::Relaxed) < MOST {
                let (thread, jobs) = channel();
                let pdf = self.opened.pdf.clone();
                let started = start(&self.alive, move || draw_pages(&pdf, &jobs));
                if started.is_err() {
                    self.threads.fetch_sub(1, Ordering::Relaxed);
                }
                return started.map(|()| thread);
            }
            self.threads.fetch_sub(1, Ordering::Relaxed);
            if is_stopped() {
                return Err(Error::cancelled());
            }
            std::thread::sleep(LOOK);
        }
    }
}

fn start(alive: &Arc<Alive>, work: impl FnOnce() + Send + 'static) -> Result<(), Error> {
    let thread = std::thread::Builder::new().name(NAME.into()).stack_size(STACK);
    *lock(&alive.threads) += 1;
    let ended = |alive: &Alive| {
        *lock(&alive.threads) -= 1;
        alive.fewer.notify_all();
    };
    let own = alive.clone();
    let started = thread.spawn(move || {
        work(); // (With it goes what it holds of the file.)
        ended(&own);
    });
    started.map(drop).map_err(|_| {
        ended(alive);
        no_memory()
    })
}

/// What a document's thread does, until the document is closed.
fn draw_pages(pdf: &Pdf, jobs: &Receiver<Job>) {
    loop {
        let cache = RenderCache::new();
        for _ in 0..PAGES {
            let Ok(job) = jobs.recv() else { return };
            job(pdf, &cache);
        }
    }
}

fn opened_in(data: Arc<Bytes>) -> Result<Opened, Error> {
    let pdf = Pdf::new(data).map_err(|e| match e {
        LoadPdfError::Decryption(DecryptionError::PasswordProtected) => Error::unreadable(messages::PDF_LOCKED, [""; 0]).final_(),
        LoadPdfError::Decryption(e) => Error::unreadable(messages::PDF_SEALED, [e.to_string()]).final_(),
        LoadPdfError::Invalid => nothing_in_it(),
    })?;
    // The number of pages the file says it has is believed if there is a page of that
    // number and none after it; else they are all looked at.
    let there = |n: usize| pdf.page(n, true).is_some();
    let said = pdf.page_count().filter(|n| *n > 0 && there(n - 1) && !there(*n));
    let pages = said.or_else(|| pdf.pages().map(|p| p.len())).filter(|n| *n > 0).ok_or_else(nothing_in_it)?;
    Ok(Opened { pdf: Arc::new(pdf), pages: u32::try_from(pages).unwrap_or(u32::MAX), by_counts: said.is_some() })
}

/// Nothing in the file looks like a page.
fn nothing_in_it() -> Error {
    Error::unreadable(messages::unreadable_kind(Some("PDF")), ["hayro: there is no page in it"]).final_()
}
