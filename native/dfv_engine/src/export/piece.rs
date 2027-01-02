//! An export for looking at, not for keeping (PHASE6_DESIGN 4.4, P6-V10): the
//! file that `export` writes, or that of a piece of it, with the pixels its
//! writer was given.
//!
//! A piece is made by itself, in the time and the memory of its own pixels, and
//! has those of the whole export: the calls that make the whole (`geometry`'s
//! plans) are asked for these rows and columns alone (`Calls::cut`). Only the
//! writer sees another picture than it will: a lossy file of the piece is not
//! the whole one's to the bit, and how long the whole one gets is a guess
//! (`Sheets`).
//!
//! What the export saves on the rich road (`rich`: transparency, more than 8 bits)
//! is saved so here too, by the same steps; the pixels that are looked at are what
//! its writer was given as the viewer shows it, on white with 8 bits.

use std::borrow::Cow;
use std::cell::Cell;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicI32;
use std::sync::Arc;
use std::thread::{Scope, ScopedJoinHandle};
use std::time::Instant;

use super::details::Details;
use super::extra::{jp2, Page, Pixels};
use super::formats::check_memory;
use super::geometry::{affine_into, axis_crop_pixels, is_level, pixels, resized_plan, turned_plan, AffineCall, CropBox, ResizeCall, View};
use super::made::{Made, Maker, Whole};
use super::rich::{self, Look};
use super::parts::{Crop, Rows};
use super::progress::Stage;
use super::{cancelled, conversion, dirname, long_path, ms_since, or_no_memory, resample_refused, steps, target, wait_for_load, written, Job, Part, Refusal, Request, Road, Saved, Steps};
use crate::budget::{ram_for_an_open, Budget};
use crate::error::Error;
use crate::room;
use crate::sink::Frame;
use crate::store::Store;
use crate::text::size_words;
use crate::{messages, RAM_SHARE};

/// What was written, and what of.
#[derive(Debug)]
pub struct Looked {
    /// (`lost` and `phases.road` are the export's.)
    pub saved: Saved,
    /// The writer's pixels: `saved.width` x `saved.height`, packed RGB; none when
    /// they are the picture's `own`, and no copy was wanted. (On the road `Rich` as
    /// they are shown: up to a level from what a reader makes of the file.)
    pub pixels: Vec<u8>,
    /// These are measured numbers, not the values of a screen, and what is read back
    /// from the file is shown on a scale of its own (`rich::Look::measured`).
    pub measured: bool,
    own: Option<Crop>,
    /// They are in sRGB now, and the picture's profile is not theirs.
    pub converted: bool,
    /// The size the whole export's file will have: of a piece, about. (On the road
    /// `AsItIs` the file is the whole export's.)
    pub whole: f64,
}

impl Looked {
    /// The writer's pixels, wherever they are. `frame`: the one that was saved from.
    pub fn before<'a>(&'a self, frame: &'a Frame) -> View<'a> {
        let (w, h) = (self.saved.width, self.saved.height);
        match self.own {
            Some((x, y, ..)) => held(frame).crop(x, y, w, h),
            None => View { data: &self.pixels, stride: w as usize * 3, w, h },
        }
    }
}

/// Save what `req` asks for of the picture in `frame`, or `piece` of it, as
/// `export` does, and keep the pixels. `piece`: x, y, width and height in the
/// export's own pixels; None: all of it. `copy`: also of those that the picture
/// has just so (else `Looked::before` reads them there).
pub fn save(store: &Store, frame: &Frame, req: &Request, piece: Option<Crop>, copy: bool, out: &Path, cancel: &AtomicI32) -> Result<Looked, Refusal> {
    or_no_memory(cancel, || save_piece(store, frame, req, piece, copy, out, cancel))
}

