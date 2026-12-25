//! `convert` of many files into one folder (PHASE6_DESIGN 6.5). `args` reads
//! the command line into a `Batch`; the window's list of dropped files
//! (`viewer::tools::batch`) uses the same `work` and `Sum`.
//!
//! 1. What was given is looked through (`find`) and every picture gets the
//!    name it is to be saved under (`names`) before any is opened. It is
//!    written under a name of its own and put in place when it is whole.
//! 2. As many threads as there are cores to work with take the pictures, the
//!    most work first, so that at the end small ones fill the cores up. Each
//!    picture is converted as a single `convert` does it, by the same code.
//!    What it spreads over several cores goes to the process's one pool, which
//!    all share. (None of these threads is in the pool: what waits for the pool
//!    must stay out of it, `dfv_engine::work`.)
//! 3. Before a picture takes its memory it waits at the `gate` until there is
//!    room for it beside the others. What it takes is worked out from its
//!    header (`needs`), also where the file has to be decoded to be opened: it
//!    is only looked at first (`Store::look`). One that had too little because
//!    it shared is converted again by itself, so every picture comes out as it
//!    would alone.
//! 4. A picture that can't be converted is told, and the rest goes on.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use dfv_engine::export::extra::jxr;
use dfv_engine::export::geometry::is_level;
use dfv_engine::export::{self, formats, target, Lost, Why};
use dfv_engine::kinds::KINDS;
use dfv_engine::paths::{long_path, short_path};
use dfv_engine::png::png_decode_work;
use dfv_engine::rich::More;
use dfv_engine::{plain_words, worker_count, Budget, Decodes, Doing, Error, How, Kind, Look, Store};

use crate::args::{Colour, Convert};
use crate::cmd_convert::{self, convert, Done, OneOfMany};
use crate::cmd_decode::{cancel_asked, name_of};
use crate::find::{find, Left, Picture};
use crate::gate::{Gate, Share};
use crate::names::{numbered, Names, Place};
use crate::trace::Trace;
use crate::{console, files, json, words, EXIT_CANCELLED, EXIT_DONE, EXIT_FAILED, EXIT_NOT_YET, EXIT_USAGE};

/// `--if-exists`: what to do when a file of the new name is there already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IfExists {
    Skip,
    /// Save beside it: "name-2.png".
    Rename,
    /// The only one that may write over a source.
    Replace,
}

/// `convert <files or folders>... --to KEY --out FOLDER`.
#[derive(Clone, Debug, PartialEq)]
pub struct Batch {
    /// Files, folders, patterns and lists, as given.
    pub inputs: Vec<OsString>,
    pub out: OsString,
    /// Folders inside the folders too.
    pub recurse: bool,
    pub if_exists: IfExists,
    /// Tell of each picture in a line of JSON.
    pub json: bool,
    /// The options for each file; `format` is `--to`'s. Its `input` and
    /// `output` are filled in for each file in turn.
    pub each: Convert,
}

const MB: u64 = 1 << 20;

/// Pixels that keep one thread busy. Measured with 40 pictures of 0.4 to 11
/// megapixels to PNG on 28 threads (2026-12-21): 2 and 8 million took about a
/// tenth longer, 1 million a fifth.
const PIXELS_A_THREAD: u64 = 4_000_000;

/// The parts of a PC that big pictures take at a time. One big picture can't
/// fill many cores (a JPEG is unpacked by about four, a PNG made by all): 12 of
/// 36 and 45 megapixels to PNG on 28 threads took 1.29 s one at a time, 0.87 s
/// two, 0.74 s three, 0.67 s four and 0.68 s six, which holds 1.4 times the memory.
const BIG_AT_ONCE: usize = 4;

/// How often a person is told how far it is.
const TELL_EVERY: Duration = Duration::from_millis(100);

/// What converting a picture takes.
#[derive(Clone, Copy)]
struct Needs {
    share: Share,
    /// The threads it is converted on, and saved.
    threads: usize,
    saved_on: usize,
}

