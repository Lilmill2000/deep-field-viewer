//! The port of `imaging.export_image` (PHASE2_DESIGN §4-6).
//!
//! - `formats`: the SaveFormat table and its rules;
//! - `colour_plan`: what to do about colour;
//! - `geometry`: where a crop comes from, and dfv_core's resample and turn;
//! - `target`: the target and `.part` rules;
//! - `png`: the PNG writer (P2-6);
//! - `jpeg`: the JPEG writer (P2-7);
//! - `tiff` and `lzw`: the TIFF writer (P2-8);
//! - `jxl`: the JPEG XL writer (P5-12);
//! - `webp`: the WebP writer (P5-10);
//! - `avif`: the AVIF writer (P5-11);
//! - `follow`: JPEG, TIFF, JPEG XL, WebP and AVIF written while the picture still loads (§6, P2-9);
//! - `extra`: the table of all save kinds, and the writers of the others;
//! - `details`: the EXIF, XMP and IPTC that each of them takes along;
//! - `keep`: memory that goes from one of many small pictures to the next;
//! - `made`: the pixels a writer is given when they aren't the picture's own;
//! - `rich`: a picture with transparency or more than 8 bits, and what of it a
//!   format doesn't keep;
//! - `parts` and `reduced`: a picture that is too big for the memory;
//! - `progress`: how far a save is; `anim`: several pictures in one file.
//!
//! `save` takes a picture from its file to the finished one: whoever saves
//! calls that. `export` is its second half, for a picture that is being loaded
//! or is held already: `export_image`'s decision tree (§4.2), step by step.
//! Which formats can be saved is `extra`'s table's business alone: a writer
//! that becomes READY there needs no change here (PHASE6_DESIGN 6.1).

pub mod anim;
pub mod colour_plan;
mod details;
pub mod extra;
mod follow;
pub mod formats;
pub mod geometry;
pub mod jpeg;
mod keep;
mod likely;
pub mod jxl;
pub mod lzw;
mod made;
pub mod pages;
mod parts;
pub mod piece;
pub mod png;
pub(crate) mod progress;
mod reduced;
mod rich;
mod shrunk;
pub mod target;
mod through;
pub mod tiff;
pub mod webp;
pub mod avif;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dfv_core::api::CoreError;

use crate::budget::{ram_for_an_open, Budget};
use crate::error::{Error, ErrorKind};
use crate::how::Count;
use crate::mapped::{is_lost, Mapped, Reading};
use crate::meta::Remove;
use crate::paths::{dirname, long_path};
use crate::sink::Frame;
use crate::sizeless;
use crate::sniff::Kind;
use crate::store::{Beside, Header, Status, Store};
use crate::sys::spare;
use crate::text::round_half_even;
use crate::work::{may_be_memory, with_threads};
use crate::{messages, sane_ppi, RAM_SHARE};

pub use colour_plan::Colour;
use colour_plan::{colour_plan, srgb_profile_bytes, Embed};
pub use details::places;
use details::Details;
use extra::{Colours, Page, Pixels};
use follow::Source;
use formats::{check_memory, check_size, SaveFormat};
use geometry::{axis_crop_pixels, is_level, View};
use jpeg::Stop;
pub use keep::give_back;
use made::{Made, Maker, Whole};
use progress::{Stage, Told};
pub use progress::Progress;
pub use rich::{keeps, keeps_line, loses, memory, Given, Lost, Memory, Why};
use webp::Tags;

/// The formats written by a file of their own here, from rows as they come
/// (`Job::write_rows`): from a picture that is still loading, or is too big
/// for the memory. The others' writers are in `extra`'s table.
pub const WRITERS: [&str; 6] = ["png", "jpeg", "tiff", "jxl", "webp", "avif"];

/// Python's refusal of a store whose load was called off part-way
/// (imaging.py:2505-2507).
pub const NOT_LOADED: &str =
    "This image was not loaded completely, so it can't be saved. Open it again and wait for loading to finish.";

/// What to save, and how: `export_image`'s arguments (§4.1).
#[derive(Clone, Debug)]
pub struct Request {
    pub fmt: &'static SaveFormat,
    /// None: `spec.quality or 90`.
    pub quality: Option<u8>,
    /// `quality` is the number other programs give the format's encoder, not one of
    /// DFV's scale: libwebp's, libheif's (AVIF), cjxl's, a hundred times jxrlib's level.
    /// (JPEG's is the same on both; a JPEG 2000 has only DFV's. No `quality`: the
    /// format's default, as ever.)
    pub own_quality: bool,
    pub lossless: bool,
    /// JPEG's chroma factors (hs, vs); (1, 1) for 4:4:4.
    pub subsampling: (u8, u8),
    /// (cx, cy, w, h) in source pixels; None: the whole picture.
    pub box_: Option<[f64; 4]>,
    pub out_size: Option<(u32, u32)>,
    /// Degrees that the box is turned by, clockwise. (Without a box: nothing.)
    pub angle: f64,
    /// None: the picture's own (`sane_ppi`), else 96.
    pub ppi: Option<f64>,
    pub colour: Colour,
    /// An sRGB picture carries the sRGB profile (588 bytes), or its source's. Off: none,
    /// which every reader takes for sRGB; only a TIFF's floats always have theirs, as
    /// readers would scale them without. Any other profile stays.
    pub tag: bool,
    pub linear: bool,
    /// The export's threads (`worker_count()`).
    pub threads: usize,
    /// The free memory the decisions see (`--test-ram`); None: `available_ram()`.
    pub ram: Option<u64>,
    /// Raw bytes from which TIFF is BigTIFF (`TIFF_CLASSIC_MAX`).
    pub bigtiff_from: u64,
    /// Encode while the picture loads (§6; P2-9).
    pub overlap: bool,
    /// Also write the pixels handed to the encoder here, as raw RGB.
    pub dump_pixels: Option<PathBuf>,
    /// One of many pictures (PHASE6_DESIGN 6.5): the file is written under this
    /// name (`target::part_path`'s) and left there, for the caller to put in
    /// its place. (What there is of the name `out` is the caller's affair.)
    pub part: Option<PathBuf>,
    /// The folder has just taken another file, so it isn't tried first.
    pub folder_tried: bool,
    /// One of many at the same time: when what the picture has beyond 8-bit RGB
    /// doesn't fit the memory it was given, it is refused (`ErrorKind::Memory`),
    /// for the caller to try again with more. Else it is saved without that.
    pub all_or_none: bool,
    /// 8 bits a channel, whatever more the picture has and the format keeps.
    /// (Its transparency is kept all the same.)
    pub eight_bits: bool,
    /// What not to keep of the picture's EXIF, XMP and IPTC (`details`).
    pub remove: Remove,
    /// Told how far it is, for whoever looks on.
    pub progress: Option<Arc<Progress>>,
    /// Have libwebp refuse the picture (`--test-webp-refuse`).
    pub webp_refuse: bool,
    /// It becomes a page of this file (`pages` sets it).
    pub into: Option<pages::Into>,
    /// The file is put here, and none is made: for a format that isn't one of `WRITERS`,
    /// with a `part` whose name nothing has.
    pub in_memory: Option<Arc<Mutex<Vec<u8>>>>,
}