fn save_piece(store: &Store, frame: &Frame, req: &Request, piece: Option<Crop>, copy: bool, out: &Path, cancel: &AtomicI32) -> Result<Looked, Refusal> {
    written(req.fmt)?;
    let redrawn = store.header().sizeless.as_ref().map(|_| super::redrawn(store, req)).transpose()?;
    let (redrawn, req) = redrawn.as_ref().map_or((None, req), |(store, req)| (Some(store), req));
    let h = redrawn.map_or(store, |s| s).header();
    // (Whether the rich road was given up for want of memory.)
    let short = Cell::new(false);
    let go = |store: &Store, whole: &Whole, copy: bool| {
        let h = store.header();
        let s = steps(h, req, out, req.ram, None)?;
        let mut job = Job::new(store, req, out, &s, cancel)?;
        job.phases.road = match whole {
            Whole::Held(_) => Road::Memory,
            Whole::Rows(_) => Road::Parts,
        };
        // (What its writer has are then the picture's own pixels, and the file is the
        // whole export's whatever piece is asked for.)
        let as_it_is = job.jpeg_as_it_is(store, &s)?;
        let piece = piece.unwrap_or((0, 0, s.out_w, s.out_h));
        let looked = job.look(&s, whole, h.grey, piece, copy, !as_it_is);
        let (pixels, own, times) = looked.inspect_err(|_| if as_it_is { target::remove(&job.part) })?;
        let resampler = job.phases.resample_ms.map(|_| "dfv_core");
        let once = once(&job);
        let saved = rich::told_why(job.finish(resampler)?, h, req, short.get());
        let whole = once + (saved.bytes as f64 - once).max(0.0) * times;
        Ok(Looked { saved, pixels, measured: false, own, converted: s.convert, whole })
    };
    // (As `export` and `save` go.)
    let rich = |store: &Store, loaded: Option<&Frame>| {
        let mut look = Look { piece, pixels: Vec::new(), measured: false };
        let mut little = false;
        let saved = rich::save(store, loaded.is_some(), req, out, cancel, Some(&mut look), &mut little);
        short.set(little);
        let saved = saved?;
        Some(saved.map(|saved| {
            let (Look { pixels, measured, .. }, converted) = (look, saved.phases.colour_ms.is_some());
            let whole = match piece {
                Some(piece) => whole_rich(store, loaded, req, piece, &saved, out, cancel),
                None => saved.bytes as f64,
            };
            Looked { saved, pixels, measured, own: None, converted, whole }
        }))
    };
    if h.top == 0 && redrawn.is_none() {
        wait_for_load(store, cancel, Stage::NONE)?;
        if !store.flawed() {
            if let Some(looked) = rich(store, Some(frame)) {
                return looked;
            }
        }
        return go(store, &Whole::Held(held(frame)), copy);
    }
    // Held reduced: its own pixels are in its file, as for a save (`reduced`). (Or it is
    // to be drawn at this size.)
    let budget = Budget { ram: req.ram.unwrap_or_else(ram_for_an_open), workers: req.threads.max(2) };
    let again = match redrawn {
        Some(again) => Arc::clone(again),
        None => Arc::new(store.again_to_save(budget).map_err(Refusal::Load)?),
    };
    if let Some(looked) = rich(&again, None) {
        return looked;
    }
    let mut made = None;
    let read = again.by_parts(|fill| {
        let size = (h.width, h.height);
        let rows = Whole::Rows(Rows { fill, size, unit: fill.unit(h.band_h).max(1) });
        again.reading(|| {
            made = Some(go(&again, &rows, true));
            Ok::<(), Error>(())
        })
    });
    match (read, made) {
        (Some(_), Some(Err(Refusal::Cancelled))) => Err(Refusal::Cancelled),
        (Some(Err(e)), made) => {
            if made.is_some_and(|m| m.is_ok()) {
                target::remove(&long_path(out));
            }
            Err(Refusal::Load(e))
        }
        (Some(Ok(())), Some(made)) => made,
        _ => {
            again.scratch_beside(dirname(&long_path(out)));
            let frame = Arc::new(again.frame_to_save(false).map_err(Refusal::Load)?);
            let loading = Arc::clone(&again).start(Arc::clone(&frame));
            let made = wait_for_load(&again, cancel, Stage::NONE).and_then(|()| go(&again, &Whole::Held(held(&frame)), true));
            let _ = loading.join();
            made
        }
    }
}