/// The threads that a picture of `px` pixels is worth, and those it counts for.
fn threads(px: u64, cores: usize) -> (usize, usize) {
    let worth = px.div_ceil(PIXELS_A_THREAD).clamp(1, cores as u64) as usize;
    (worth, worth.min(cores.div_ceil(BIG_AT_ONCE)))
}

/// What is known of a picture before its memory is taken.
struct Facts {
    width: u32,
    height: u32,
    /// What the reader takes besides the frame, once and for each of its tasks
    /// that a thread is at.
    decoder: u64,
    scratch: u64,
    tasks: u32,
    /// A PNG's takes more the more threads it is given.
    png: bool,
    /// Whether its colours may have to be brought to sRGB.
    colours: bool,
    /// Whether decoding it keeps several threads busy.
    spreads: bool,
    /// What there is of it beyond 8-bit RGB.
    more: Option<More>,
}

impl Facts {
    /// Of a picture that is open. It is decoded at the load.
    fn of(store: &Store) -> Facts {
        let h = store.header();
        let raw = h.width as u64 * h.height as u64 * 3;
        let decoder = match h.kind {
            Kind::Heif => raw * 2 + store.holds(),
            // (libjxl's: `dfv_engine`'s `jxl`.)
            Kind::JpegXl => raw * 5 + 110 * MB,
            _ => store.holds(),
        };
        // (One stored turned is decoded into a frame of its own first, which is
        // the scratch of most.)
        let scratch = store.scratch().min(1 << 40) as u64;
        let decoder = if h.turn > 1 && scratch < raw { decoder + raw } else { decoder };
        let (png, colours) = (matches!(h.kind, Kind::Png | Kind::Apng), h.icc.is_some());
        let (tasks, spreads) = (store.tasks(), store.spreads());
        Facts { width: h.width, height: h.height, decoder, scratch, tasks, png, colours, spreads, more: h.more }
    }

    /// Of one that has to be decoded to be opened. (Its colours aren't told, and
    /// what a pixel is only by the bytes that one takes besides its RGB.)
    fn before(d: &Decodes) -> Facts {
        let px = d.width as u64 * d.height as u64;
        let raw = px * 3;
        let more = |alpha, bits| Some(More { alpha, bits, brightened: false, measured: Some(false) });
        let more = match d.bytes.saturating_sub(raw) / px.max(1) {
            0..=3 => None,
            4 => more(true, 8),
            5..=6 => more(false, 16),
            7..=8 => more(true, 16),
            9..=12 => more(false, 32),
            _ => more(true, 32),
        };
        let decoder = d.bytes.saturating_sub(raw);
        let (scratch, tasks) = (d.scratch.min(1 << 40), d.tasks);
        Facts { width: d.width, height: d.height, decoder, scratch, tasks, png: false, colours: true, spreads: d.spreads, more }
    }
}

/// The cores there are for each of the `left` pictures that are still to be
/// converted, or begun: `How::cpus`. 0: this is the last, and has them all.
fn cpus(cores: usize, left: usize) -> usize {
    if left > 1 { (cores / left).max(1) } else { 0 }
}

