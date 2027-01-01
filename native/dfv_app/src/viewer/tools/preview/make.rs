//! The preview is made, on a thread of its own: the export or a piece of it as
//! `convert` would write it, the pixels that its writer was given, and the same
//! pixels read back by the viewer's own reader.
//!
//! The file lies in a folder of its own among the temporary files and goes as soon
//! as it has been read. Only a program that was killed leaves one: the next day's
//! first preview takes it away.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{JoinHandle, Scope, ScopedJoinHandle};
use std::time::{Duration, Instant, SystemTime};

use dfv_core::api::half_rgb8;
use dfv_engine::budget::LevelPlan;
use dfv_engine::error::{Error, ErrorKind};
use dfv_engine::export::piece;
use dfv_engine::export::{self, anim, geometry, Lost, Refusal, Request, Road, Saved};
use dfv_engine::{png, work, Budget, Frame, Header, Store};

use super::super::save::{lock, Ahead};
use super::super::slot::Progress;
use super::super::words;
use super::Choice;
use crate::viewer::colour::Screen;
use crate::viewer::os::{self, Msg, Win};

/// What is to be previewed.
pub struct Order {
    pub store: Arc<Store>,
    pub frame: Arc<Frame>,
    /// How the picture's colours get to the screen.
    pub colour: Option<Arc<Screen>>,
    pub req: Request,
    /// The export's size, and the part of it (`region`).
    pub size: (u32, u32),
    pub piece: Option<(u32, u32, u32, u32)>,
    pub choice: Choice,
}

/// A finished preview.
pub struct Look {
    pub choice: Choice,
    /// The words below the views.
    pub text: String,
    /// The size of both.
    pub size: (u32, u32),
    /// The pixels before encoding, and those in the file.
    pub views: [View; 2],
}

/// Giving 130 MB back to the system takes it 10 ms, which are not to be the window's.
impl Drop for Look {
    fn drop(&mut self) {
        let pixels = self.views.each_mut().map(|v| std::mem::take(&mut v.pixels));
        let _ = std::thread::Builder::new().name("dfv-free".into()).spawn(|| drop(pixels));
    }
}

pub struct View {
    /// (Of a file without loss the same in both.)
    pub pixels: Arc<Pixels>,
    /// How they get to the screen; None: as they are.
    pub colour: Option<Arc<Screen>>,
}

#[derive(Default)]
pub struct Pixels {
    /// Packed.
    pub rgb: Vec<u8>,
    /// The same halved again and again, for a look at more of it.
    pub levels: Vec<Vec<u8>>,
}

pub type End = Result<Box<Look>, Refusal>;

/// One being made. Dropped before its end it is given up, and leaves nothing.
pub struct Making {
    pub(super) shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    _ahead: Ahead,
}

#[derive(Default)]
pub(super) struct Shared {
    /// Other than 0: it stops.
    cancel: AtomicI32,
    /// 0 while the picture is still being loaded.
    percent: AtomicU32,
    end: Mutex<Option<End>>,
}

impl Making {
    /// Begin, on the window's thread; None: there is no thread for it. `win` gets a
    /// `Msg::Tool` when there is more to show, and for the end.
    pub fn start(win: Win, order: Order) -> Option<Making> {
        let shared = Arc::new(Shared::default());
        let theirs = shared.clone();
        let thread = std::thread::Builder::new().name("dfv-preview".into()).spawn(move || {
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                export::or_no_memory(&theirs.cancel, || make(win, order, &theirs))
            }));
            *lock(&theirs.end) = Some(made.unwrap_or_else(|panic| Err(Refusal::Words(work::panic_error(panic)))));
            win.post(Msg::Tool);
        });
        Some(Making { shared, thread: Some(thread.ok()?), _ahead: Ahead::new() })
    }

    pub fn cancel(&self) {
        self.shared.cancel.store(1, Ordering::Release);
    }

    pub fn progress(&self) -> Progress {
        match self.shared.percent.load(Ordering::Acquire) {
            0 => Progress::Unknown,
            percent => Progress::Percent(percent),
        }
    }

    /// How it ended, once it has. (Given once.)
    pub fn end(&self) -> Option<End> {
        lock(&self.shared.end).take()
    }
}