impl Request {
    /// The whole picture as it is, in format `fmt`: the start for
    /// `Request { .. }`.
    pub fn new(fmt: &'static SaveFormat) -> Request {
        Request {
            fmt,
            quality: None,
            own_quality: false,
            lossless: false,
            subsampling: (1, 1),
            box_: None,
            out_size: None,
            angle: 0.0,
            ppi: None,
            colour: Colour::Auto,
            tag: true,
            linear: false,
            threads: crate::worker_count(),
            ram: None,
            bigtiff_from: formats::TIFF_CLASSIC_MAX,
            overlap: true,
            dump_pixels: None,
            part: None,
            folder_tried: false,
            all_or_none: false,
            eight_bits: false,
            remove: Remove::default(),
            progress: None,
            webp_refuse: false,
            into: None,
            in_memory: None,
        }
    }

    /// Something asked for that the format has no such thing as, in words: a
    /// person who asks is told, not left to find out. (`save` itself takes what
    /// there is: a window's panel hands over all it has.)
    pub fn no_such_thing(&self) -> Option<String> {
        let (fmt, name) = (self.fmt, self.fmt.name());
        let keeps = extra::of(fmt.key)?.keeps;
        if self.lossless && !fmt.lossless && fmt.quality != 0 {
            Some(format!("{name} can't be saved without loss"))
        } else if self.lossless && keeps.colours != Colours::All {
            let which = match keeps.colours {
                Colours::Palette => "256 colours",
                Colours::Grey => "shades of grey",
                _ => "black and white",
            };
            Some(format!("{name} can't be saved without loss: it has only {which}"))
        } else if self.quality.is_some() && fmt.quality == 0 {
            Some(format!("{name} has no quality to choose"))
        } else if self.subsampling != (1, 1) && fmt.key != "jpeg" {
            Some(format!("{name} has no colour subsampling to choose (JPEG has)"))
        } else if self.ppi.is_some() && !keeps.ppi {
            Some(format!("{name} can't hold a resolution (PPI)"))
        } else {
            None
        }
    }

    /// Asked for, and the format has it.
    fn lossless(&self) -> bool {
        self.lossless && self.fmt.lossless
    }

    /// `spec.quality or 90` unless asked for (save_array clamps it to 1..100).
    fn quality(&self) -> i64 {
        self.quality.map_or(if self.fmt.quality != 0 { self.fmt.quality as i64 } else { 90 }, i64::from)
    }

    /// Whether that is the encoder's own number: the default isn't.
    fn own_quality(&self) -> bool {
        self.own_quality && self.quality.is_some()
    }
}

/// Where the pixels came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Road {
    /// The whole picture, held in memory.
    #[default]
    Memory,
    /// The same in a scratch file: it is too big for the memory.
    Scratch,
    /// Its file, a few rows at a time, for the same reason.
    Parts,
    /// None were needed: the file's own data was put in the new one.
    AsItIs,
    /// The whole picture with its transparency and all its bits, in memory
    /// (`rich`).
    Rich,
}

/// How long each part of the export took, in ms (for `--trace`).
#[derive(Clone, Debug, Default)]
pub struct Phases {
    pub road: Road,
    /// How many times a JPEG was read that was coded while it was read, and what the pieces said that its tables
    /// are made of (P6-R5o).
    pub reads: u32,
    pub pieces: Option<String>,
    /// Waiting for rows: for the load to end, or (following it, §6) for
    /// the rows of the next strip.
    pub wait_ms: Option<f64>,
    /// Counting the JPEG's symbols (following the load: from the first
    /// strip that could be counted to the tables).
    pub count_ms: Option<f64>,
    /// When the first strip was handed to the JPEG counter.
    pub count_start: Option<Instant>,
    /// Whether the encode followed the load (§6) and kept what it made.
    pub followed: bool,
    /// Whether it followed the load, but a road then drew rows it had read
    /// again, so the file was written again from the finished frame.
    pub redone: bool,
    pub resample_ms: Option<f64>,
    pub colour_ms: Option<f64>,
    pub encode_ms: Option<f64>,
    pub replace_ms: Option<f64>,
}

/// What was written: `export_image`'s dict (imaging.py:2562-2571).
#[derive(Clone, Debug)]
pub struct Saved {
    /// The output as given.
    pub path: PathBuf,
    /// The size of the picture in the file (of an icon the largest).
    pub width: u32,
    pub height: u32,
    pub ppi: f64,
    /// The finished file's size.
    pub bytes: u64,
    /// From the end of the load to the file in place (what the window,
    /// which saves a loaded picture, measures).
    pub seconds: f64,
    /// "dfv_core", or None when the pixels are the source's own.
    pub resampler: Option<&'static str>,
    /// colour_plan's note.
    pub colour: String,
    /// The picture was held in memory (`Road::Memory`, `Rich`).
    pub from_ram: bool,
    /// The format's label.
    pub format: &'static str,
    /// What the file doesn't have of the picture, for whoever is to be told.
    pub lost: Vec<Lost>,
    /// How many pictures are in it: an animation's frames, or pages.
    pub pictures: u32,
    pub phases: Phases,
}

/// What the engine doesn't do yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotYet {
    /// No writer for this format.
    Format(&'static str),
}

/// Why nothing was saved.
#[derive(Debug)]
pub enum Refusal {
    /// The load's error (`store.error`): "Couldn't read".
    Load(Error),
    /// Python's own refusal: `plain_words(e, Save)` tells it.
    Words(Error),
    NotYet(NotYet),
    Cancelled,
}