/// What converting the picture of `f` as `c` says takes, on `cores` cores
/// or, when only `left` pictures are left, more of them than it is worth.
/// `many`: it is one of several. Measured from 1 to 45 megapixels on 1 to 28
/// threads (2026-12-21); rather more than less.
fn needs(c: &Convert, f: &Facts, cores: usize, left: usize, many: bool) -> Needs {
    let raw = f.width as u64 * f.height as u64 * 3;
    let (w, high) = c.size.unwrap_or(match c.box_ {
        Some([_, _, w, h]) => (w as u32, h as u32),
        None => (f.width, f.height),
    });
    let out = w as u64 * high as u64 * 3;
    let (worth, count) = threads(raw.max(out) / 3, cores);
    // (Its encoder's work is on the pool, which all share.)
    let count = if f.spreads { count } else { 1 };
    let threads = worth.max(cores / left.max(1));
    // (It is opened with two threads at least. A task of a TIFF holds a whole
    // strip or tile, however much larger than the task's own rows that is.)
    let opened = threads.max(2);
    let png = if f.png { (png_decode_work(opened) as u64).min(raw * 12 / 5) } else { 0 };
    let decoder = f.decoder + png + f.scratch * (opened as u64).min(f.tasks as u64);
    // Another picture made of it, and what the encoder takes.
    let made = if c.size.is_some() || c.box_.is_some() { out } else { 0 }
        + if f.colours && c.colour == Colour::Srgb { out } else { 0 };
    let fmt = formats::save(c.format).expect("looked up before any is opened");
    // (JPEG XR goes faster one picture to a thread, 16 of 18 megapixels in less than
    // half the time: PHASE6_DESIGN 5.3, note of the review of P6-F12.)
    let alone = if many && fmt.key == "jxr" { jxr::one_of_many(w.into(), high.into(), c.lossless, cpus(cores, left)) } else { None };
    let (saved_on, count) = if alone.is_some() { (1, 1) } else { (threads, count) };
    let working = alone.unwrap_or_else(|| fmt.working_memory_of(w.into(), high.into(), c.lossless, threads)) as u64;
    let encoder = match fmt.key {
        "jpeg" | "png" | "tiff" => (4 * MB + out / 8).min(24 * MB) + threads as u64 * (out / 4).min(6 * MB),
        _ => working,
    };
    // (WebP with loss is encoded while the picture is decoded: `follow` in the engine.)
    let both = if fmt.key == "webp" && !c.lossless && c.size.is_none() { decoder } else { 0 };
    let memory = raw + decoder.max(made + encoder + both) + 2 * MB;
    // The engine's own reckoning is higher; it wants to see that much and 10/6 of it.
    let sees = (raw * 4 / 3).max(raw + f.decoder + f.scratch).max(made + working + both);
    // With what the format keeps of it beyond 8-bit RGB. (If that can't be had
    // after all, it is saved without: there must be room for either.)
    let level = c.box_.is_none() || is_level(c.angle);
    let cropped = c.box_.map_or((f.width, f.height), |[_, _, w, h]| (w.ceil() as u32, h.ceil() as u32));
    let made = (c.size.is_some_and(|size| size != cropped) || !level).then_some((w, high));
    let rich = export::memory(f.more, (f.width, f.height), cropped, made, fmt, c.eight_bits);
    let rich = rich.map_or(0, |m| m.peak(fmt, c.lossless, threads));
    let (memory, sees) = (memory.max(rich + 2 * MB), sees.max(rich));
    Needs { share: Share { memory, sees: sees / 6 * 10 + MB, cores: count }, threads, saved_on }
}

/// A guess at the pixels in a file of `bytes` bytes, by its extension: what
/// decides who is first, before any file is opened.
fn pixels(path: &Path, bytes: u64) -> u64 {
    let ext = path.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy().to_lowercase()));
    let kind = KINDS.iter().find(|k| k.exts.contains(&ext.as_str())).map_or("", |k| k.key);
    let (times, by) = match kind {
        "webp" | "avif" | "heif" | "jpegxl" => (8, 1),
        "jpeg" | "jpegxr" => (4, 1),
        "raw" | "gif" => (1, 1),
        _ => (1, 2),
    };
    bytes.saturating_mul(times) / by
}

/// How the work on a picture ended, and where it is or should have been.
pub enum End {
    Done(Done, PathBuf),
    /// A file of its new name is there already.
    Skipped(PathBuf),
    /// It was stopped first.
    NotBegun,
}

impl End {
    /// `--json`'s word for it, what is known of it, and where it is; None: it was
    /// stopped, and nothing became of the picture.
    fn told(&self) -> Option<(&'static str, Option<&Done>, &Path)> {
        match self {
            End::NotBegun => None,
            End::Skipped(at) => Some(("skipped", None, at)),
            End::Done(d, _) if d.exit == EXIT_CANCELLED => None,
            End::Done(d, at) => Some((if d.saved.is_some() { "saved" } else { "failed" }, Some(d), at)),
        }
    }
}