impl Drop for Making {
    fn drop(&mut self) {
        /// Longer than any writer and reader takes to stop.
        const LONGEST: Duration = Duration::from_secs(10);
        self.cancel();
        let Some(thread) = self.thread.take() else { return };
        let began = Instant::now();
        while !thread.is_finished() && began.elapsed() < LONGEST {
            std::thread::sleep(Duration::from_millis(1));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// Formats without a quality that still can't hold every pixel as it was: few
/// colours, no colours, black and white, or 8 bits for the brightest of the three.
pub(super) const LESS: [&str; 6] = ["gif", "pgm", "hdr", "wbmp", "xbm", "xpm"];
/// Of the way to the end, when the file is written; the rest is reading it.
const WRITTEN: f64 = 80.0;
/// The bar moves no more often than that: each time is a message for the window.
const OFTEN: Duration = Duration::from_millis(30);

fn make(win: Win, order: Order, shared: &Arc<Shared>) -> End {
    let Order { store, frame, colour, mut req, size, piece, choice } = order;
    let film = store.header().moves && anim::takes(req.fmt.key);
    let of_film = if store.header().still_shown() { words::STILL_OF_FILM } else { words::FIRST_OF_FILM };
    let cancel = &shared.cancel;
    // (Not left to the engine: a cancel there also ends the load, which is the
    // window's.)
    while !store.status().wait_timeout(Duration::from_millis(20)) {
        stop(cancel)?;
    }
    let (told, last) = (shared.clone(), Mutex::new(None::<Instant>));
    req.progress = Some(Arc::new(export::Progress::telling(move |share| {
        let percent = 1 + (share * (WRITTEN - 1.0)) as u32;
        if told.percent.fetch_max(percent, Ordering::AcqRel) >= percent {
            return;
        }
        let mut last = lock(&last);
        if last.is_none_or(|t| t.elapsed() >= OFTEN) {
            *last = Some(Instant::now());
            win.post(Msg::Tool);
        }
    })));

    let folder = Folder::new().map_err(no_folder)?;
    let out = folder.0.join(format!("saved{}", req.fmt.ext));
    // (Nothing is there that it could take the place of, and nobody else looks: it is
    // written under its own name, into a folder that has just been made.)
    (req.part, req.folder_tried) = (Some(out.clone()), true);
    let icon = matches!(req.fmt.key, "ico" | "cur" | "icns");
    // (Then the picture's own pixels do for both views.)
    let exact = (choice.format.quality == 0 || choice.lossless && choice.format.lossless) && !LESS.contains(&req.fmt.key);
    let mut looked = if icon { None } else { Some(piece::save(&store, &frame, &req, piece, !exact, &out, cancel)?) };
    let (saved, converted, whole) = match &looked {
        Some(l) => (l.saved.clone(), l.converted, l.whole),
        None => (export::export(&store, &frame, &req, &out, cancel)?, false, 0.0),
    };
    // (What is in sRGB now is shown as it is.)
    let before = colour.filter(|_| !converted);
    // (A JPEG that a PDF takes as it is has these very pixels there. Read back it would
    // be all of it, for a piece.
    // Measured numbers are the same in the file too, but alone they would be shown on
    // a scale of their own.)
    let itself = looked.take_if(|l| piece.is_some() && l.saved.phases.road == Road::AsItIs || l.measured);
    // (With all its bits and its transparency: what is compared of that is how it is
    // shown, and either way of making 8 bits of more may be the next one's.)
    let rich = saved.phases.road == Road::Rich;
    let exact = exact || rich && req.fmt.key == "pgm" && store.header().grey;
    let rounded = if rich { 1 } else { 0 };
    let (seen, rgb, after) = match itself {
        Some(l) => ((saved.width, saved.height), l.pixels, before.clone()),
        None => {
            let page = req.fmt.key == "pdf";
            let file = if page {
                let turn = if saved.phases.road == Road::AsItIs { store.header().turn } else { 1 };
                page_of(&folder.0, &out, turn, (saved.width, saved.height)).map_err(no_folder)?
            } else {
                out
            };
            drop(store);
            let (header, rgb) = read(&file, cancel)?;
            let after = if page { before.clone() } else { Screen::for_header(&header).map_err(Refusal::Load)? };
            ((header.width, header.height), rgb, after)
        }
    };
    let before = if icon || rich { after.clone() } else { before };
    // (Of an icon there is nothing before it, and of a JPEG as it is nothing else.)
    let pixels = looked.as_ref().map_or(whole_view(&rgb, seen), |l| l.before(&frame));
    if (pixels.w, pixels.h) != seen {
        return Err(Refusal::Words(Error::internal("the file has another size than what was saved")));
    }
    let own = if looked.as_ref().is_some_and(|l| l.pixels.is_empty()) { Before::Copy } else { Before::Halves };
    let mut of = std::thread::scope(|threads| {
        // (Something that looks through new files can hold the folder up.)
        in_thread(threads, || drop(folder))?;
        compared(&pixels, &rgb, if exact || looked.is_none() { Before::Nothing } else { own }, cancel)
    })?;
    if exact && of.off.most <= rounded {
        of.off = Off { values: of.off.values, ..Off::default() };
    } else if exact {
        // (Not as exact as was thought.)
        of = compared(&pixels, &rgb, own, cancel)?;
    }
    // (A picture that is shown straight from its file is black where another program has
    // cut that short since. On Windows none can.)
    #[cfg(unix)]
    if dfv_engine::sys::broken(frame.as_ptr()) {
        return Err(Refusal::Load(Error::damaged(dfv_engine::messages::DAMAGED_PART)));
    }
    let Compared { off, copy, levels: [halves, levels] } = of;
    let original = (off.most > 0).then(|| {
        let rgb = if own == Before::Copy { copy } else { looked.map_or(Vec::new(), |l| l.pixels) };
        Arc::new(Pixels { rgb, levels: halves })
    });
    drop(frame);
    let in_file = Arc::new(Pixels { rgb, levels });
    let original = original.unwrap_or_else(|| in_file.clone());
    let views = [View { pixels: original, colour: before }, View { pixels: in_file, colour: after }];
    let text = if icon {
        format!(
            "Saved file: {}. An icon is a square of at most {} px with the picture in it, and smaller ones \
             for small places: this is the largest in the file, and nothing of it is lost.",
            words::bytes(saved.bytes as f64),
            if req.fmt.key == "icns" { words::pixels(1024, 1024) } else { words::pixels(256, 256) }
        )
    } else {
        let colour = converted.then_some(&*saved.colour);
        describe(&choice, size, piece.map(|_| (seen, whole)), film, &saved, &off, colour)
    };
    let text = if film { of_film.to_string() + &text } else { text };
    stop(cancel)?;
    Ok(Box::new(Look { choice, text, size: seen, views }))
}

/// The words below the views (`describe_preview`): how large the file is, or of a
/// `piece` (its size, and the bytes that the whole file will have) both; how far
/// its pixels are from those before, and what of the picture they don't have; and
/// `colour` when that was changed too. Of a `film` it is one picture of many.
pub(super) fn describe(choice: &Choice, size: (u32, u32), piece: Option<((u32, u32), f64)>, film: bool, saved: &Saved, off: &Off, colour: Option<&str>) -> String {
    let (bytes, seconds) = (words::bytes(saved.bytes as f64), saved.seconds);
    let (export, itself) = (words::pixels(size.0, size.1), saved.phases.road == Road::AsItIs);
    let mut lines = vec![match piece {
        None => {
            let took = if seconds < 1.0 { format!("{:.0} ms", seconds * 1000.0) } else { format!("{seconds:.1} s") };
            match film {
                true => format!("It takes {bytes} for {export} (encoded in {took}); {}", words::SIZE_OF_FILM),
                false => format!("Saved file: {bytes} for {export} (encoded in {took})."),
            }
        }
        Some(((w, h), whole)) => format!(
            "The export is {export}, too big to preview whole: this is a {} piece of it, around the middle of the view. {}",
            words::pixels(w, h),
            match itself {
                true => format!("The whole file takes {bytes}."),
                false if film => format!("{bytes} for the piece, so about {} for all of this one; {}", words::bytes(whole), words::SIZE_OF_FILM),
                false => format!("{bytes} for the piece, so about {} for the whole file.", words::bytes(whole)),
            }
        ),
    }];
    match (choice.format.key, choice.lossless) {
        ("pdf", _) if itself => lines.push("The PDF's page holds the JPEG file as it is, not compressed again.".into()),
        ("pdf", false) => lines.push("A PDF page holds a JPEG at this quality: that JPEG is what is shown.".into()),
        _ => {}
    }
    lines.push(match &saved.lost[..] {
        [] => off.words(),
        // (That is not on view: both are drawn with 8 bits.)
        lost if off.most == 0 => format!("Every pixel is exactly as it was before encoding.  {}", lost_words(lost)),
        lost => format!("{}  {}", off.words(), lost_words(lost)),
    });
    lines.extend(colour.map(|colour| format!("Colour: {colour}.")));
    lines.join("  ")
}

/// `work` on a thread of its own, but no longer than `threads`.
fn in_thread<'s, T: Send + 's>(threads: &'s Scope<'s, '_>, work: impl FnOnce() -> T + Send + 's) -> Result<ScopedJoinHandle<'s, T>, Refusal> {
    let thread = std::thread::Builder::new().name("dfv-beside".into()).spawn_scoped(threads, work);
    // (12: ENOMEM. The system refuses a thread where it has no memory for one.)
    thread.map_err(|_| Refusal::Words(Error::from_errno(12)))
}

fn lost_words(lost: &[Lost]) -> String {
    lost.iter().map(Lost::words).collect::<Vec<_>>().join("  ")
}

fn stop(cancel: &AtomicI32) -> Result<(), Refusal> {
    if cancel.load(Ordering::Acquire) != 0 { Err(Refusal::Cancelled) } else { Ok(()) }
}

/// The temporary files' disk is full, or not to be written on.
fn no_folder(e: io::Error) -> Refusal {
    Refusal::Words(match e.kind() {
        io::ErrorKind::StorageFull => Error::from_errno(28),
        io::ErrorKind::PermissionDenied => Error::from_errno(13),
        _ if dfv_engine::sys::no_memory(&e) => Error::from_errno(12),
        _ => Error::new(ErrorKind::Os, format!("the folder for temporary files: {e}")),
    })
}

/// The picture in `file`, as the viewer reads it, in memory of its own.
fn read(file: &Path, cancel: &AtomicI32) -> Result<(Header, Vec<u8>), Refusal> {
    let store = work::stopping(cancel, || Store::open(file, Budget::now()));
    stop(cancel)?;
    let store = Arc::new(store.map_err(Refusal::Load)?);
    let header = store.header().clone();
    let frame = Arc::new(Frame::new(header.width, header.height).map_err(Refusal::Load)?);
    let loading = store.clone().start(frame.clone());
    let status = store.status();
    while !status.wait_timeout(Duration::from_millis(5)) {
        if stop(cancel).is_err() {
            status.cancel();
            break;
        }
    }
    let _ = loading.join();
    stop(cancel)?;
    match (status.error(), Arc::into_inner(frame)) {
        (None, Some(frame)) => Ok((header, frame.into_vec())),
        (error, _) => Err(Refusal::Load(error.unwrap_or_else(|| Error::internal("the file is still being read")))),
    }
}

// ------------------------------------------------------------ how much is lost

/// How far the values in the file are from those before.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Off {
    pub values: u64,
    pub changed: u64,
    pub total: u64,
    pub most: u64,
}

/// Packed pixels.
pub(super) fn whole_view(rgb: &[u8], (w, h): (u32, u32)) -> geometry::View<'_> {
    geometry::View { data: rgb, stride: w as usize * 3, w, h }
}