fn cancelled(cancel: &AtomicI32) -> bool {
    cancel.load(Ordering::Acquire) != 0
}

/// `save`, which stops when `cancel` isn't 0: in words when it was stopped
/// because the memory ran out (`sys::spare`).
pub fn or_no_memory<T>(cancel: &AtomicI32, save: impl FnOnce() -> Result<T, Refusal>) -> Result<T, Refusal> {
    let (work, before) = (spare::Work::on(cancel), spare::times());
    let no_memory = || Err(Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE)));
    let saved = with_threads(save).unwrap_or_else(no_memory);
    // (Whoever is next, or this one again, is to have all there is.)
    if spare::times() != before || saved.as_ref().is_err_and(is_memory) {
        keep::give_back();
    }
    match saved {
        Err(Refusal::Load(e)) if may_be_memory(&e, before) => Err(Refusal::Load(Error::memory(messages::NO_MEMORY_READ))),
        Err(Refusal::Words(e)) if may_be_memory(&e, before) => no_memory(),
        Err(Refusal::Cancelled) if work.starved() => no_memory(),
        saved => saved,
    }
}

/// Whether nothing was saved for want of memory.
fn is_memory(refusal: &Refusal) -> bool {
    matches!(refusal, Refusal::Load(e) | Refusal::Words(e) if e.kind == ErrorKind::Memory)
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// A dfv_core refusal of a resample.
fn resample_refused(e: CoreError, cancel: &AtomicI32) -> Refusal {
    if e.code == dfv_core::CANCELLED || cancelled(cancel) {
        Refusal::Cancelled
    } else if e.code == dfv_core::ERR_MEMORY {
        Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE))
    } else {
        Refusal::Words(Error::internal(e.message))
    }
}

/// What a stop of the writer of `key`, one of `WRITERS`, comes to.
fn refusal(key: &str, stop: Stop, cancel: &AtomicI32) -> Refusal {
    match key {
        "png" => png::refused(stop, cancel),
        "tiff" => tiff::refusal(stop, cancel),
        _ => jpeg::refusal(stop, cancel),
    }
}

/// Wait for the load (`while not store.done.wait(0.1)`), passing a cancel on
/// to it; then Python's checks of the store (imaging.py:2496-2507).
fn wait_for_load(store: &Store, cancel: &AtomicI32, stage: Stage) -> Result<(), Refusal> {
    let status = store.status();
    let loading = Loading::new(store, stage);
    // (Where somebody looks on: Windows sleeps to the ms, but waits to 16 of them.)
    let tick = || match stage.watched() {
        true => std::thread::sleep(Duration::from_micros(500)),
        false => drop(status.wait_timeout(Duration::from_millis(10))),
    };
    while !status.done() {
        tick();
        if cancelled(cancel) {
            status.cancel();
        }
        loading.tell();
    }
    if cancelled(cancel) {
        return Err(Refusal::Cancelled);
    }
    if let Some(e) = status.error() {
        return Err(Refusal::Load(e));
    }
    if status.bands_left() != 0 {
        if status.cancelled() {
            return Err(Refusal::Cancelled);
        }
        return Err(Refusal::Words(Error::value(NOT_LOADED)));
    }
    Ok(())
}

/// The bar while a picture loads.
struct Loading<'a> {
    status: &'a Status,
    stage: Stage<'a>,
    begun: Instant,
    /// The seconds it is likely to take.
    long: f64,
}

impl<'a> Loading<'a> {
    fn new(store: &'a Store, stage: Stage<'a>) -> Loading<'a> {
        Loading { status: store.status(), stage, begun: Instant::now(), long: 0.2 + loading_work(store.header()) / 1e9 }
    }

    /// Tell how far it is. A decoder that gives its rows all at once can't say:
    /// the bar goes on ever more slowly by the time that has gone by.
    fn tell(&self) {
        let guess = 1.0 - (-self.begun.elapsed().as_secs_f64() / self.long).exp();
        self.stage.follow(self.status.progress().max(0.8 * guess));
    }
}

// What the parts of a save take, in ns for one thread, roughly: how the bar is
// shared out between them. (As measured on photos, 2026-12-22.)

fn loading_work(h: &Header) -> f64 {
    let each = match h.kind {
        Kind::Tiff | Kind::Bmp | Kind::Fits => 3.0,
        Kind::Raw | Kind::Heif | Kind::JpegXl => 60.0,
        _ => 12.0,
    };
    each * h.width as f64 * h.height as f64
}

fn writing_work(key: &str, lossless: bool, pixels: f64) -> f64 {
    let each = match (key, lossless) {
        ("jpeg" | "hdr" | "psd" | "pcx" | "sgi" | "wbmp" | "xbm", _) | ("pdf", false) => 12.0,
        ("png" | "exr" | "xpm", _) | ("pdf", true) => 60.0,
        ("tiff", _) => 25.0,
        ("jxr", _) => 45.0,
        ("jxl" | "webp" | "avif" | "gif" | "jp2" | "heic", _) => 150.0,
        _ => 3.0,
    };
    each * pixels
}

/// How much of the work of `req` the rest of the load is.
fn loading_share(store: &Store, req: &Request) -> f64 {
    let h = store.header();
    let loading = if store.status().done() { 0.0 } else { loading_work(h) };
    let (wide, high) = req.out_size.unwrap_or((h.width, h.height));
    loading / (loading + writing_work(req.fmt.key, req.lossless(), wide as f64 * high as f64))
}

/// Write the pixels handed to the encoder as raw RGB rows (`--test-dump-pixels`).
fn dump(path: &Path, v: &View) -> Result<(), Refusal> {
    let write = || -> std::io::Result<()> {
        let mut f = std::io::BufWriter::new(std::fs::File::create(long_path(path))?);
        for y in 0..v.h as usize {
            let at = y * v.stride;
            f.write_all(&v.data[at..at + v.w as usize * 3])?;
        }
        f.flush()
    };
    write().map_err(|e| Refusal::Words(Error::new(ErrorKind::Os, format!("--test-dump-pixels: {e}"))))
}