struct Job<'a> {
    each: &'a Convert,
    pictures: &'a [Picture],
    names: &'a Names<'a>,
    /// The pictures' numbers, in the order they are begun.
    order: Vec<usize>,
    next: AtomicUsize,
    ended: AtomicUsize,
    cores: usize,
    stop: &'a AtomicI32,
    gate: Gate<'a>,
    /// The folders to save in that are there, and whether they took a picture;
    /// or why one can't be made.
    folders: Mutex<HashMap<PathBuf, Result<bool, String>>>,
    /// Told what became of each picture.
    tell: &'a (dyn Fn(usize, End) + Sync),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Job<'_> {
    /// One thread's work: the next picture, until there is none.
    fn work(&self) {
        while self.stop.load(Ordering::Acquire) == 0 {
            let turn = self.next.fetch_add(1, Ordering::Relaxed);
            let Some(&i) = self.order.get(turn) else { return };
            let part = target::part_path(self.names.place(i).path());
            let end = catch_unwind(AssertUnwindSafe(|| self.one(turn, i, &part))).unwrap_or_else(|_| {
                // (The writer's own removal of it may not have been reached.)
                let _ = files::remove(&part);
                End::Done(Done::failed(EXIT_FAILED, words::BROKE.into()), self.names.place(i).path().into())
            });
            self.ended.fetch_add(1, Ordering::Relaxed);
            (self.tell)(i, end);
        }
    }

    /// Convert picture `i`, written as `part`. `turn`: its place in the order.
    fn one(&self, turn: usize, i: usize, part: &Path) -> End {
        let p = &self.pictures[i];
        let couldnt_save = |to: &Path, e| {
            let said = words::couldnt_save(&name_of(to), &plain_words(&e, Doing::Save));
            End::Done(Done::failed(EXIT_FAILED, said), to.into())
        };
        let to = match self.names.ready(i) {
            Ok(Place::Save(to)) => to,
            Ok(Place::Taken(to)) => return End::Skipped(to),
            Err(e) => return couldnt_save(self.names.place(i).path(), e),
        };
        let folder = to.parent().unwrap_or(&to);
        let known = lock(&self.folders).get(folder).cloned();
        let known = known.unwrap_or_else(|| {
            let made = target::make_folder(folder).map(|()| false);
            lock(&self.folders).entry(folder.into()).or_insert(made).clone()
        });
        let tried = match known {
            Ok(tried) => tried,
            Err(why) => {
                let why = words::no_folder(&short_path(folder).to_string_lossy(), &why);
                return couldnt_save(&to, Error::value(why));
            }
        };
        let mut c = self.each.clone();
        (c.input, c.output) = (p.path.clone().into(), to.clone().into());

        let ram = self.gate.memory();
        let left = self.order.len() - self.ended.load(Ordering::Relaxed);
        let takes = |f: &Facts| needs(self.each, f, self.cores, left, self.order.len() > 1);
        let cpus = cpus(self.cores, left);
        let (mut opened, wants) = match Store::look_how(&p.path, Budget { ram, workers: 2 }, How { cpus, ..cmd_convert::opening(&c) }) {
            Ok(Look::Opened(store)) => {
                let wants = takes(&Facts::of(&store));
                (Some(*store).filter(|_| wants.threads <= 2), wants)
            }
            Ok(Look::Decodes(d)) => (None, takes(&Facts::before(&d))),
            Err(e) => return End::Done(Done::error(&e, Doing::Open, &name_of(&p.path)), to),
        };
        let mut share = wants.share;
        loop {
            let Some(pass) = self.gate.enter(turn, share) else { return End::NotBegun };
            c.testing.ram = Some(pass.memory);
            c.testing.workers = Some(wants.saved_on);
            // (One worker alone decodes some JPEGs a little differently, and no
            // single `convert` has fewer than two.)
            let budget = Budget { ram: pass.memory, workers: wants.threads.max(2) };
            let many = OneOfMany { part: part.into(), folder_tried: tried, beside: pass.beside, cpus, stop: self.stop };
            let done = convert(&c, budget, opened.take(), Some(many), None, &mut Trace::unread());
            if done.memory && share != Share::ALL {
                // It had less memory than there is: now by itself. (Of one that
                // was the first, others that came later may have taken it.)
                share = Share::ALL;
                continue;
            }
            drop(pass);
            if done.saved.is_none() {
                return End::Done(done, to);
            }
            if !tried {
                lock(&self.folders).insert(folder.into(), Ok(true));
            }
            return match self.names.put(i, part) {
                Ok(Place::Save(to)) => End::Done(done, to),
                Ok(Place::Taken(to)) => End::Skipped(to),
                Err(e) => couldnt_save(self.names.place(i).path(), e),
            };
        }
    }
}

