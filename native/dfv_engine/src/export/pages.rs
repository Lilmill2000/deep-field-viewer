//! A file of many pages written: TIFF and PDF, of the pages of one file or of
//! many (item F15).
//!
//! Each page is a save like any other (`save`), whose request says in what it goes
//! (`Request::into`): its writer then writes it behind the pages that are there
//! (`Book`) and not into a file of its own. So a page has all that a picture saved
//! by itself has: its size and turn, its colours, bits and transparency, its own
//! EXIF, XMP and IPTC in a TIFF. As many are made at a time as there are threads, and
//! put in the file in their order (`Hands`); one that takes much memory is made alone.
//!
//! A TIFF of over 4 GB is a BigTIFF, which not every program reads. Only the
//! packed pages count for that, so it is begun as an ordinary one; when it gets too
//! long, or it shows early that it will, it is begun again.

use std::fmt;
use std::fs::File;
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::Scope;
use std::time::{Duration, Instant};

use super::extra::pdf::{self, Document};
use super::extra::quant::lock;
use super::extra::{io_refusal, Page};
use super::follow::Source;
use super::formats::TIFF_CLASSIC_MAX;
use super::jpeg::Stop;
use super::progress::{Progress, Stage, Told};
use super::tiff::{self, Follows};
use super::{cancelled, is_memory, not_the_rest, or_no_memory, target, Lost, NotYet, Refusal, Request, Saved};
use crate::budget::Budget;
use crate::error::Error;
use crate::how::How;
use crate::meta::Meta;
use crate::paths::long_path;
use crate::room::{Buffered, Written};
use crate::sniff::Kind;
use crate::store::{Header, Store};
use crate::work::{panic_error, stopping};

/// Where each page of the file `path` lies (`How::at`), if it is a TIFF; else none.
/// And whether it is damaged behind them: there may be others (`Lost::Pages`).
pub fn places(path: &Path) -> (Vec<u64>, bool) {
    crate::tiff::pages::places(path).unwrap_or_default()
}

/// Pages of one file.
#[derive(Clone, Debug)]
pub struct Pages {
    pub path: PathBuf,
    pub how: How,
    /// Only the page that `how` names, not all of them.
    pub one: bool,
}

/// The pages of many files, one file after the other. (Told in that order, by any
/// thread.)
pub struct List<'a> {
    pub files: &'a [Pages],
    /// What the pages are opened with.
    pub budget: Budget,
    /// Told each page that is written, of which file; with the last one, if that file is
    /// damaged behind it.
    pub written: &'a (dyn Fn(usize, &Store, Option<Lost>) + Sync),
    /// Told of which file the page is that nothing comes of all for, and whether it
    /// could be opened.
    pub refused: &'a (dyn Fn(usize, bool) + Sync),
}

/// `anim::export_many`'s question.
pub(super) type Ask<'a> = &'a (dyn Fn(&Header) -> Result<Request, Refusal> + Sync);

/// Whether a file of format `key` can have many pages.
pub fn takes(key: &str) -> bool {
    matches!(key, "tiff" | "pdf")
}

/// The file that pages go into, for a `Request` for one of them.
#[derive(Clone)]
pub struct Into {
    book: Arc<Mutex<Book>>,
    /// The page is made while those before it are, and put in its turn.
    ahead: Option<(Arc<Turns>, usize)>,
}

/// Whose turn it is: how many pages are written, and whether no more will be.
#[derive(Default)]
struct Turns {
    now: Mutex<(usize, bool)>,
    moved: Condvar,
}

impl Turns {
    /// Wait for turn `n`. An error: it won't come.
    fn wait(&self, n: usize, cancel: &AtomicI32) -> Result<(), Refusal> {
        let mut now = lock(&self.now);
        while now.0 != n && !now.1 && !cancelled(cancel) {
            now = self.moved.wait_timeout(now, Duration::from_millis(10)).unwrap_or_else(|p| p.into_inner()).0;
        }
        if now.0 != n || now.1 { Err(Refusal::Cancelled) } else { Ok(()) }
    }

    fn next(&self, over: bool) {
        let mut now = lock(&self.now);
        *now = (now.0 + 1, over);
        drop(now);
        self.moved.notify_all();
    }
}

impl fmt::Debug for Into {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Into")
    }
}