/// Everything about one export that the steps share.
struct Job<'a> {
    req: &'a Request,
    out: &'a Path,
    part: Part,
    out_w: u32,
    out_h: u32,
    ppi: f64,
    quality: i64,
    own_quality: bool,
    lossless: bool,
    embed: Option<&'a [u8]>,
    note: String,
    threads: usize,
    /// The memory the writer may take beside the pixels (JPEG XL's asks).
    most: u64,
    cancel: &'a AtomicI32,
    started: Instant,
    lost: Vec<Lost>,
    details: Details,
    /// Where a pointer made of a pointer points (`ico::point`).
    hot_spot: Option<[f64; 2]>,
    phases: Phases,
}

/// The `.part` file of a save, which none of its ends leaves: whoever writes it
/// takes it away when that fails, and this when it unwinds.
struct Part(PathBuf);

impl std::ops::Deref for Part {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if std::thread::panicking() {
            target::remove(self);
        }
    }
}

impl<'a> Job<'a> {
    fn new(store: &Store, req: &'a Request, out: &'a Path, s: &Steps<'a>, cancel: &'a AtomicI32) -> Result<Job<'a>, Refusal> {
        let started = Instant::now();
        let mut lost = s.lost.clone();
        let details = Details::of(store, req, s, &mut lost)?;
        let hot_spot = if req.fmt.key == "cur" { extra::ico::hot_spot(store.header(), s.b, s.angle) } else { None };
        Ok(Job { started, lost, hot_spot, ..Job::with(details, req, out, s, cancel) })
    }

    /// `new` with these details, and nothing told of any.
    fn with(details: Details, req: &'a Request, out: &'a Path, s: &Steps<'a>, cancel: &'a AtomicI32) -> Job<'a> {
        Job {
            ppi: details.ppi,
            details,
            req,
            out,
            part: Part(s.part.clone()),
            out_w: s.out_w,
            out_h: s.out_h,
            quality: req.quality(),
            own_quality: req.own_quality(),
            lossless: req.lossless(),
            embed: s.embed,
            note: s.note.clone(),
            threads: req.threads.max(1),
            most: s.free,
            cancel,
            started: Instant::now(),
            lost: Vec::new(),
            hot_spot: None,
            phases: Phases::default(),
        }
    }

    /// `save_pixels`: hand the pixels to the format's writer, which writes
    /// the `.part` file and removes it on any failure.
    fn save_pixels(&mut self, pixels: &View, stage: Stage) -> Result<(), Refusal> {
        if let Some(path) = &self.req.dump_pixels {
            dump(path, pixels)?;
        }
        let key = self.req.fmt.key;
        let told = |x| stage.at(x);
        if WRITERS.contains(&key) {
            return self.write_rows(pixels, &told).map_err(|stop| refusal(key, stop, self.cancel));
        }
        let t = Instant::now();
        let high = pixels.h.max(1) as f64;
        let page = Page {
            pixels: Pixels::Plain(*pixels),
            icc: self.embed,
            ppi: self.ppi,
            quality: self.quality,
            own_quality: self.own_quality,
            lossless: self.lossless,
            meta: &self.details.meta,
            threads: self.threads,
            cancel: self.cancel,
            rows_done: &|rows| told(rows as f64 / high),
        };
        let r = match &self.req.into {
            Some(into) => into.page(&page),
            None => self.write_page(&page),
        };
        if key == "jxr" && r.is_ok() && self.embed.is_some() && !extra::jxr::tagged(&self.part) {
            self.note = extra::jxr::words_without_profile(&self.note, false);
        }
        self.phases.encode_ms = Some(ms_since(t));
        r
    }

    /// A writer that is none of `WRITERS` writes `page`: the `.part` file, or `in_memory`.
    fn write_page(&self, page: &Page) -> Result<(), Refusal> {
        let key = self.req.fmt.key;
        match &self.req.in_memory {
            Some(held) => extra::save_in_memory(held, key, page),
            None => extra::save(&self.part, key, page),
        }
    }

    /// One of `WRITERS` writes the `.part` file from rows as they come. Nothing
    /// is left of it after any stop.
    fn write_rows(&mut self, rows: &dyn Source, told: Told) -> Result<(), Stop> {
        let t = Instant::now();
        let details = &self.details.bytes[..];
        let r = match self.req.fmt.key {
            "png" => png::write_from(&self.part, rows, self.embed, self.ppi, details, self.threads, self.cancel, told).map(drop),
            "jpeg" => {
                let mut times = jpeg::Times::default();
                let (hs, vs) = self.req.subsampling;
                let r = jpeg::write_from(
                    &self.part,
                    rows,
                    self.quality,
                    (hs as u32, vs as u32),
                    self.embed,
                    self.ppi,
                    details,
                    self.threads,
                    self.cancel,
                    &mut times,
                    told,
                );
                self.phases.count_ms = times.count_ms;
                self.phases.count_start = times.count_start;
                r.map(drop)
            }
            "tiff" if self.req.into.is_some() => {
                let into = self.req.into.as_ref().expect("asked just now");
                into.tiff(rows, self.embed, self.ppi, &self.details.meta, self.threads, self.cancel, told)
            }
            "tiff" => {
                let meta = &self.details.meta;
                let options = tiff::options(rows.width(), rows.height(), self.req.bigtiff_from, meta, rows.shape());
                tiff::write_from(&self.part, rows, self.embed, self.ppi, meta, self.threads, &options, self.cancel, told).map(drop)
            }
            "jxl" => {
                let settings = jxl::Settings::asked(self.quality, self.own_quality, self.lossless);
                jxl::write_from(&self.part, rows, settings, details, self.threads, self.most, self.cancel, told)
            }
            "webp" => {
                let settings = webp::Settings { refuse: self.req.webp_refuse, ..webp::Settings::asked(self.quality, self.own_quality, self.lossless) };
                webp::write_from(&self.part, rows, settings, Tags { icc: self.embed, ppi: self.ppi, meta: &self.details.meta }, self.threads, self.cancel, told)
            }
            "avif" => {
                let settings = avif::Settings::asked(self.quality, self.own_quality, self.lossless);
                avif::write_from(&self.part, rows, settings, Tags { icc: self.embed, ppi: self.ppi, meta: &self.details.meta }, self.threads, self.cancel, told)
            }
            key => Err(Stop::Words(Error::internal(format!("{key} isn't written from rows as they come")))),
        };
        self.phases.encode_ms = Some(ms_since(t));
        r
    }

    /// `finish(resampler)`: on cancel, remove the part; else put it in place.
    fn finish(mut self, resampler: Option<&'static str>) -> Result<Saved, Refusal> {
        if cancelled(self.cancel) {
            target::remove(&self.part);
            return Err(Refusal::Cancelled);
        }
        if let Some(e) = self.hot_spot.and_then(|at| extra::ico::point(&self.part, at, [self.out_w, self.out_h]).err()) {
            target::remove(&self.part);
            return Err(extra::io_refusal(e));
        }
        let at: &Path = if self.req.part.is_some() {
            &self.part
        } else {
            let t = Instant::now();
            target::replace(&self.part, self.out).map_err(Refusal::Words)?;
            self.phases.replace_ms = Some(ms_since(t));
            self.out
        };
        if let Some(progress) = &self.req.progress {
            progress.finish();
        }
        let bytes = std::fs::metadata(long_path(at)).map(|m| m.len()).unwrap_or(0);
        let (width, height) = match extra::icon_side(self.req.fmt.key, self.out_w, self.out_h) {
            Some(side) => (side, side),
            None => (self.out_w, self.out_h),
        };
        Ok(Saved {
            path: at.to_path_buf(),
            width,
            height,
            ppi: self.ppi,
            bytes,
            seconds: self.started.elapsed().as_secs_f64(),
            resampler,
            colour: self.note,
            from_ram: matches!(self.phases.road, Road::Memory | Road::Rich),
            format: self.req.fmt.label,
            lost: self.lost,
            pictures: 1,
            phases: self.phases,
        })
    }
}

