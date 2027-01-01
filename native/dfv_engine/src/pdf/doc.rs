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

use hayro::hayro_interpret::font;
use hayro::hayro_syntax::dfv::{limited, Ended, Limits};
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{DecryptionError, LoadPdfError, Pdf};
use hayro::{Plain, RenderCache};

use super::no_memory;
use super::page::Found;
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::first_look::{open_failed, read_failed, Stamp};
use crate::mapped::{lost_error, Mapped};
use crate::messages;
use crate::room::Room;
use crate::sys::spare::{Unasked, Waits as WaitsForMemory, WAITS_STACK};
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
const STACK: usize = WAITS_STACK;
const NAME: &str = "pdf";
/// What is kept of a page while it is drawn, in bytes: twelve million shapes.
const KEPT: u64 = 4 << 30;

/// An open document.
pub(super) struct Doc {
    data: Arc<Mapped>,
    /// The file is mapped, not read.
    pub mapped: bool,
    pub pages: u32,
    /// The bytes of the file it holds while it is open.
    holds: u64,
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
pub(super) struct Opened {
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
        let enough = std::rc::Rc::new(enough);
        let too = enough.clone();
        match self.held(move || too(), work) {
            Ok(done) => Ok(Some(done)),
            Err(Ended::Stopped) if self.stop.load(Ordering::Relaxed) == 0 && enough() => Ok(None),
            Err(ended) => Err(self.in_words(ended)),
        }
    }

    /// Why the work ended.
    pub fn in_words(&self, ended: Ended) -> Error {
        match ended {
            Ended::NoRoom => no_memory(),
            // (By what there is, or by what any page may.)
            Ended::Full if self.ram / 4 < KEPT => no_memory(),
            Ended::Stopped if self.stop.load(Ordering::Relaxed) != 0 => Error::cancelled(),
            Ended::Full | Ended::TooMuch | Ended::Stopped => too_much(),
        }
    }