/// So many rows of the halves are one task's: what it reads for them stays in the
/// processor's own memory until it is done with.
const ROWS: usize = 16;

/// What is wanted of the picture before the file, besides how far that is from it.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Before {
    Nothing,
    Halves,
    /// And a copy of it, packed.
    Copy,
}

pub(super) struct Compared {
    pub off: Off,
    pub copy: Vec<u8>,
    /// Of both (`Pixels::levels`).
    pub levels: [Vec<Vec<u8>>; 2],
}

/// How far `b` is from `a`, as large, and the halves of both: at one go, as fetching
/// their pixels takes longer than all that is done with them.
pub(super) fn compared(a: &geometry::View, b: &[u8], want: Before, cancel: &AtomicI32) -> Result<Compared, Refusal> {
    let [changed, total, most] = [const { AtomicU64::new(0) }; 3];
    let (w, h, row) = (a.w as usize, a.h as usize, a.w as usize * 3);
    let half_row = w / 2 * 3;
    let first = |wanted| zeros(if wanted && deepest(a.w, a.h) > 0 { half_row * (h / 2) } else { 0 });
    let (mut copy, mut of_a, mut of_b) = (zeros(if want == Before::Copy { b.len() } else { 0 })?, first(want != Before::Nothing)?, first(true)?);
    let copies = parts(&mut copy, ROWS * 2 * row);
    let [halves_a, halves_b] = [&mut of_a, &mut of_b].map(|half| parts(half, ROWS * half_row));
    tasks(h.div_ceil(ROWS * 2), b.len(), cancel, |i| {
        let from = i * ROWS * 2;
        let rows = from..h.min(from + ROWS * 2);
        let mut copy = copies.get(i).map(lock);
        for (n, y) in rows.enumerate() {
            let a = &a.data[y * a.stride..][..row];
            for (a, b) in a.chunks(AT_ONCE).zip(b[y * row..][..row].chunks(AT_ONCE)) {
                let (mut some, mut sum, mut max) = (0u32, 0u32, 0u8);
                for (a, b) in a.iter().zip(b) {
                    let d = a.abs_diff(*b);
                    some += (d != 0) as u32;
                    sum += d as u32;
                    max = max.max(d);
                }
                changed.fetch_add(some.into(), Ordering::Relaxed);
                total.fetch_add(sum.into(), Ordering::Relaxed);
                most.fetch_max(max.into(), Ordering::Relaxed);
            }
            if let Some(copy) = &mut copy {
                copy[n * row..][..row].copy_from_slice(a);
            }
        }
        // (An odd last row is in none of them.)
        for (halves, data, stride) in [(&halves_a, a.data, a.stride), (&halves_b, b, row)] {
            if let Some(to) = halves.get(i) {
                half(&data[from * stride..], stride, a.w / 2, &mut lock(to))?;
            }
        }
        Ok(())
    })?;
    drop((copies, halves_a, halves_b));
    let [changed, total, most] = [changed, total, most].map(AtomicU64::into_inner);
    let off = Off { values: b.len() as u64, changed, total, most };
    Ok(Compared { off, copy, levels: [halved(of_a, (a.w, a.h), cancel)?, halved(of_b, (a.w, a.h), cancel)?] })
}