enum Book {
    Pdf(Option<Document<'static>>),
    Tiff {
        file: File,
        big: bool,
        /// Where the page goes that is written now, and the one after it. (A page
        /// that follows its load may be written twice.)
        this: Follows,
        next: Follows,
        /// It is too long for an ordinary TIFF.
        too_long: bool,
        /// The last byte that one may reach.
        most: u64,
    },
}

impl Book {
    fn begin(key: &str, part: &Path, big: bool, most: u64) -> Result<Book, Refusal> {
        let file = File::create(part).map_err(io_refusal)?;
        let this = Follows { number: 0, at: 0, chain: 0 };
        Ok(match key {
            "tiff" => Book::Tiff { file, big, this, next: this, too_long: false, most },
            "pdf" => {
                let out = Buffered::new(1 << 20, file).map_err(|e| {
                    target::remove(part);
                    io_refusal(e)
                })?;
                Book::Pdf(Some(Document::begin(out)?))
            }
            _ => return Err(Refusal::NotYet(NotYet::Format("this format"))),
        })
    }

    /// The page that was written is as it is to be. `share`: how much of all it
    /// makes with those before it.
    fn turn(&mut self, share: f64) {
        if let Book::Tiff { this, next, big: false, too_long, most, .. } = self {
            *this = *next;
            // (Of a few pages that says little; and only when it is plain.)
            *too_long |= this.number >= 4 && this.at as f64 / share.max(1e-9) > 1.5 * *most as f64;
        } else if let Book::Tiff { this, next, .. } = self {
            *this = *next;
        }
    }

    fn too_long(&self) -> bool {
        matches!(self, Book::Tiff { too_long: true, .. })
    }

    fn finish(&mut self) -> Result<(), Refusal> {
        match self {
            Book::Pdf(document) => document.take().map_or(Ok(()), Document::finish),
            // (What was written behind the last page isn't one.)
            Book::Tiff { file, this, .. } => file.set_len(this.at).and_then(|()| file.flush()).map_err(io_refusal),
        }
    }
}

impl Into {
    /// Put a page in a PDF.
    pub(super) fn page(&self, page: &Page) -> Result<(), Refusal> {
        let Some((turns, turn)) = &self.ahead else { return self.document(|d| d.page(page)) };
        let mut made = Written::default();
        pdf::data(page, &mut made)?;
        turns.wait(*turn, page.cancel)?;
        self.document(|d| d.page_of(page, &mut |out| out.write_all(&made.bytes).map_err(io_refusal)))
    }

    /// A page that is a JPEG file as it is (`pdf::of_jpeg`).
    pub(super) fn jpeg(&self, jpeg: &[u8], turn: u8, ppi: f64, srgb: bool, cancel: &AtomicI32) -> Result<bool, Refusal> {
        if let Some((turns, turn)) = &self.ahead {
            turns.wait(*turn, cancel)?;
        }
        self.document(|d| d.jpeg_if_it_can(jpeg, turn, ppi, srgb))
    }