    /// Runs `work` held to that.
    pub fn held<T>(&self, enough: impl Fn() -> bool + 'static, work: impl FnOnce() -> T) -> Result<T, Ended> {
        /// What a page of text and fonts takes, in many pieces that nobody asks for.
        const LEAST: u64 = 64 << 20;
        if !has_room(LEAST) {
            return Err(Ended::NoRoom);
        }
        let held = self.clone();
        let asked = std::cell::Cell::new(0u32);
        let stop = move || {
            asked.set(asked.get().wrapping_add(1));
            // (A look at the clock costs more than one at a flag.)
            held.stop.load(Ordering::Relaxed) != 0 || enough() || asked.get() % 32 == 0 && Instant::now() > held.end
        };
        let asks = crate::sys::spare::may_be_refused;
        limited(Limits { stop: Box::new(stop), room: has_room, asks, kept: KEPT.min(self.ram / 4) }, work)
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

/// What the work makes. (One kind for all of it: 10 KB of program for each other one.)
pub(super) enum Part {
    Opened(Opened),
    /// What a page is.
    Found(Found),
    /// The pixels of a photo, and the numbers of each.
    Samples(Vec<u8>, usize),
    /// What was put down of a page from the first row on has these letters and rectangles on
    /// what else there is; that is nothing until the second.
    Plain(u32, u32, Arc<Plain>),
    /// What else there is from a column and a row on, so many pixels wide, RGBA on white;
    /// and nothing more after that until this row.
    Rows([u32; 3], Vec<u8>, u32),
}

/// A step of the work, or its end.
enum Said {
    Part(Part),
    End(Result<(), Error>),
}

/// Where the work puts what it has made.
pub(super) struct Out(SyncSender<Said>);

/// Work on a page.
pub(super) type Work = Box<dyn for<'a> FnOnce(&Page<'a>, &RenderCache<'a>, &Held, &Out) -> Result<(), Error> + Send>;

impl Out {
    pub fn give(&self, part: Part) -> Result<(), Error> {
        self.0.send(Said::Part(part)).map_err(|_| Error::cancelled())
    }
}

/// Takes what the work gives until it ends, or `stop` says so.
#[inline(never)]
fn wait(parts: &Receiver<Said>, held: Held, stop: &dyn Fn() -> bool, take: &mut dyn FnMut(Part)) -> Result<(), Error> {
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
    /// `Stamp::settled` when it was opened: else another file may have the same.
    settled: bool,
    doc: Weak<Doc>,
    /// Kept for its next page, if it isn't in anybody's way.
    _kept: Option<Arc<Doc>>,
}

static LAST: Mutex<Option<Last>> = Mutex::new(None);

/// The document in `file`: the one opened last, if that is it.
pub(super) fn of(file: &Path, budget: Budget) -> Result<Arc<Doc>, Error> {
    let meta = std::fs::metadata(file).map_err(|e| open_failed(&e, file))?;
    let stamp = Stamp::of(&meta);
    let settled = stamp.settled();
    if let Some(last) = lock(&LAST).as_ref().filter(|last| last.settled) {
        // (One whose drive went away is opened anew: it may be back.)
        if let Some(doc) = last.doc.upgrade().filter(|doc| last.file == file && last.stamp == stamp && !doc.lost()) {
            return Ok(doc);
        }
    }
    let doc = Doc::open(file, meta.len(), budget)?;
    let last = Last { file: file.to_path_buf(), stamp, settled, doc: Arc::downgrade(&doc), _kept: (settled && !doc.mapped).then(|| doc.clone()) };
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

/// The most bytes that there is room for at once (tests.rs).
#[cfg(test)]
pub(super) static ROOM: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// Whether so much memory is to be had now; else the fonts kept for the next document go.
fn has_room(bytes: u64) -> bool {
    #[cfg(test)]
    if bytes > ROOM.load(Ordering::Relaxed).max(64 << 20) {
        return false;
    }
    Room::now(bytes).is_some() || {
        font::let_go();
        Room::now(bytes).is_some()
    }
}

impl Doc {
    /// The bytes it holds while it is open, with the fonts that are kept for the next one.
    pub fn holds(&self) -> u64 {
        self.holds + font::kept()
    }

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
                let _ = out.send(Said::Part(Part::Opened(opened.clone())));
            }
            let _ = out.send(Said::End(how));
            drop(out);
            if let Some(opened) = opened {
                draw_pages(&opened.pdf, &jobs);
            }
        })?;
        let mut opened: Option<Opened> = None;
        let _unasked = Unasked::begin();
        wait(&said, held, &stopped, &mut |part| match part {
            Part::Opened(o) => opened = Some(o),
            _ => {}
        })?;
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

    /// Whether pages of the file could not be read (`sys::broken`).
    fn lost(&self) -> bool {
        self.mapped && crate::sys::broken(self.bytes().as_ptr())
    }

    /// Runs `work` on a page (counted from 0) on one of the document's threads, and on this
    /// one `meanwhile` and then `take` with what it gives; `Cancelled` as soon as `stop` is set.
    pub fn work(
        self: &Arc<Doc>,
        page: u32,
        (longest, ram): (Duration, u64),
        stop: &AtomicI32,
        work: Work,
        meanwhile: &dyn Fn(),
        take: &mut dyn FnMut(Part),
    ) -> Result<(), Error> {
        let is_stopped = || stop.load(Ordering::Relaxed) != 0;
        let thread = self.thread(longest, &is_stopped)?;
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
        // (Whoever waits has it, not the thread: one that never comes back holds nobody up.)
        let _unasked = Unasked::begin();
        thread.send(job).map_err(|_| Error::internal("the thread that draws the page ended"))?;
        meanwhile();
        // (The document outlives the open that mapped it, whose `Reading` alone knows of the
        // view: whoever draws a page of it, a save or a zoom, is told here.)
        match wait(&said, held, &is_stopped, take) {
            Err(e) if e.kind == ErrorKind::Cancelled => Err(e),
            _ if self.lost() => Err(lost_error()),
            done => done,
        }
    }