/// Convert `pictures` as `each` says, on `cores` threads, and put them in their
/// `names`. `tell` hears of each once it is done with, from whatever thread that is.
/// Once `stop` is other than 0 no other is begun and those at work are given up;
/// what is saved by then stays, and nothing else is left. `held`: what this process
/// holds for other things (`Gate`).
pub fn work(each: &Convert, pictures: &[Picture], names: &Names, cores: usize, held: u64, stop: &AtomicI32, tell: &(dyn Fn(usize, End) + Sync)) {
    let mut order: Vec<usize> = Vec::new();
    for i in 0..pictures.len() {
        match names.place(i) {
            _ if stop.load(Ordering::Acquire) != 0 => break,
            Place::Save(_) => order.push(i),
            Place::Taken(at) => tell(i, End::Skipped(at)),
        }
    }
    order.sort_by_cached_key(|&i| std::cmp::Reverse(pixels(&pictures[i].path, pictures[i].bytes)));
    let job = Job {
        each,
        pictures,
        names,
        next: AtomicUsize::new(0),
        ended: AtomicUsize::new(0),
        cores,
        stop,
        gate: Gate::new(each.testing.ram, held, cores, stop),
        folders: Mutex::default(),
        tell,
        order,
    };
    #[cfg(unix)]
    dfv_engine::sys::keep_little((job.gate.memory() as f64 * dfv_engine::RAM_SHARE) as u64, cores.min(job.order.len()));
    std::thread::scope(|s| {
        // (One that can't be started: the others do its work.)
        for _ in 1..cores.min(job.order.len()) {
            let _ = std::thread::Builder::new().spawn_scoped(s, || job.work());
        }
        job.work();
    });
}

/// How far it is, for a person who looks on: a line that is written over and over.
struct Line {
    /// When it was last written, and how long it is; None: nobody looks on.
    shown: Option<(Instant, usize)>,
}

impl Line {
    /// Whether it is time for another.
    fn due(&self) -> bool {
        self.shown.is_some_and(|(at, _)| at.elapsed() >= TELL_EVERY)
    }

    /// Put `text` in the place of the last one.
    fn show(&mut self, text: &str) {
        if let Some((at, long)) = &mut self.shown {
            // (In one piece: `write!` gives the console each blank by itself, and
            // 30 of them took up to 0.7 s on a full PC, one write 0.06.)
            let _ = std::io::stderr().write_all(format!("\r{text:0$}\r", *long).as_bytes());
            (*at, *long) = (Instant::now(), text.chars().count());
        }
    }
}

/// What became of the pictures.
#[derive(Default)]
pub struct Sum {
    /// Those done with.
    pub ended: usize,
    pub saved: usize,
    /// Those of them that are saved with a number after their name.
    numbered: usize,
    skipped: usize,
    pub bytes: u64,
    /// What was lost of them, and of how many.
    lost: Vec<(Lost, usize)>,
    /// What is told of single ones, by their numbers.
    pub failed: Vec<(usize, String)>,
    pub warned: Vec<(usize, String)>,
}