/// The bytes that the whole export's file will have, of which `saved` is a `piece`,
/// about, on the rich road. How much more or less a pixel takes elsewhere is asked of
/// the 8-bit picture on the screen (`frame`): what the other bits and the opacity
/// take is much the same all over. Without that, or when it can't be told: by the
/// area alone.
fn whole_rich(store: &Store, frame: Option<&Frame>, req: &Request, piece: Crop, saved: &Saved, out: &Path, cancel: &AtomicI32) -> f64 {
    let Ok(s) = steps(store.header(), req, out, req.ram, None) else { return saved.bytes as f64 };
    // (With the details, as they are in this file.)
    let Ok(job) = Job::new(store, req, out, &s, cancel) else { return saved.bytes as f64 };
    let once = once(&job);
    let (all, some) = (s.out_w as f64 * s.out_h as f64, piece.2 as f64 * piece.3 as f64);
    let each = (saved.bytes as f64 - once).max(1.0) / some;
    let more = || {
        let frame = frame.filter(|_| all > some && !is_plain(req.fmt.key))?;
        let from = Whole::Held(held(frame));
        let beside = dirname(&s.part);
        let maker = Maker { threads: req.threads.max(1), linear: req.linear, cancel, room: f64::INFINITY, working: 0.0, beside: &beside };
        let to_srgb = if s.convert { Some(conversion(s.icc, store.header().grey).ok()?) } else { None };
        let pixels = MadeOf { maker, from: &from, to_srgb: to_srgb.as_ref() };
        let calls = Calls::new(from.size(), &s, req.linear).ok()?;
        let tile = |(x, y): (u32, u32), (dx, dy, w, h): Crop| Ok((Cow::from(pixels.made(&calls.cut((x + dx, y + dy, w, h)), (w, h), Stage::NONE)?), w as usize * 3));
        let sheets = Sheets { s: &s, req, out, cancel, threads: req.threads.max(1), ppi: saved.ppi };
        let (there, piece) = sheets.a_pixel((piece.2, piece.3), &|at| tile((0, 0), at), &|at| tile((piece.0, piece.1), at)).ok()??;
        Some(there - piece)
    };
    once + (each + more().unwrap_or(0.0)).max(each / 20.0) * all
}

/// The bytes of the profile and the details in the file: those a longer file
/// doesn't have more of.
fn once(job: &Job) -> f64 {
    let meta = &job.details.meta;
    let blocks: usize = [&meta.exif, &meta.xmp, &meta.iptc].into_iter().flatten().map(Vec::len).sum();
    (job.embed.map_or(0, <[u8]>::len) + blocks.max(job.details.bytes.len())) as f64
}

/// The picture in `frame`, whose load has ended.
fn held(frame: &Frame) -> View<'_> {
    // SAFETY: `wait_for_load` has said so: nothing writes it any more.
    View { data: unsafe { frame.rows_shared() }, stride: frame.stride(), w: frame.width(), h: frame.height() }
}

/// The `sheet`s to try: the side of their tiles, and how many in a row and in a
/// column of a square one. The larger is written only where a pixel takes fewer bytes
/// than the number beside them: drawings, plans and empty skies. Most of those is where
/// something begins and ends, so more places have to be looked at.
///
/// What codes a pixel by much of what is around it takes more for the edges between
/// small tiles than for what is in them. (JPEG XL and AVIF take their time over a
/// sheet, too: of a photograph the smaller one does.)
fn sheets(format: &str) -> (&'static [(u32, u32)], f64) {
    match format {
        "jp2" => (&[(128, 12)], 0.0),
        "jxl" | "avif" => (&[(128, 8), (128, 12)], 0.035),
        _ => (&[(64, 16), (64, 32)], 0.15),
    }
}