    /// A thread that has nothing to do: a new one if there may be one more. Each comes back
    /// from a page within `longest`, or waits for memory that never comes.
    fn thread(&self, longest: Duration, is_stopped: &dyn Fn() -> bool) -> Result<Sender<Job>, Error> {
        let end = Instant::now() + longest;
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
            if Instant::now() > end {
                return Err(no_memory());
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
    let started = dfv_core::api::room_for_a_thread().and_then(|()| thread.spawn(move || {
        let _waits = WaitsForMemory::begin();
        work(); // (With it goes what it holds of the file.)
        ended(&own);
    }));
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::export::{self, formats, Refusal, Request};
    use crate::how::How;
    use crate::pdf::tests::ALONE;
    use crate::store::Store;

    const BUDGET: Budget = Budget { ram: 8 << 30, workers: 2 };

    /// Two pages: a red corner, and a green picture whose bytes are the file's last, behind
    /// more of nothing than is read into memory.
    fn long_pdf() -> Vec<u8> {
        const MEDIA: &str = "/Type /Page /Parent 2 0 R /MediaBox [0 0 200 200]";
        let (side, nothing) = (200usize, READ as usize + (2 << 20));
        let stream = |head: &str, data: &[u8]| [format!("<< {head} /Length {} >>\nstream\n", data.len()).as_bytes(), data, b"\nendstream"].concat();
        let picture = format!("/Type /XObject /Subtype /Image /Width {side} /Height {side} /BitsPerComponent 8 /ColorSpace /DeviceRGB");
        let objects = [
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_vec(),
            format!("<< {MEDIA} /Contents 4 0 R >>").into_bytes(),
            stream("", b"1 0 0 rg 0 0 50 50 re f"),
            format!("<< {MEDIA} /Contents 6 0 R /Resources << /XObject << /I 8 0 R >> >> >>").into_bytes(),
            stream("", b"1 0 0 rg 0 0 50 50 re f q 100 0 0 100 80 80 cm /I Do Q"),
            stream("", &vec![b' '; nothing]),
            stream(&picture, &[0, 200, 0].repeat(side * side)),
        ];
        let mut file = b"%PDF-1.4\n".to_vec();
        let mut places = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            places.push(file.len());
            file.extend([format!("{} 0 obj\n", i + 1).as_bytes(), object, b"\nendobj\n"].concat());
        }
        let table = file.len();
        file.extend(format!("xref\n0 {}\n0000000000 65535 f \n", places.len() + 1).bytes());
        file.extend(places.iter().flat_map(|at| format!("{at:010} 00000 n \n").into_bytes()));
        file.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF\n", places.len() + 1).bytes());
        file
    }

    /// The file was written to so many seconds ago.
    fn written(file: &Path, ago: u64) {
        let then = std::time::SystemTime::now() - Duration::from_secs(ago);
        std::fs::File::options().write(true).open(file).unwrap().set_modified(then).unwrap();
    }

    /// The next page is of the document that is open. But a file that has only just been
    /// written may be written again and have the same length and time: it is opened anew.
    #[test]
    fn a_file_written_again_at_once() {
        // Only one document is known as the last: no other test may open one meanwhile.
        let _one = ALONE.write().unwrap_or_else(|p| p.into_inner());
        let file = std::env::temp_dir().join(format!("dfv_pdf_again_{}.pdf", std::process::id()));
        let pdf = |colour: &str| {
            let page = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 20 20] /Contents 4 0 R >>\nendobj\n4 0 obj\n<< /Length 25 >>\nstream\n{colour} rg 0 0 20 20 re f \nendstream");
            format!("%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n3 0 obj\n{page}\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n")
        };
        let has = |doc: &Doc, colour: &str| doc.bytes().windows(colour.len()).any(|w| w == colour.as_bytes());
        std::fs::write(&file, pdf("1 0 0")).unwrap();
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        let first = of(&file, BUDGET).unwrap();
        std::fs::write(&file, pdf("0 1 0")).unwrap();
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        let second = of(&file, BUDGET).unwrap();
        assert!(has(&first, "1 0 0 rg") && has(&second, "0 1 0 rg"));
        written(&file, 60);
        let third = of(&file, BUDGET).unwrap();
        assert!(!Arc::ptr_eq(&second, &third));
        assert!(Arc::ptr_eq(&third, &of(&file, BUDGET).unwrap()));
        drop((first, second, third));
        std::fs::remove_file(&file).unwrap();
    }