fn zeros(n: usize) -> Result<Vec<u8>, Refusal> {
    dfv_engine::zeros(n).map_err(Refusal::Words)
}

/// So many differences are no more than a u32 can add up.
const AT_ONCE: usize = 1 << 18;

/// How often the viewer halves a picture of this size.
fn deepest(w: u32, h: u32) -> u32 {
    LevelPlan::new(w, h, u64::MAX, true).deepest
}

/// All the halves of a picture of `w` x `h`: the `first` (empty: none), and each
/// other of the one before it.
fn halved(first: Vec<u8>, (w, h): (u32, u32), cancel: &AtomicI32) -> Result<Vec<Vec<u8>>, Refusal> {
    let mut levels = vec![first];
    levels.retain(|first| !first.is_empty());
    for k in 2..=if levels.is_empty() { 0 } else { deepest(w, h) } {
        let (above, wide) = (&levels[k as usize - 2], (w >> (k - 1)) as usize * 3);
        let row = (w >> k) as usize * 3;
        let mut level = zeros(row * (h >> k) as usize)?;
        let to = parts(&mut level, ROWS * row);
        tasks(to.len(), above.len(), cancel, |i| half(&above[i * ROWS * 2 * wide..], wide, w >> k, &mut lock(&to[i])))?;
        drop(to);
        levels.push(level);
    }
    Ok(levels)
}