impl Job<'_> {
    /// The pixels of `piece`, written unless they are already (`write`), and how
    /// many times its file the whole export's is. If they are the picture's own and
    /// no `copy` is wanted, only where they are.
    fn look(&mut self, s: &Steps, from: &Whole, grey: bool, piece: Crop, copy: bool, write: bool) -> Result<(Vec<u8>, Option<Crop>, f64), Refusal> {
        let (req, out, cancel) = (self.req, self.out, self.cancel);
        let (_, _, w, h) = piece;
        (self.out_w, self.out_h) = (w, h);
        self.threads = check_memory(req.fmt, w as u64, h as u64, self.lossless, self.threads, s.free).map_err(Refusal::Words)?;
        let to_srgb = if s.convert { Some(conversion(s.icc, grey)?) } else { None };
        let calls = Calls::new(from.size(), s, req.linear)?;
        let cut = calls.cut(piece);

        // The picture's own pixels are written from where they are.
        let own = match from {
            Whole::Held(v) if write && calls.makes_nothing() && to_srgb.is_none() => Some(v.crop(cut.area.0, cut.area.1, w, h)),
            _ => None,
        };
        // These pixels and the same read back from the file (each with its halves,
        // for a look from further away), beside either what they are made of or
        // what the writer takes.
        let raw = w as f64 * h as f64 * 3.0;
        let need = 2.0 * raw * 4.0 / 3.0 + req.fmt.working_memory(raw, self.lossless, self.threads).max(cut.between());
        if need > s.room() {
            return Err(Refusal::Words(no_room(need, s.free)));
        }
        let beside = dirname(&s.part);
        // (The room has been asked for: nothing goes to a scratch file.)
        let maker = Maker { threads: req.threads.max(1), linear: req.linear, cancel, room: f64::INFINITY, working: 0.0, beside: &beside };
        let of = MadeOf { maker, from, to_srgb: to_srgb.as_ref() };
        let made = |calls: &Calls, size: (u32, u32), stage: Stage| of.made(calls, size, stage);
        let all = Stage::all(req.progress.as_deref());
        let t = Instant::now();
        if !write {
            return Ok((made(&cut, (w, h), all.upto(0.2))?, None, 1.0));
        }
        let mut pixels = if own.is_some() { Vec::new() } else { made(&cut, (w, h), all.upto(0.2))? };
        if !cut.makes_nothing() {
            self.phases.resample_ms = Some(ms_since(t));
        }
        let view = own.unwrap_or(View { data: &pixels, stride: w as usize * 3, w, h });
        let whole = (s.out_w as f64 * s.out_h as f64) / (w as f64 * h as f64);
        // How much more, or less, a pixel of the whole export takes in the file than
        // one of this piece. Beside the piece's own file, which takes longer.
        let there = |(x, y, ..): Crop| Ok((Cow::from(&view.data[y as usize * view.stride + x as usize * 3..]), view.stride));
        let anywhere = |tile: Crop| Ok((Cow::from(made(&calls.cut(tile), (tile.2, tile.3), Stage::NONE)?), tile.2 as usize * 3));
        let sheets = Sheets { s, req, out, cancel, threads: self.threads, ppi: self.ppi };
        let times = || Ok(sheets.a_pixel((w, h), &anywhere, &there)?.map_or(1.0, |(all, piece)| all / piece));
        // (Not where a file is as long as its pixels are many. And a picture that is
        // read from its file would be read all through for it.)
        let guess = whole > 1.0 && matches!(from, Whole::Held(_)) && !is_plain(req.fmt.key);
        let (made_beside, times) = std::thread::scope(|threads| {
            let times = guess.then(|| in_thread(threads, times)).flatten();
            let copy = own.filter(|_| copy).and_then(|_| in_thread(threads, || made(&cut, (w, h), Stage::NONE)));
            self.save_pixels(&view, all.upto(1.0))?;
            // (With no answer it is by the area alone.)
            let times = times.and_then(|t| t.join().ok()).and_then(Result::ok);
            Ok::<_, Refusal>((copy.and_then(|t| t.join().ok()), times.unwrap_or(1.0)))
        })?;
        if own.is_some() && !copy {
            return Ok((pixels, Some(cut.area), whole * times));
        }
        if own.is_some() {
            pixels = made_beside.unwrap_or_else(|| made(&cut, (w, h), Stage::NONE)).inspect_err(|_| target::remove(&self.part))?;
        }
        Ok((pixels, None, whole * times))
    }

    /// The bytes that a picture of tiles from all over one of `w` x `h` pixels takes
    /// in this format, without its profile. The tiles: their side, and how many there
    /// are in a row and in a column.
    fn sheet(mut self, (w, h): (u32, u32), (side, across, down): (u32, u32, u32), tile: Tile) -> Result<f64, Refusal> {
        let row = (across * side) as usize * 3;
        let mut sheet = room::filled::<u8>(row * (down * side) as usize).map_err(Refusal::Words)?;
        for i in 0..across * down {
            let (x, y) = (i % across, i / across);
            // The middle of its field, but for a step to one side: a pattern in
            // the picture is not to be met at the same place each time. (Where a
            // file's blocks begin: a picture that was a JPEG gets longer when they
            // are not where that had them.)
            let place = |k: u32, all: u32, tiles: u32, step: u32| {
                let field = all / tiles;
                (k * field + (field - side) * (step * 5 % 8) / 8).min(all - side) / 16 * 16
            };
            let (from, stride) = tile((place(x, w, across, y + 3), place(y, h, down, x), side, side))?;
            let to = (y * side) as usize * row + (x * side) as usize * 3;
            for y in 0..side as usize {
                let line = &from[y * stride..][..side as usize * 3];
                sheet[to + y * row..][..line.len()].copy_from_slice(line);
            }
        }
        let view = View { data: &sheet, stride: row, w: across * side, h: down * side };
        if self.req.fmt.key == "jp2" && !self.lossless && self.quality < 100 {
            // (That goes by the error of a JPEG at nine places. Here the nine are
            // those of the picture itself, not of the sheet.)
            let mut error = 0.0;
            let places = jp2::loss::places((w, h));
            for &at in &places {
                let (from, stride) = tile(at)?;
                error += jp2::loss::jpeg_error(&View { data: &from, stride, w: at.2, h: at.3 }, self.quality.max(1));
            }
            let page = Page { quality: self.quality, own_quality: self.own_quality, threads: self.threads, cancel: self.cancel, ..Page::new(Pixels::Plain(view)) };
            let mut file = Length::default();
            jp2::write_with(&page, Some(error / places.len() as f64), &mut file)?;
            return Ok(file.all as f64);
        }
        self.save_pixels(&view, Stage::NONE)?;
        let size = std::fs::metadata(&*self.part).map_or(0, |m| m.len());
        target::remove(&self.part);
        Ok((size as f64 - once(&self)).max(1.0))
    }
}