impl Sum {
    /// Picture `i`, which is `path`, is done with. `ext`: that of the new files.
    pub fn add(&mut self, i: usize, path: &Path, ext: &str, end: End) {
        if end.told().is_none() {
            return;
        }
        self.ended += 1;
        match end {
            End::Done(Done { saved: Some(saved), warning, .. }, at) => {
                self.saved += 1;
                self.numbered += usize::from(at.file_name() != Some(&numbered(path, 1, ext)));
                self.bytes += saved.bytes;
                self.warned.extend(warning.map(|w| (i, w)));
                for lost in saved.lost {
                    // (What isn't right with one file is told with its name.)
                    if matches!(lost, Lost::Details(_, Why::Damaged, _) | Lost::Source) {
                        self.warned.push((i, lost.words()));
                        continue;
                    }
                    match self.lost.iter_mut().find_map(|(l, n)| l.with(lost).map(|both| (l, n, both))) {
                        Some((l, n, both)) => (*l, *n) = (both, *n + 1),
                        None => self.lost.push((lost, 1)),
                    }
                }
            }
            End::Done(d, _) => self.failed.push((i, d.said)),
            _ => self.skipped += 1,
        }
    }

    /// Those that are named, in the pictures' order: not in that they were done in.
    pub fn sort(&mut self) {
        self.warned.sort_by_key(|w| w.0);
        self.failed.sort_by_key(|f| f.0);
        self.lost.sort_by_key(|l| l.0);
    }

    /// What the new format couldn't hold of how many.
    pub fn losses(&self) -> impl Iterator<Item = String> + '_ {
        self.lost.iter().map(|&(lost, n)| words::note_lost_of_many(lost, n))
    }
}

/// What the command line says of them.
struct Told<'a> {
    pictures: &'a [Picture],
    json: bool,
    ext: &'static str,
    sum: Sum,
    line: Line,
}

impl Told<'_> {
    /// Picture `i` is done with.
    fn tell(&mut self, i: usize, end: End) {
        let Some((how, done, at)) = end.told() else { return };
        let path = &self.pictures[i].path;
        if self.json {
            let saved = done.and_then(|d| d.saved.as_ref());
            let number = |n: Option<u64>| n.map_or_else(|| "null".into(), |n| n.to_string());
            let mut o = json::Obj::new();
            o.put("in", json::path(path))
                .put("result", json::str(how))
                .put("out", json::path(at))
                .put("width", number(saved.map(|s| s.width.into())))
                .put("height", number(saved.map(|s| s.height.into())))
                .put("bytes", number(saved.map(|s| s.bytes)))
                .put("warning", json::opt_str(done.and_then(|d| d.warning.as_deref())))
                .put("lost", saved.map_or_else(|| "null".into(), |s| json::strs(s.lost.iter().map(Lost::words))))
                .put("error", json::opt_str(done.filter(|_| saved.is_none()).map(|d| d.said.as_str())));
            crate::say(&o.line());
        }
        self.sum.add(i, path, self.ext, end);
        if self.line.due() {
            self.line.show(&words::so_far(self.sum.ended, self.pictures.len(), self.sum.failed.len()));
        }
    }
}