    fn document<T>(&self, put: impl FnOnce(&mut Document<'static>) -> Result<T, Refusal>) -> Result<T, Refusal> {
        match &mut *lock(&self.book) {
            Book::Pdf(Some(document)) => put(document),
            _ => Err(Refusal::Words(Error::internal("this file takes no such page"))),
        }
    }

    /// Put a page in a TIFF, as `tiff::write_from` writes one.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tiff(&self, pixels: &dyn Source, icc: Option<&[u8]>, ppi: f64, meta: &Meta, threads: usize, cancel: &AtomicI32, told: Told) -> Result<(), Stop> {
        // (`options`' rows are what the packed page hangs on, and they are the same.)
        let options = |big, most| tiff::Options { bigtiff: big, classic_limit: most, ..tiff::options(pixels.width(), pixels.height(), u64::MAX, meta, pixels.shape()) };
        let packed = match &self.ahead {
            None => None,
            Some((turns, turn)) => {
                let packed = tiff::packed(pixels, threads, &options(true, 0), cancel, told)?;
                turns.wait(*turn, cancel).map_err(|_| Stop::Cancelled)?;
                Some(packed)
            }
        };
        let Book::Tiff { file, big, this, next, too_long, most } = &mut *lock(&self.book) else {
            return Err(Stop::Words(Error::internal("this file takes no such page")));
        };
        let r = tiff::write_page(file, pixels, icc, ppi, meta, threads, &options(*big, *most), *this, packed.as_ref(), cancel, told);
        *too_long = matches!(&r, Err(Stop::Words(e)) if e.reason == tiff::PASSED_4GB);
        *next = r?;
        Ok(())
    }
}

/// `anim::export_many` of pages.
pub(super) fn export(list: &List, ask: Ask, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    // (What is told of a page is told once, however often the file is begun; and who was
    // refused, when nothing comes of it.)
    let (told, refused) = (AtomicUsize::new(0), Mutex::new(None));
    let begin = |big, one_hand, long: &mut bool| {
        let page = AtomicUsize::new(0);
        let written_page = |file: usize, store: &Store, lost: Option<Lost>| {
            let n = page.fetch_add(1, Ordering::Relaxed);
            if told.fetch_max(n + 1, Ordering::Relaxed) <= n {
                (list.written)(file, store, lost);
            }
        };
        let was_refused = |file, opened| *lock(&refused) = Some((file, opened));
        let list = List { written: &written_page, refused: &was_refused, ..*list };
        or_no_memory(cancel, || written(&list, ask, out, cancel, big, one_hand, long))
    };
    let (mut big, mut one_hand) = (false, false);
    let saved = loop {
        let mut long = false;
        match begin(big, one_hand, &mut long) {
            Err(_) if long && !big && !cancelled(cancel) => big = true,
            // (What was refused to one page beside others isn't refused for good.)
            Err(e) if is_memory(&e) && !one_hand && !cancelled(cancel) => one_hand = true,
            saved => break saved,
        }
    };
    if let (Err(_), Some((file, opened))) = (&saved, *lock(&refused)) {
        (list.refused)(file, opened);
    }
    saved
}

/// The threads that make the pages.
struct Hands<'a> {
    list: &'a List<'a>,
    ask: Ask<'a>,
    out: &'a Path,
    cancel: &'a AtomicI32,
    big: bool,
    /// One page after the other, each with all the memory there is.
    one_hand: bool,
    turns: Arc<Turns>,
    pile: Mutex<Pile>,
}

/// What they share.
struct Pile {
    /// The file whose pages come after those of now: from `page` on, of `count`, which
    /// lie at `places`.
    file: usize,
    page: u32,
    count: u32,
    places: Vec<u64>,
    broken: bool,
    turn: usize,
    hands: usize,
    threads: usize,
    /// The new file, its place, and whether that is a `.part` of ours.
    book: Option<(Arc<Mutex<Book>>, PathBuf, bool)>,
    done: Result<Option<Saved>, Refusal>,
}

/// A page to be made.
struct Sheet {
    turn: usize,
    file: usize,
    page: u32,
    count: u32,
    store: Option<Arc<Store>>,
    at: u64,
    /// It is the last of its file, which is damaged behind it.
    broken: bool,
    /// Pages still to come, with this one, as far as is known.
    left: usize,
    threads: usize,
    book: (Arc<Mutex<Book>>, PathBuf),
}