    /// A PDF that is mapped goes away while its first page is held: whoever draws of it
    /// after that hears so, though another open mapped it (a page shown, saved, or zoomed into).
    #[test]
    fn a_page_of_a_document_that_went_away() {
        // Only one document is known as the last: no other test may open one meanwhile.
        let _one = ALONE.write().unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!("dfv_pdf_lost_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, out) = (dir.join("a.pdf"), dir.join("a.png"));
        std::fs::write(&file, long_pdf()).unwrap();
        written(&file, 3600);
        let page = |page| How { page, ..How::default() };
        let never = AtomicI32::new(0);
        let went = |e: &Error| e.kind == ErrorKind::Os && e.reason == messages::DRIVE_WENT;
        let shown = |store: &Store| -> Result<Vec<u8>, Error> {
            let frame = store.frame()?;
            store.load(&frame)?;
            // SAFETY: the load has ended; nothing writes it any more.
            Ok(unsafe { frame.rows_at(0, frame.height()) }.to_vec())
        };
        let green = |rgb: &[u8]| rgb.chunks_exact(3).filter(|p| p[1] > 150 && p[0] < 50).count();
        // The end of what the document is mapped from can't be read any more.
        let lose = || {
            let doc = of(&file, BUDGET).unwrap();
            assert!(doc.mapped && !doc.lost());
            let from = (doc.bytes().len() - 140_000).next_multiple_of(crate::sys::page());
            crate::sys::views::lose(doc.bytes()[from..].as_ptr(), doc.bytes().len() - from);
            doc
        };
        for held in [true, false] {
            let first = held.then(|| Store::open_how(&file, BUDGET, page(0)).unwrap());
            let sound = shown(&Store::open_how(&file, BUDGET, page(1)).unwrap()).unwrap();
            assert!(green(&sound) > 1000);

            let second = Store::open_how(&file, BUDGET, page(1)).unwrap();
            let doc = lose();
            assert!(shown(&second).is_err_and(|e| went(&e)), "shown, held: {held}");
            assert!(doc.lost());
            drop((second, doc));
            // Opened anew the file is there again.
            assert!(shown(&Store::open_how(&file, BUDGET, page(1)).unwrap()).unwrap() == sound);

            let saved = Arc::new(Store::open_to_save(&file, BUDGET, page(1)).unwrap());
            let doc = lose();
            let req = Request { threads: 2, ..Request::new(formats::save("png").unwrap()) };
            match export::save(&saved, &req, &out, &never) {
                Err(Refusal::Load(e)) => assert!(went(&e), "{e:?}"),
                other => panic!("held: {held}: {:?}", other.map(|s| s.bytes)),
            }
            assert!(!out.exists());
            drop((saved, doc));

            // Zoomed into.
            let store = Store::open_shown(&file, BUDGET, page(1), Arc::new(|| (200.0, 200.0))).unwrap();
            let by = store.header().sizeless.as_ref().unwrap().by.clone();
            let part = |scale: f64| {
                let [x, y] = [store.header().width, store.header().height].map(|side| (side as f64 * scale) as u32 / 2);
                by.draw(scale, [x - 50, y - 50, x + 50, y + 50], BUDGET, &never)
            };
            assert!(green(&part(2.0).unwrap()) > 1000);
            let doc = lose();
            // (A picture that hayro has unpacked already may be sound still.)
            match part(3.0) {
                Err(e) => assert!(went(&e), "{e:?}"),
                Ok(rgb) => assert!(green(&rgb) > 1000 && !doc.lost()),
            }
            drop((by, store, doc, first));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