/// A file of which only the length is wanted.
#[derive(Default)]
struct Length {
    at: u64,
    all: u64,
}

impl io::Write for Length {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.at += bytes.len() as u64;
        self.all = self.all.max(self.at);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl io::Seek for Length {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        let at = match to {
            io::SeekFrom::Start(n) => Some(n),
            io::SeekFrom::End(n) => self.all.checked_add_signed(n),
            io::SeekFrom::Current(n) => self.at.checked_add_signed(n),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

/// How long files of an export and of a piece of it get, told from small tiles from
/// all over the one, put together to a picture and written, and as many of the other.
struct Sheets<'a, 's> {
    s: &'a Steps<'s>,
    req: &'a Request,
    out: &'a Path,
    cancel: &'a AtomicI32,
    threads: usize,
    ppi: f64,
}

impl Sheets<'_, '_> {
    /// The bytes that a pixel of all of it and one of a piece of `w` x `h` take; None:
    /// that is too small to tell.
    fn a_pixel(&self, (w, h): (u32, u32), anywhere: &(dyn Fn(Crop) -> Rgb<'static> + Sync), there: Tile) -> Result<Option<(f64, f64)>, Refusal> {
        let &Sheets { s, req, out, cancel, threads, ppi } = self;
        let sheet = |size: (u32, u32), tiles: (u32, u32, u32), tile: Tile| {
            // (Without the picture's details: they are no longer in the one than in the other.)
            let details = Details { ppi, ..Details::default() };
            let job = Job { part: Part(target::part_path(out)), threads, ..Job::with(details, req, out, s, cancel) };
            job.sheet(size, tiles, tile)
        };
        let (mut takes, (sheets, thin)) = (None, sheets(req.fmt.key));
        for &(side, n) in sheets {
            // (A picture too low for a square has it lower and longer.)
            let down = n.min(h / side);
            let across = (n * n).checked_div(down).map_or(0, |across| across.min(w / side));
            if across == 0 {
                break;
            }
            let tiles = (side, across, down);
            let (all, piece) = std::thread::scope(|threads| {
                let all = in_thread(threads, || sheet((s.out_w, s.out_h), tiles, anywhere));
                let piece = sheet((w, h), tiles, there)?;
                let all = all.and_then(|t| t.join().ok()).unwrap_or(Err(Refusal::Cancelled))?;
                Ok::<_, Refusal>((all, piece))
            })?;
            let pixels = (across * down * side * side) as f64;
            takes = Some((all / pixels, piece / pixels));
            if all.min(piece) > thin * pixels {
                break;
            }
        }
        Ok(takes)
    }
}

/// Where an export's 8-bit pixels come from.
struct MadeOf<'a> {
    maker: Maker<'a>,
    from: &'a Whole<'a>,
    to_srgb: Option<&'a crate::colour::ToSrgb>,
}

impl MadeOf<'_> {
    /// `calls`' pixels, `w` x `h`, in the colours they are written in.
    fn made(&self, calls: &Calls, (w, h): (u32, u32), stage: Stage) -> Result<Vec<u8>, Refusal> {
        let converts = self.to_srgb.filter(|_| calls.makes_nothing());
        let mut made = self.maker.called(self.from, calls, (w, h), converts, stage)?;
        match self.to_srgb.filter(|_| !calls.makes_nothing()) {
            Some(to_srgb) => self.maker.convert(&mut made, w, to_srgb, stage)?,
            None if cancelled(self.maker.cancel) => return Err(Refusal::Cancelled),
            None => {}
        }
        Ok(made)
    }
}

/// The pixels of a tile of a picture, and how far a row is from the next.
type Rgb<'t> = Result<(Cow<'t, [u8]>, usize), Refusal>;
type Tile<'a, 't> = &'a dyn Fn(Crop) -> Rgb<'t>;

type Beside<'s, T> = ScopedJoinHandle<'s, Result<T, Refusal>>;

/// None: there is no thread for it.
fn in_thread<'s, T: Send + 's>(threads: &'s Scope<'s, '_>, work: impl FnOnce() -> Result<T, Refusal> + Send + 's) -> Option<Beside<'s, T>> {
    dfv_core::api::room_for_a_helper().and_then(|()| std::thread::Builder::new().name("dfv-beside".into()).spawn_scoped(threads, work)).ok()
}