/// Steps 3 to 8 of the decision tree: what the header and the request
/// decide, before any pixel is read. `ram`: the free memory the decisions see
/// (None: what is free now).
struct Steps<'a> {
    header: &'a Header,
    icc: Option<&'a [u8]>,
    /// (cx, cy, w, h) and the angle.
    b: [f64; 4],
    angle: f64,
    out_w: u32,
    out_h: u32,
    ppi: f64,
    embed: Option<&'a [u8]>,
    /// No profile says what the numbers in the new file are, and nothing else
    /// does: a TIFF's floats that stay as they are.
    untold: bool,
    convert: bool,
    note: String,
    part: PathBuf,
    /// Bytes of the finished pixels, and what their writer takes beside them on
    /// the threads asked for.
    raw: u64,
    working: f64,
    /// The free memory.
    free: u64,
    lost: Vec<Lost>,
}

impl Steps<'_> {
    /// How much of the free memory may be used.
    fn room(&self) -> f64 {
        self.free as f64 * RAM_SHARE
    }

    /// Whether all of the picture is saved, as it lies.
    fn whole(&self, h: &Header) -> bool {
        is_level(self.angle) && axis_crop_pixels(self.b, h.width, h.height) == (0, 0, h.width, h.height)
    }
}

/// The box and the angle of `req`, and the size of the picture it asks for of
/// one of `h`'s: refused in words when the format can't hold that.
fn asked_for(h: &Header, req: &Request) -> Result<([f64; 4], f64, u32, u32), Refusal> {
    let (sw, sh) = (h.width as f64, h.height as f64);
    let (b, angle) = match req.box_ {
        Some(b) => (b, req.angle),
        None => ([sw / 2.0, sh / 2.0, sw, sh], 0.0),
    };
    let (w, h) = match req.out_size {
        Some(size) => size,
        None => (round_half_even(b[2]).max(0.0) as u32, round_half_even(b[3]).max(0.0) as u32),
    };
    check_size(req.fmt, w as u64, h as u64, Some(req.lossless())).map_err(Refusal::Words)?;
    if w == 0 || h == 0 {
        return Err(Refusal::Words(Error::value(messages::NOTHING_TO_SAVE)));
    }
    Ok((b, angle, w, h))
}

/// `reading`: the file the pixels are read from while the new one is written.
fn steps<'a>(h: &'a Header, req: &Request, out: &Path, ram: Option<u64>, reading: Option<&Path>) -> Result<Steps<'a>, Refusal> {
    let (spec, lossless) = (req.fmt, req.lossless());

    // 3. The picture's profile (vips_image sets it when there is one).
    let icc = h.icc.as_deref().filter(|i| !i.is_empty());

    // 4. Box and size.
    let (b, angle, out_w, out_h) = asked_for(h, req)?;

    // 5. ppi. (One that only the picture's EXIF says: `Details::of`.)
    let ppi = req.ppi.unwrap_or_else(|| h.ppi.and_then(sane_ppi).unwrap_or(96.0));

    // 6. Colour.
    let mut plan = colour_plan(icc, req.colour, spec, h.grey, lossless).map_err(unsaved)?;
    if !req.tag && !rich::floats(h, req) {
        plan = plan.untagged(icc).map_err(unsaved)?;
    }
    let embed: Option<&[u8]> = match plan.embed {
        Embed::Nothing => None,
        Embed::Srgb => Some(srgb_profile_bytes()),
        Embed::Source => icc,
    };

    // 7. The part file, memory.
    let out_file = long_path(out);
    let part = req.part.as_deref().map_or_else(|| target::part_path(&out_file), long_path);
    let raw = out_w as u64 * out_h as u64 * 3;
    let working = spec.working_memory_of(out_w.into(), out_h.into(), lossless, req.threads.max(1));

    // 8. Better to hear now that the file can't go there than after a long
    // encode.
    if req.part.is_none() || reading.is_some() {
        target::check_there(out, reading).map_err(Refusal::Words)?;
    }
    if req.in_memory.is_none() {
        target::check_folder(out, req.folder_tried).map_err(Refusal::Words)?;
    }

    let free = ram.unwrap_or_else(ram_for_an_open);
    // (On the plain road.)
    let lost = rich::lost(h, spec, req.eight_bits, None);
    Ok(Steps { header: h, lost, icc, b, angle, out_w, out_h, ppi, embed, untold: false, convert: plan.convert, note: plan.note, part, raw, working, free })
}

/// Save the picture that `store` opened as `req` says: from its file, or with
/// its pixels, whichever is the shortest way there. For one that is too big for
/// the memory it is opened with `Store::open_to_save`.
pub fn save(store: &Arc<Store>, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    or_no_memory(cancel, || save_opened(store, req, out, cancel))
}