/// Rows of `w` pixels, each of 2 x 2 of those in `from`, whose rows are `stride` apart.
fn half(from: &[u8], stride: usize, w: u32, to: &mut [u8]) -> Result<(), Error> {
    let row = w as usize * 3;
    let rows = (to.len() / row) as u32;
    half_rgb8(from, stride, w, rows, to, row).map_err(|e| Error::internal(e.message))
}

/// `data` in parts of `each` bytes, one a task's.
fn parts(data: &mut [u8], each: usize) -> Vec<Mutex<&mut [u8]>> {
    data.chunks_mut(each.max(1)).map(Mutex::new).collect()
}

/// `n` tasks that read `bytes` in all.
fn tasks(n: usize, bytes: usize, cancel: &AtomicI32, task: impl Fn(usize) -> Result<(), Error> + Sync) -> Result<(), Refusal> {
    let done = work::run_tasks(n, work::workers_for(bytes, 4 << 20), cancel, task);
    done.map_err(|e| if stop(cancel).is_err() { Refusal::Cancelled } else { Refusal::Words(e) })
}

impl Off {
    fn words(&self) -> String {
        if self.most == 0 {
            return "Every pixel is exactly as in the original: nothing is lost.".into();
        }
        let of = |n: u64| n as f64 / self.values as f64;
        format!(
            "The saved pixels are {:.2} levels from the original's on average (out of 255), {} at the most; {:.0}% of \
             the values changed.",
            of(self.total),
            self.most,
            of(self.changed) * 100.0
        )
    }
}

// ------------------------------------------------------------------- a PDF's page