/// Nothing in a file of this format is packed.
fn is_plain(format: &str) -> bool {
    matches!(format, "bmp" | "ppm" | "pgm" | "pam" | "pfm" | "fits")
}

pub(super) fn no_room(need: f64, free: u64) -> Error {
    let spare = free as f64 * RAM_SHARE;
    let [need, spare] = [need, spare].map(size_words);
    Error::too_big(format!("It takes about {need} of memory, but only {spare} can be spared right now."))
}

/// What makes an export's pixels, or some of them: a part of the picture made
/// smaller, that or `area` of the picture then turned or made bigger, or neither.
/// (`Maker::resampled` makes all of them so.)
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Calls {
    pub area: Crop,
    pub resize: Option<ResizeCall>,
    pub affine: Option<AffineCall>,
}

impl Calls {
    fn new((sw, sh): (u32, u32), s: &Steps, linear: bool) -> Result<Calls, Refusal> {
        let out = (s.out_w, s.out_h);
        match is_level(s.angle) {
            true => Ok(Calls::level(axis_crop_pixels(s.b, sw, sh), out, linear)),
            false => Calls::turned((sw, sh), s.b, s.angle, out, linear).map_err(Refusal::Words),
        }
    }

    /// The box `b`, turned by `angle`, of a picture `sw` x `sh`.
    pub fn turned((sw, sh): (u32, u32), b: CropBox, angle: f64, (out_w, out_h): (u32, u32), linear: bool) -> Result<Calls, Error> {
        let plan = turned_plan(sw, sh, b, angle, out_w, out_h, linear)?;
        Ok(Calls { area: (0, 0, sw, sh), resize: plan.resize, affine: Some(plan.affine) })
    }

    /// This part of a picture.
    pub fn level((x, y, w, h): Crop, (out_w, out_h): (u32, u32), linear: bool) -> Calls {
        let plan = resized_plan(w, h, out_w, out_h, linear);
        let resize = plan.resize.map(|call| {
            let [rx, ry, rw, rh] = call.region;
            ResizeCall { region: [x + rx, y + ry, rw, rh], ..call }
        });
        Calls { area: (x, y, w, h), resize, affine: plan.affine }
    }

    /// The picture's own pixels.
    fn makes_nothing(&self) -> bool {
        self.resize.is_none() && self.affine.is_none()
    }

    /// The bytes between two calls.
    fn between(&self) -> f64 {
        match (&self.resize, &self.affine) {
            (Some(call), Some(_)) => call.w as f64 * call.h as f64 * 3.0,
            _ => 0.0,
        }
    }