fn save_opened(store: &Arc<Store>, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    written(req.fmt)?;
    let h = store.header();
    if !loaded_here(h, req) || !keep::room() {
        keep::give_back();
    }
    keeps_pictures(h, req, out, cancel)?;
    if h.sizeless.is_some() {
        let (store, req) = redrawn(store, req)?;
        return save(&store, &req, out, cancel);
    }
    if h.top > 0 {
        return reduced::save(store, req, out, cancel);
    }
    // (Before a long load.)
    asked_for(h, req)?;
    store.scratch_beside(dirname(&long_path(out)));
    let mut short = false;
    if let Some(saved) = rich::save(store, false, req, out, cancel, None, &mut short) {
        return saved;
    }
    whole_or_by_parts(store, req, out, cancel).map(|saved| rich::told_why(saved, h, req, short))
}

/// Whether the disk has room for the file `out` too, once the scratch file of the
/// picture is there: a quarter of its pixels, more than JPEGs of photos take.
fn room_beside(h: &Header, out: &Path) -> bool {
    let pixels = h.width as u64 * h.height as u64 * 3;
    // (Windows sets the scratch file's room aside at once, the others as it fills.)
    let need = pixels / 4 + if cfg!(windows) { 0 } else { pixels };
    crate::sys::disk_left(&dirname(&long_path(out))).is_none_or(|left| left >= need)
}

/// `save` on the plain road.
fn whole_or_by_parts(store: &Arc<Store>, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    let h = store.header();
    if let Some(saved) = through::save(store, req, out, cancel) {
        return saved;
    }
    // (A frame that is the file itself won't do when another takes its place.)
    let over = store.on_disk() && target::same_file(out, &h.path).map_err(Refusal::Words)?;
    // A JPEG's writer goes over the picture twice, first for its tables: from a scratch
    // file, where that takes less time than its rows do again, and if there is room.
    let twice = req.fmt.key == "jpeg" && req.out_size.is_none() && is_level(req.angle);
    let spilled = store.on_disk() && twice && store.dear() && !reduced::small_part(h, req);
    let frame = if spilled { store.frame_to_save(over).ok().filter(|_| room_beside(h, out)) } else { None };
    if frame.is_none() && (store.on_disk() || reduced::small_part(h, req)) {
        if let Some(saved) = reduced::by_parts(store, req, out, cancel) {
            return saved;
        }
    }
    // (A store is loaded once. Its state says "loaded" for good, so a second save would
    // take the new, black frame for the picture.)
    if store.was_loaded() {
        let again = store.again_to_save(Budget { ram: req.ram.unwrap_or_else(ram_for_an_open), workers: req.threads.max(2) });
        return whole_or_by_parts(&Arc::new(again.map_err(Refusal::Load)?), req, out, cancel);
    }
    // (A small one of many, each on a core of its own, is loaded here: other threads would
    // only wait for each other. A cancel is seen once it is loaded, so this is for kinds
    // that take little time.)
    if loaded_here(h, req) && frame.is_none() && !store.on_disk() && !cancelled(cancel) {
        let frame = Arc::new(keep::frame(h.width, h.height).map_err(Refusal::Load)?);
        let _ = store.load(&*frame);
        return plain(store, &frame, req, out, cancel);
    }
    let frame = Arc::new(match frame {
        Some(frame) => frame,
        None => store.frame_to_save(over).map_err(Refusal::Load)?,
    });
    let loading = Arc::clone(store).start(Arc::clone(&frame));
    let saved = plain(store, &frame, req, out, cancel);
    let _ = loading.join();
    saved
}

/// Pixels of a picture that a cancel waits for: less than a tenth of a second.
const LOADED_HERE: u64 = 4 << 20;

/// Whether it is loaded on the thread that saves it (`whole_or_by_parts`).
fn loaded_here(h: &Header, req: &Request) -> bool {
    let soon = matches!(h.kind, Kind::Jpeg | Kind::Png | Kind::Bmp) && h.width as u64 * h.height as u64 <= LOADED_HERE;
    req.threads == 1 && soon
}

/// What `req` asks for of a picture without pixels that is held as it is shown
/// (`Header::sizeless`), opened again to be drawn at the size it is saved at; and
/// `req` of that.
fn redrawn(store: &Store, req: &Request) -> Result<(Arc<Store>, Request), Refusal> {
    let h = store.header();
    let (b, angle, w, h_) = asked_for(h, req)?;
    let budget = Budget { ram: req.ram.unwrap_or_else(ram_for_an_open), workers: req.threads.max(2) };
    let mut req = Request { out_size: Some((w, h_)), ..req.clone() };
    let again = match sizeless::to_save(h, b, angle, (w, h_)) {
        Some((mut how, box_)) => {
            // (Its own size is the one its reader opens it at.)
            how.size = how.size.filter(|size| how.part.is_some() || *size != (h.width, h.height));
            req.box_ = box_;
            store.again(budget, how)
        }
        None => store.again_to_save(budget),
    };
    Ok((Arc::new(again.map_err(Refusal::Load)?), req))
}

/// Whether this format's writer is built.
fn written(fmt: &'static SaveFormat) -> Result<(), Refusal> {
    if extra::ready(fmt.key) { Ok(()) } else { Err(Refusal::NotYet(NotYet::Format(fmt.name()))) }
}

/// Why a file of several pictures isn't saved over: every page that a save
/// leaves out would be gone.
const ONLY_THE_FIRST: &str = "The file holds several pictures (pages, or an animation's), and only the first would be \
    kept. Save under another name, or in another folder.";
/// The same of a TIFF's further directories that are no pages.
const NOT_THE_REST: &str = "The file holds another picture beside this one (a mask, or a small second picture), and it \
    would be lost. Save under another name, or in another folder.";
/// The same of a PDF that is no photo, or has more than that.
const NOT_THE_TEXT: &str = "Only a picture of the page would be saved, and the text, drawings, links and notes in the PDF \
    would be lost. Save under another name, or in another folder.";

/// The same of an animation beside a picture that is none of its frames.
const NOT_THE_FILM: &str = "The file holds an animation beside this picture, and it would be lost. Save under another \
    name, or in another folder.";
/// And of a still picture that is none of the animation's frames.
const NOT_THE_STILL: &str = "The file holds a still picture beside its animation, and it would be lost. Save under another \
    name, or in another folder.";
/// The same of what may lie behind the page after which a TIFF is damaged.
const NOT_THE_DAMAGED: &str = "The file is damaged after its last page that can be read. There may be others behind that, and they \
    would be lost. Save under another name, or in another folder.";