/// Convert them all; a bad file is named and the rest goes on. Gives the exit
/// code: `EXIT_FAILED` when any failed, `EXIT_CANCELLED` after Ctrl+C.
pub fn run(batch: &Batch, trace: &mut Trace) -> i32 {
    let started = Instant::now();
    let out = PathBuf::from(&batch.out);
    if let Err((exit, said)) = refused(batch, &out) {
        crate::tell(&said);
        return exit;
    }
    console::join();
    let ext = formats::save(batch.each.format).expect("`refused` looked it up").ext;
    let mut line = Line { shown: (!batch.json && std::io::stderr().is_terminal()).then(|| (started, 0)) };
    let stop = console::cancel_flag();
    let found = find(&batch.inputs, batch.recurse, &out, stop, &mut |n| {
        if line.due() {
            line.show(&words::looking(n));
        }
    });
    let stopped = cancel_asked();
    let names = Names::new(&found.pictures, &out, ext, batch.if_exists);
    let told = Mutex::new(Told { pictures: &found.pictures, json: batch.json, ext, sum: Sum::default(), line });
    let cores = batch.each.testing.workers.unwrap_or_else(worker_count);
    work(&batch.each, &found.pictures, &names, cores, 0, stop, &|i, end| lock(&told).tell(i, end));

    let Told { mut sum, mut line, .. } = told.into_inner().unwrap_or_else(PoisonError::into_inner);
    let all = found.pictures.len();
    // (Stopped while it looked for them: how many there are isn't known.)
    let cancelled = cancel_asked() && (sum.ended < all || stopped);
    let failed = sum.failed.len() + found.failed.len();
    let exit = if cancelled {
        EXIT_CANCELLED
    } else if failed > 0 {
        EXIT_FAILED
    } else {
        EXIT_DONE
    };
    let seconds = started.elapsed().as_secs_f64();
    trace.set("out", json::path(&out));
    trace.set("fmt", json::str(batch.each.format));
    trace.set("threads", cores.to_string());
    trace.set("save_s", json::float(Some(seconds)));
    trace.set("bytes", sum.bytes.to_string());
    if batch.json {
        for (path, why) in &found.failed {
            told_apart(path, "failed", Some(why));
        }
        for (path, left) in &found.left_out {
            told_apart(path, left.key(), None);
        }
        let mut o = json::Obj::new();
        o.put("result", json::str(if cancelled { "cancelled" } else { "done" }))
            .put("saved", sum.saved.to_string())
            .put("failed", failed.to_string())
            .put("skipped", sum.skipped.to_string())
            .put("left_out", found.left_out.len().to_string())
            .put("not_begun", (all - sum.ended).to_string())
            .put("bytes", sum.bytes.to_string())
            .put("numbered", sum.numbered.to_string())
            .put("unfinished", names.unfinished.len().to_string())
            .put("seconds", json::ms(Some(seconds)))
            .put("exit", exit.to_string());
        crate::say(&o.line());
        return exit;
    }
    line.show("");
    let of = |i: usize, text: &str| words::of_picture(&found.pictures[i].path.to_string_lossy(), text);
    sum.sort();
    for (i, warning) in &sum.warned {
        crate::tell(&of(*i, &words::note(warning)));
    }
    sum.losses().for_each(|text| crate::tell(&text));
    for (left, paths) in Left::ALL.map(|l| (l, found.left_out.iter().filter(|(_, was)| *was == l).map(|(p, _)| p).collect::<Vec<_>>())) {
        if !paths.is_empty() {
            crate::tell(&words::left_out(left, &paths));
        }
    }
    if !names.unfinished.is_empty() {
        crate::tell(&words::unfinished(&names.unfinished.iter().collect::<Vec<_>>()));
    }
    for (path, why) in &found.failed {
        crate::tell(&words::of_picture(&path.to_string_lossy(), why));
    }
    for (i, said) in &sum.failed {
        crate::tell(&of(*i, said));
    }
    crate::say(&words::saved_many(sum.saved, &out.to_string_lossy(), sum.bytes, seconds));
    if sum.numbered > 0 && batch.if_exists == IfExists::Replace {
        crate::say(&words::numbered(sum.numbered));
    }
    if sum.skipped > 0 {
        crate::say(&words::skipped(sum.skipped));
    }
    if failed > 0 {
        crate::say(&words::failed(failed));
    }
    if cancelled {
        crate::tell(&if stopped { words::CANCELLED.into() } else { words::cancelled_many(all - sum.ended) });
    }
    exit
}