impl Hands<'_> {
    fn open(&self, file: usize, page: u32, at: u64) -> Result<Arc<Store>, Refusal> {
        let f = &self.list.files[file];
        stopping(self.cancel, || Store::open_to_save(&f.path, self.list.budget, How { page, at, ..f.how })).map(Arc::new).map_err(Refusal::Load)
    }

    /// The next page; None: there is no more. (Of a file that is begun the first page is
    /// opened: how many it has may be known only then.)
    fn take(&self, pile: &mut Pile, opened: &mut bool) -> Result<Option<Sheet>, Refusal> {
        let mut store = None;
        if pile.page >= pile.count {
            let Some(f) = self.list.files.get(pile.file) else { return Ok(None) };
            pile.file += 1;
            (pile.places, pile.broken) = if f.one { (Vec::new(), false) } else { stopping(self.cancel, || places(&f.path)) };
            if cancelled(self.cancel) {
                return Err(Refusal::Cancelled);
            }
            pile.page = f.how.page;
            let at = pile.places.get(pile.page as usize).copied().unwrap_or(0);
            let first = self.open(pile.file - 1, pile.page, at)?;
            *opened = true;
            let h = first.header();
            pile.count = match (f.one, pile.places.len()) {
                (true, _) => pile.page + 1,
                (_, 0) => first.count_pages_until(Duration::MAX, self.cancel).pages,
                (_, n) => n as u32,
            };
            if pile.book.is_none() {
                let req = (self.ask)(h)?;
                let ours = req.part.is_none();
                if ours {
                    // (Its own file is open now, and let go of before it is replaced.)
                    if !target::same_file(self.out, &h.file).map_err(Refusal::Words)? {
                        target::check_there(self.out, None).map_err(Refusal::Words)?;
                    }
                    target::check_folder(self.out, req.folder_tried).map_err(Refusal::Words)?;
                }
                let part = req.part.as_deref().map_or_else(|| target::part_path(&long_path(self.out)), long_path);
                let most = if req.bigtiff_from < TIFF_CLASSIC_MAX { req.bigtiff_from } else { u32::MAX.into() };
                let begun = Book::begin(req.fmt.key, &part, self.big, most)?;
                pile.threads = req.threads.max(1);
                pile.book = Some((Arc::new(Mutex::new(begun)), part, ours));
            }
            if target::same_file(self.out, &h.file).map_err(Refusal::Words)? {
                keeps_the_rest(h, f.one)?;
            }
            store = Some(first);
        }
        let (book, part, _) = pile.book.as_ref().expect("made with the first page");
        let at = pile.places.get(pile.page as usize).copied().unwrap_or(0);
        let left = self.list.files.len() - pile.file + pile.count.saturating_sub(pile.page).max(1) as usize;
        let book = (Arc::clone(book), part.clone());
        let broken = pile.broken && pile.page + 1 == pile.count;
        let sheet = Sheet { turn: pile.turn, file: pile.file - 1, page: pile.page, count: pile.count, store, at, broken, left, threads: pile.threads, book };
        pile.page += 1;
        pile.turn += 1;
        Ok(Some(sheet))
    }

    /// How much of all is done after `of_page` of a page. (Each file has its part of the
    /// bar, and each page of that.)
    fn share(&self, sheet: &Sheet, of_page: f64) -> f64 {
        (sheet.file as f64 + (sheet.page as f64 + of_page) / sheet.count.max(1) as f64) / self.list.files.len() as f64
    }

    /// Make a page and put it in the file, which `out` becomes.
    fn make(&self, sheet: &mut Sheet, opened: &mut bool) -> Result<(Saved, Arc<Store>), Refusal> {
        let store = match sheet.store.take() {
            Some(store) => store,
            None => self.open(sheet.file, sheet.page, sheet.at)?,
        };
        *opened = true;
        let h = store.header();
        let req = (self.ask)(h)?;
        // One that takes much memory is made when it is its turn, by all threads, and
        // written as it is made.
        let beside = if self.one_hand { 1 } else { sheet.threads.min(sheet.left) };
        let (w, high) = req.out_size.unwrap_or_default();
        let pixels = (w as u64 * high as u64).max(h.width as u64 * h.height as u64);
        let ahead = beside > 1 && !store.on_disk() && pixels.saturating_mul(16 * beside as u64) <= self.list.budget.ram / 4;
        if !ahead {
            self.turns.wait(sheet.turn, self.cancel)?;
        }
        let all = req.progress.as_ref().filter(|_| !ahead);
        let progress = all.map(|all| {
            let (all, from, to) = (Arc::clone(all), self.share(sheet, 0.0), self.share(sheet, 1.0));
            Arc::new(Progress::telling(move |x| Stage::all(Some(&all)).to(from + (to - from) * x)))
        });
        let threads = if ahead { sheet.threads / beside } else { sheet.threads };
        let into = Into { book: Arc::clone(&sheet.book.0), ahead: ahead.then(|| (Arc::clone(&self.turns), sheet.turn)) };
        let one = Request { part: Some(sheet.book.1.clone()), folder_tried: true, into: Some(into), progress, threads, ..req.clone() };
        let saved = super::save(&store, &one, self.out, self.cancel)?;
        self.turns.wait(sheet.turn, self.cancel)?;
        if ahead {
            Stage::all(req.progress.as_deref()).to(self.share(sheet, 1.0));
        }
        Ok((saved, store))
    }

    fn work<'s>(&'s self, scope: &'s Scope<'s, '_>) {
        loop {
            let mut opened = false;
            let mut pile = lock(&self.pile);
            if lock(&self.turns.now).1 || cancelled(self.cancel) {
                return;
            }
            let taken = self.take(&mut pile, &mut opened);
            let (turn, file) = match &taken {
                Ok(None) => return,
                Ok(Some(sheet)) => (sheet.turn, sheet.file),
                Err(_) => {
                    // (Nobody goes on behind it.)
                    let file = std::mem::replace(&mut pile.file, self.list.files.len());
                    pile.page = pile.count;
                    (pile.turn, file - 1)
                }
            };
            if matches!(&taken, Ok(Some(sheet)) if sheet.left > 1) && !self.one_hand && pile.hands < pile.threads {
                pile.hands += 1;
                // (It takes the next page while this one is made.)
                let _ = dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().spawn_scoped(scope, || self.work(scope)));
            }
            drop(pile);
            let making = || {
                let mut sheet = taken?.expect("asked just now");
                let (saved, store) = self.make(&mut sheet, &mut opened)?;
                Ok((saved, store, sheet))
            };
            let made = catch_unwind(AssertUnwindSafe(making)).unwrap_or_else(|p| Err(Refusal::Words(panic_error(p))));
            // (What goes wrong first in the order of the pages is told.)
            if self.turns.wait(turn, self.cancel).is_err() {
                return;
            }
            let put = made.and_then(|(mut saved, store, sheet)| {
                let broken = sheet.broken.then_some(Lost::Pages(sheet.count));
                saved.lost.extend(broken);
                (self.list.written)(file, &store, broken);
                let mut book = lock(&sheet.book.0);
                book.turn(self.share(&sheet, 1.0));
                if book.too_long() { Err(Refusal::Words(Error::value(tiff::PASSED_4GB))) } else { Ok(saved) }
            });
            let over = put.is_err();
            if over {
                (self.list.refused)(file, opened);
            }
            let mut pile = lock(&self.pile);
            match (&mut pile.done, put) {
                (Ok(Some(all)), Ok(saved)) => all.and(saved),
                (done, put) => *done = put.map(Some),
            }
            drop(pile);
            self.turns.next(over);
        }
    }
}