/// Which of the two it is of the TIFF `file`.
fn not_the_rest(file: &Path) -> &'static str {
    if pages::places(file).1 { NOT_THE_DAMAGED } else { NOT_THE_REST }
}

/// Whether saving as `out` would replace the very file that was opened, and that
/// holds more pictures than the one saved. Not to be known when its drive goes away
/// meanwhile, or when there is no memory to look: refused.
fn loses_pictures(h: &Header, req: &Request, out: &Path) -> Result<bool, Refusal> {
    use crate::small::{nsgif, webp};
    if !matches!(h.kind, Kind::Pdf | Kind::Tiff | Kind::Png | Kind::Apng | Kind::JpegXl | Kind::Avif | Kind::Webp | Kind::Gif) || !target::same_file(out, &h.file).map_err(Refusal::Words)? {
        return Ok(false);
    }
    let holds = |more: fn(&[u8]) -> bool| {
        let read = Reading::default().run(|| Mapped::open(&h.file, req.ram.unwrap_or_else(ram_for_an_open), "picture").map(|data| more(&data)));
        match read {
            Err(e) if is_lost(&e) || e.kind == ErrorKind::Memory => Err(Refusal::Load(e)),
            read => Ok(read.unwrap_or(false)),
        }
    };
    Ok(match h.kind {
        Kind::Pdf => h.drawn || h.beside || h.pages > 1,
        Kind::Tiff => crate::tiff::pages::others(&h.file, h.asked.page),
        Kind::JpegXl => holds(crate::jxl::animated)?,
        Kind::Avif => h.moves || h.apart.is_some(),
        Kind::Webp => holds(|data| webp::demux(data).is_some_and(|d| d.animated))?,
        Kind::Gif => holds(|data| nsgif::scan(data).count > 1)?,
        _ => holds(crate::png::apng::several)?,
    })
}