/// Why this can't be begun at all: the exit code and the words.
fn refused(batch: &Batch, out: &Path) -> Result<(), (i32, String)> {
    let there = std::fs::metadata(long_path(out));
    if there.as_ref().is_ok_and(|m| !m.is_dir()) {
        return Err((EXIT_USAGE, words::usage(&words::out_is_a_file(&out.to_string_lossy()))));
    }
    // `--out album.pdf`: one file of many pages (F15) isn't written yet.
    if let Some(f) = formats::format_for_path(out).filter(|_| there.is_err()) {
        return Err(match f.key {
            "pdf" | "tiff" => (EXIT_NOT_YET, words::not_yet("save several pictures as the pages of one file")),
            _ => (EXIT_USAGE, words::usage(&words::out_is_a_file(&out.to_string_lossy()))),
        });
    }
    cmd_convert::refused(&batch.each).map_or(Ok(()), Err)
}

/// A line of JSON about something that never was a picture to convert.
fn told_apart(path: &Path, how: &str, why: Option<&str>) {
    let mut o = json::Obj::new();
    o.put("in", json::path(path)).put("result", json::str(how)).put("error", json::opt_str(why));
    crate::say(&o.line());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{parse, Command};

    /// WebP with loss is made while the picture is read, so both take their memory
    /// at once. What `convert` took at most, in MB, on 2, 8 and 28 threads, five
    /// times each in a job object (P6-N4): never more than is told, and that not
    /// far off for a big one.
    #[test]
    fn webp_and_its_picture_are_told_together() {
        let words = ["convert", "in", "--to", "webp", "--out", "o"].map(OsString::from);
        let Ok(Command::Batch(batch)) = parse(words) else { panic!("not a batch") };
        for (width, height, png, decoder, took) in [
            (2400, 1600, true, 0, 34),
            (3264, 2448, true, 0, 121),
            (5202, 3464, true, 0, 198),
            // (JPEGs: what lies between the two stages, `Store::holds`.)
            (2400, 1600, false, 2400 * 512 * 3, 39),
            (15000, 600, false, 15008 * 512 * 3, 103),
            (5202, 3464, false, 5216 * 512 * 4, 160),
        ] {
            let facts = Facts { width, height, decoder, scratch: 0, tasks: 1, png, colours: false, spreads: true, more: None };
            for cores in [2, 8, 28] {
                let told = needs(&batch.each, &facts, cores, 1, false).share.memory / 1_000_000;
                let most = if width * height > 5_000_000 { took * 3 / 2 } else { took + 45 };
                assert!((took..most).contains(&told), "{width} x {height}, PNG {png}, on {cores}: {told} for {took}");
            }
        }
    }

    /// The cores that a JPEG XR counts for, and the threads it is saved on.
    #[test]
    fn a_jpeg_xr_among_others_is_saved_on_one_thread() {
        let of = |to: &str, more: &[&str], left, many| {
            let args = [&["convert", "a", "--to", to, "--out", "o"], more].concat();
            let Command::Batch(b) = parse(args.iter().map(OsString::from)).unwrap() else { panic!("{args:?}") };
            let f = Facts { width: 5202, height: 3464, decoder: 0, scratch: 0, tasks: 1, png: false, colours: false, spreads: true, more: None };
            let n = needs(&b.each, &f, 28, left, many);
            (n.share.cores, n.threads, n.saved_on)
        };
        let one = (1, 5, 1);
        for left in [16, 9, 2] {
            // (28 cores are fewer than two for each only of 15 pictures and more.)
            assert_eq!(of("jxr", &["--lossless"], left, true).2 == 1, left == 16 && worker_count() >= 12, "{left}");
            if cfg!(windows) {
                assert_eq!((of("jxr", &[], left, true).0, of("jxr", &[], left, true).2), (1, 1), "{left}");
            }
        }
        assert_eq!(of("jxr", &["--lossless"], 16, true), if worker_count() >= 12 { one } else { (5, 5, 5) });
        assert_eq!(of("jxr", &[], 1, false), (5, 28, 28), "alone");
        assert_eq!(of("png", &[], 16, true), (5, 5, 5));
        assert_eq!([cpus(28, 1), cpus(28, 2), cpus(28, 40), cpus(1, 2)], [0, 14, 1, 1]);
    }
}