/// `long`: becomes true when it has to be a BigTIFF, and isn't.
fn written(list: &List, ask: Ask, out: &Path, cancel: &AtomicI32, big: bool, one_hand: bool, long: &mut bool) -> Result<Saved, Refusal> {
    let started = Instant::now();
    let pile = Pile { file: 0, page: 0, count: 0, places: Vec::new(), broken: false, turn: 0, hands: 1, threads: 1, book: None, done: Ok(None) };
    let hands = Hands { list, ask, out, cancel, big, one_hand, turns: Arc::default(), pile: Mutex::new(pile) };
    std::thread::scope(|scope| hands.work(scope));
    let Pile { book, mut done, .. } = hands.pile.into_inner().unwrap_or_else(|p| p.into_inner());
    if done.is_ok() && cancelled(cancel) {
        done = Err(Refusal::Cancelled);
    }
    let Some((book, part, ours)) = book else {
        return Err(done.err().unwrap_or_else(|| Refusal::Words(Error::value(crate::messages::NOTHING_TO_SAVE))));
    };
    *long = !big && lock(&book).too_long();
    let done = done.and_then(|all| lock(&book).finish().map(|()| all.expect("a page was saved")));
    // (Its file is let go of before it is moved or removed.)
    drop(book);
    let mut saved = done.inspect_err(|_| target::remove(&part))?;
    let at = if ours {
        target::replace(&part, out).map_err(Refusal::Words)?;
        out
    } else {
        &part
    };
    saved.path = at.to_path_buf();
    saved.bytes = std::fs::metadata(long_path(at)).map(|m| m.len()).unwrap_or(0);
    saved.seconds = started.elapsed().as_secs_f64();
    Ok(saved)
}

impl Saved {
    /// Another page is saved: what is told of all.
    pub fn and(&mut self, one: Saved) {
        self.pictures += one.pictures;
        self.bytes += one.bytes;
        self.from_ram &= one.from_ram;
        self.resampler = self.resampler.or(one.resampler);
        if self.colour != one.colour {
            self.colour = "each page its own".into();
        }
        for lost in one.lost {
            match self.lost.iter_mut().find_map(|l| l.with(lost).map(|both| (l, both))) {
                Some((l, both)) => *l = both,
                None => {
                    // (What is lost of the details stands last.)
                    let details = |l: &Lost| matches!(l, Lost::Details(..) | Lost::Source);
                    let end = self.lost.iter().position(details).filter(|_| !details(&lost));
                    self.lost.insert(end.unwrap_or(self.lost.len()), lost);
                }
            }
        }
    }
}

/// A file that is written over by its own pages must hold nothing else that would
/// be lost: another page, a TIFF's mask, or what is behind its damage.
fn keeps_the_rest(h: &Header, one: bool) -> Result<(), Refusal> {
    let lost = match h.kind {
        Kind::Tiff if one => crate::tiff::pages::others(&h.file, h.asked.page),
        Kind::Tiff => crate::tiff::pages::no_pages(&h.file),
        _ => false,
    };
    if lost { Err(Refusal::Words(Error::value(not_the_rest(&h.file)))) } else { Ok(()) }
}