/// The refusal of that.
fn keeps_pictures(h: &Header, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<(), Refusal> {
    // (Of a page `pages` has asked.)
    if req.into.is_some() || !loses_pictures(h, req, out)? {
        return Ok(());
    }
    let pages = match h.more_pages {
        true => crate::tiff::pages::count(&h.file, Duration::from_secs(1), cancel).unwrap_or(Count { pages: h.pages, more: true }),
        false => Count { pages: h.pages, more: false },
    };
    let words = match (pages.pages, h.kind) {
        (1, Kind::Tiff) => not_the_rest(&h.file).to_string(),
        (1, _) if !h.moves && h.apart == Some(Beside::Film) || h.still_shown() => NOT_THE_FILM.to_string(),
        (1, _) if !h.moves && h.apart == Some(Beside::Still) => NOT_THE_STILL.to_string(),
        (1, Kind::Pdf) => NOT_THE_TEXT.to_string(),
        (1, _) => ONLY_THE_FIRST.to_string(),
        _ => format!("The file has {pages} pages, and only one would be kept. Save under another name, or in another folder."),
    };
    Err(Refusal::Words(Error::value(words)))
}

/// `imaging.export_image(store, out, ...)` for a picture held in `frame`,
/// which `store` is loading (or has loaded) into. Waits for the load, or
/// (what `follow` takes, on the shortest road, §6) encodes while it runs.
/// One that `store` holds reduced is read again from its file.
pub fn export(store: &Store, frame: &Frame, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    or_no_memory(cancel, || save_loaded(store, frame, req, out, cancel))
}

fn save_loaded(store: &Store, frame: &Frame, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    // 1. The format (the parser has checked the key).
    written(req.fmt)?;
    let h = store.header();
    keeps_pictures(h, req, out, cancel)?;
    if h.sizeless.is_some() {
        let (store, req) = redrawn(store, req)?;
        return save(&store, &req, out, cancel);
    }
    if h.top > 0 {
        return reduced::save(store, req, out, cancel);
    }
    // (A picture that its load warned of is saved as it is shown.)
    let loading = Stage::all(req.progress.as_deref()).upto(0.2);
    let mut short = false;
    if rich::wanted(h, req) && wait_for_load(store, cancel, loading).is_ok() && !store.flawed() {
        if let Some(saved) = rich::save(store, true, req, out, cancel, None, &mut short) {
            return saved;
        }
    }
    plain(store, frame, req, out, cancel).map(|saved| rich::told_why(saved, h, req, short))
}

/// `export` on the plain road: 8-bit RGB.
fn plain(store: &Store, frame: &Frame, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    let h = store.header();

    // §6: steps 3-8 worked out while the load runs. When they lead to the
    // shortest road with room, the encode follows the load; any other
    // answer (a refusal included) is worked out again once the load has
    // ended, so that the load's error comes first, as in Python.
    if let Some(saved) = follow::try_follow(store, frame, req, out, cancel) {
        // (Only now the load has said whether anything can be seen through.)
        return saved.map(|mut saved| {
            saved.lost.retain(|l| *l != Lost::Transparency || !h.opaque.is());
            saved
        });
    }

    // 2. The store: wait, raise its error, refuse a partial load.
    let all = Stage::all(req.progress.as_deref());
    let waited = Instant::now();
    wait_for_load(store, cancel, all.upto(loading_share(store, req)))?;
    let wait_ms = ms_since(waited);
    if (frame.width(), frame.height()) != (h.width, h.height) {
        return Err(Refusal::Words(Error::internal("the frame is not the picture's size")));
    }
    // SAFETY: the load that writes the frame has finished (wait_for_load).
    let full = View { data: unsafe { frame.rows_shared() }, stride: frame.stride(), w: h.width, h: h.height };

    // 3-8. (A frame that is the file itself can't have the file written over.)
    let s = steps(h, req, out, req.ram, frame.is_view().then_some(&*h.path))?;
    let mut job = Job::new(store, req, out, &s, cancel)?;
    job.phases.wait_ms = Some(wait_ms);
    job.phases.road = if store.on_disk() { Road::Scratch } else { Road::Memory };
    if job.jpeg_as_it_is(store, &s)? {
        return job.finish(None);
    }
    job.make_and_write(&s, &Whole::Held(full), h.grey, all)?;
    // (A page of a scratch file that didn't reach the disk was read as zeros, and
    // so was one of the picture's own file that was cut short.)
    if let Err(e) = frame.kept() {
        target::remove(&job.part);
        return Err(Refusal::Words(e));
    }
    let resampler = job.phases.resample_ms.map(|_| "dfv_core");
    job.finish(resampler)
}

/// Why a save can't be: a colour profile there was no memory for is said of the save.
fn unsaved(e: Error) -> Refusal {
    Refusal::Words(if e.kind == ErrorKind::Memory { Error::memory(messages::NO_MEMORY_SAVE) } else { e })
}

/// `_converted_to_srgb`'s conversion: the engine's port of LittleCMS.
/// (`colour_plan` said that there is one.)
fn conversion(icc: Option<&[u8]>, grey: bool) -> Result<crate::colour::ToSrgb, Refusal> {
    let to = crate::colour::plan_saving(icc, grey).map_err(unsaved)?;
    to.ok_or_else(|| Refusal::Words(Error::internal("the colours need converting, and need none")))
}

impl Job<'_> {
    /// A sound JPEG file of which nothing is changed goes into a PDF as it is:
    /// the exact picture, in no time. Whether it did.
    fn jpeg_as_it_is(&mut self, store: &Store, s: &Steps) -> Result<bool, Refusal> {
        let (h, req) = (store.header(), self.req);
        let size = (self.out_w, self.out_h) == (h.width, h.height);
        if !(req.fmt.key == "pdf" && h.kind == Kind::Jpeg && size && s.whole(h))
            || s.convert
            || req.quality.is_some() && !req.lossless // (without loss it says nothing)
            || req.dump_pixels.is_some()
            || store.status().warning().is_some()
        {
            return Ok(false);
        }
        // (Its pixels are here: they are saved when the file is another by now.)
        let refused = spare::times();
        let Some(jpeg) = store.file_again() else {
            let no_memory = spare::times() != refused;
            return if no_memory { Err(Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE))) } else { Ok(false) };
        };
        let t = Instant::now();
        let srgb = req.colour == Colour::Srgb;
        let taken = match &req.into {
            Some(into) => into.jpeg(&jpeg, h.turn, self.ppi, srgb, self.cancel),
            None => extra::pdf::of_jpeg(&self.part, &jpeg, h.turn, self.ppi, srgb),
        };
        match taken? {
            false => Ok(false),
            true => {
                self.phases.encode_ms = Some(ms_since(t));
                self.phases.road = Road::AsItIs;
                self.note = "as the JPEG has it".into();
                Ok(true)
            }
        }
    }

    /// Steps 9 to 13: the pixels made of the picture `from`, if they aren't its
    /// own, and written. Python streams a JPEG, PNG or TIFF for which there is
    /// no memory through libvips and refuses the rest; here the pixels go to a
    /// scratch file, and the writer has fewer threads.
    fn make_and_write(&mut self, s: &Steps, from: &Whole, grey: bool, all: Stage) -> Result<(), Refusal> {
        let (req, cancel) = (self.req, self.cancel);
        let (raw, room) = (s.raw as f64, s.room());
        let (w, h) = (self.out_w as u64, self.out_h as u64);
        self.threads = check_memory(req.fmt, w, h, self.lossless, self.threads, s.free).map_err(Refusal::Words)?;
        let working = req.fmt.working_memory_of(w, h, self.lossless, self.threads);
        let to_srgb = if s.convert { Some(conversion(s.icc, grey)?) } else { None };
        let to_srgb = to_srgb.as_ref();

        // 9. The picture's own pixels: from memory straight to the encoder
        // (which reads a crop in place), from the file for a writer that takes
        // rows as they come.
        let (sw, sh) = from.size();
        let crop = axis_crop_pixels(s.b, sw, sh);
        let own = is_level(s.angle) && (crop.2, crop.3) == (self.out_w, self.out_h);
        match from {
            Whole::Held(full) if own && to_srgb.is_none() => {
                return self.save_pixels(&full.crop(crop.0, crop.1, crop.2, crop.3), all);
            }
            Whole::Rows(rows) if own && WRITERS.contains(&req.fmt.key) && req.dump_pixels.is_none() => {
                let parts = parts::Parts::new(*rows, crop, to_srgb, cancel).map_err(made::reading_failed)?;
                return self.write_rows(&parts, &|x| all.at(x)).map_err(|stop| match parts.failure() {
                    Some(e) if !cancelled(cancel) => made::reading_failed(e),
                    _ => refusal(req.fmt.key, stop, cancel),
                });
            }
            _ => {}
        }

        // 10 to 13. Pixels made for it: resampled, turned, converted, or copied
        // from the file for a writer that takes them whole.
        let beside = dirname(&s.part);
        let maker = Maker { threads: req.threads.max(1), linear: req.linear, cancel, room, working, beside: &beside };
        let making = {
            let read = if matches!(from, Whole::Rows(_)) { 12.0 } else { 1.0 };
            let looked_at = if is_level(s.angle) { crop.2 as f64 * crop.3 as f64 } else { s.b[2] * s.b[3] };
            read * looked_at + if own { 0.0 } else { 8.0 * raw / 3.0 }
        };
        let colouring = if s.convert { 5.0 * raw / 3.0 } else { 0.0 };
        let writing = writing_work(req.fmt.key, self.lossless, raw / 3.0);
        let of = making + colouring + writing;
        let t = Instant::now();
        let mut made: Made = if own {
            // (Copied and converted in one go.)
            let made = maker.copied(from, crop, to_srgb, all.upto((making + colouring) / of))?;
            if s.convert {
                self.phases.colour_ms = Some(ms_since(t));
            }
            made
        } else {
            maker.resampled(from, s.b, s.angle, (self.out_w, self.out_h), s.header.full.is_some(), all.upto(making / of))?
        };
        if !own {
            self.phases.resample_ms = Some(ms_since(t));
            if cancelled(cancel) {
                return Err(Refusal::Cancelled);
            }
            if let Some(to_srgb) = to_srgb {
                let t = Instant::now();
                maker.convert(&mut made, self.out_w, to_srgb, all.upto((making + colouring) / of))?;
                self.phases.colour_ms = Some(ms_since(t));
            }
        }
        if matches!(made, Made::Ram(_)) {
            self.most = self.most.saturating_sub(s.raw);
        }
        let view = View { data: &made, stride: self.out_w as usize * 3, w: self.out_w, h: self.out_h };
        self.save_pixels(&view, all.upto(1.0))?;
        made.kept().inspect_err(|_| target::remove(&self.part))
    }
}