    /// The same for the pixels of `piece` alone.
    pub fn cut(&self, piece: Crop) -> Calls {
        let mut cut = *self;
        let mut wanted = piece;
        if let Some(call) = &mut cut.affine {
            wanted = under(call, piece);
            cut.area = (cut.area.0 + wanted.0, cut.area.1 + wanted.1, wanted.2, wanted.3);
        }
        match &mut cut.resize {
            Some(call) => {
                let [_, _, w, h] = call.region;
                let [x, y, cw, ch] = call.crop.unwrap_or([0.0, 0.0, w as f64, h as f64]);
                let (sx, sy) = (cw / call.w as f64, ch / call.h as f64);
                let (x, y) = (x + wanted.0 as f64 * sx, y + wanted.1 as f64 * sy);
                call.crop = Some([x, y, (wanted.2 as f64 * sx).min(w as f64 - x), (wanted.3 as f64 * sy).min(h as f64 - y)]);
                (call.w, call.h) = (wanted.2, wanted.3);
            }
            None if cut.affine.is_none() => cut.area = (cut.area.0 + piece.0, cut.area.1 + piece.1, piece.2, piece.3),
            None => {}
        }
        cut
    }
}

/// The part of `call`'s source that it makes `piece` of, and `call` made that
/// which makes the piece of it. (Positions are counted in 2^-32 of a pixel there,
/// and so are the steps from one column to the next.)
fn under(call: &mut AffineCall, (x, y, w, h): Crop) -> Crop {
    const PARTS: f64 = 4294967296.0;
    let step = |m: f64| (m * PARTS).round() / PARTS;
    let m = &mut call.matrix;
    m[2] += m[1] * y as f64 + step(m[0]) * x as f64;
    m[5] += m[4] * y as f64 + step(m[3]) * x as f64;
    // (Bicubic: a pixel before the place and two after it, and one to spare. Beyond
    // the source its edge is repeated, so that stays where it is.)
    let along = |a: f64, b: f64, c: f64, all: u32| {
        let (across, down) = (a * (w - 1) as f64, b * (h - 1) as f64);
        let from = (c + across.min(0.0) + down.min(0.0)).floor() - 2.0;
        let to = (c + across.max(0.0) + down.max(0.0)).ceil() + 4.0;
        let from = from.clamp(0.0, (all - 1) as f64) as u32;
        (from, (to.clamp(0.0, all as f64) as u32).max(from + 1) - from)
    };
    let (from_x, wide) = along(m[0], m[1], m[2], call.src.0);
    let (from_y, high) = along(m[3], m[4], m[5], call.src.1);
    m[2] -= from_x as f64;
    m[5] -= from_y as f64;
    call.src = (wide, high);
    (call.w, call.h) = (w, h);
    (from_x, from_y, wide, high)
}

impl Maker<'_> {
    /// `calls`' pixels, `w` x `h`; the picture's own brought to sRGB if asked.
    fn called(&self, from: &Whole, calls: &Calls, (w, h): (u32, u32), to_srgb: Option<&crate::colour::ToSrgb>, stage: Stage) -> Result<Vec<u8>, Refusal> {
        let no_memory = |_| Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE));
        let in_memory = |made: Made| match made {
            Made::Ram(v) => Ok(v),
            Made::Disk(_) => Err(Refusal::Words(Error::memory(messages::NO_MEMORY_SAVE))),
        };
        if calls.makes_nothing() {
            return in_memory(self.copied(from, calls.area, to_srgb, stage)?);
        }
        let mut out = pixels(w, h).map_err(no_memory)?;
        let mut turn = |view: &View, call: &AffineCall| {
            affine_into(view, call, &mut out, self.threads, self.cancel, &|x| stage.at(x)).map_err(|e| resample_refused(e, self.cancel))
        };
        match (&calls.resize, &calls.affine) {
            (Some(call), None) => self.resize(from, call, &mut out, stage)?,
            (Some(call), Some(affine)) => {
                let mut small = pixels(call.w, call.h).map_err(no_memory)?;
                self.resize(from, call, &mut small, stage)?;
                turn(&View { data: &small, stride: call.w as usize * 3, w: call.w, h: call.h }, affine)?;
            }
            (None, Some(affine)) => {
                // (In place where it is held.)
                let near;
                let view = match from {
                    Whole::Held(v) => {
                        let (x, y, w, h) = calls.area;
                        v.crop(x, y, w, h)
                    }
                    Whole::Rows(_) => {
                        near = in_memory(self.copied(from, calls.area, None, stage)?)?;
                        View { data: &near, stride: calls.area.2 as usize * 3, w: calls.area.2, h: calls.area.3 }
                    }
                };
                turn(&view, affine)?;
            }
            (None, None) => {}
        }
        Ok(out)
    }
}