/// The picture on the page of `pdf`, which `export` has written, as a file of its
/// own in `folder`: a JPEG, or without loss a PNG, whose pixels a page can hold as
/// they are. `turn`: how a JPEG put in as it was lies on the page (EXIF's number).
pub(super) fn page_of(folder: &Path, pdf: &Path, turn: u8, (w, h): (u32, u32)) -> io::Result<PathBuf> {
    let pdf = std::fs::read(pdf)?;
    let (text, data) = picture_in(&pdf).ok_or(io::ErrorKind::InvalidData)?;
    if !text.contains("/FlateDecode") {
        // (All that EXIF is to say: one entry, the turn.)
        const EXIF: &[u8] = b"\xFF\xE1\0\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0";
        let turned = [EXIF, &[turn, 0, 0, 0, 0, 0, 0, 0]].concat();
        let (start, rest) = data.split_at(data.len().min(2));
        return write(folder.join("page.jpg"), &[start, if turn > 1 { &turned } else { b"" }, rest]);
    }
    // (8 bits, three colours, the usual packing and filters.)
    let head = [&w.to_be_bytes()[..], &h.to_be_bytes(), &[8, 2, 0, 0, 0]].concat();
    let mut parts = vec![b"\x89PNG\r\n\x1a\n".to_vec()];
    for (tag, body) in [(b"IHDR", &head[..]), (b"IDAT", data), (b"IEND", b"")] {
        parts.push([&(body.len() as u32).to_be_bytes()[..], tag].concat());
        parts.push(png::crc32(tag, body).to_be_bytes().to_vec());
    }
    let [start, head_is, head_ends, data_is, data_ends, end_is, end_ends] = &parts[..] else { unreachable!() };
    write(folder.join("page.png"), &[start, head_is, &head, head_ends, data_is, data, data_ends, end_is, end_ends])
}

fn write(file: PathBuf, parts: &[&[u8]]) -> io::Result<PathBuf> {
    let mut out = std::fs::File::create(&file)?;
    parts.iter().try_for_each(|part| io::Write::write_all(&mut out, part))?;
    Ok(file)
}

/// What a one-page PDF says of its picture, and the picture's data.
fn picture_in(pdf: &[u8]) -> Option<(&str, &[u8])> {
    const STREAM: &[u8] = b">>\nstream\n";
    let find = |what: &[u8], from: usize| pdf[from..].windows(what.len()).position(|x| x == what).map(|at| from + at);
    let object = find(b"/Subtype /Image", 0)?;
    let from = find(STREAM, object)? + STREAM.len();
    let text = std::str::from_utf8(&pdf[object..from]).ok()?;
    // (How long it is the next object says.)
    let next = text.rsplit_once("/Length ")?.1.split(' ').next()?;
    let behind = format!("\nendstream\nendobj\n{next} 0 obj\n");
    let to = pdf.windows(behind.len()).rposition(|x| x == behind.as_bytes())?;
    Some((text, pdf.get(from..to)?))
}

// ---------------------------------------------------------------- where it is made

/// A folder that only this user can look into, and that goes with it.
struct Folder(PathBuf);

/// What the folders' names begin with.
const NAME: &str = "dfv-look-";

impl Folder {
    fn new() -> io::Result<Folder> {
        static LAST: AtomicU32 = AtomicU32::new(0);
        static LOOKED: AtomicBool = AtomicBool::new(false);
        let temp = os::dirs().map_or_else(std::env::temp_dir, |dirs| dirs.temp);
        if !LOOKED.swap(true, Ordering::Relaxed) {
            sweep(&temp);
        }
        #[allow(unused_mut)]
        let mut make = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
        loop {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |t| t.subsec_nanos());
            let n = LAST.fetch_add(1, Ordering::Relaxed);
            let folder = temp.join(format!("{NAME}{}-{n}-{now:x}", std::process::id()));
            match make.create(&folder) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                made => return made.map(|()| Folder(folder)),
            }
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // (Something that looks through new files may have one open for a moment.)
        for _ in 0..50 {
            match std::fs::remove_dir_all(&self.0) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(20)),
                _ => return,
            }
        }
    }
}

/// Take away what a program that was killed has left, a day later.
fn sweep(temp: &Path) {
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    let old = |e: &std::fs::DirEntry| {
        let age = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        e.file_name().to_string_lossy().starts_with(NAME) && age.is_some_and(|age| age > DAY)
    };
    for left in std::fs::read_dir(temp).into_iter().flatten().flatten().filter(old) {
        let _ = std::fs::remove_dir_all(left.path());
    }
}
