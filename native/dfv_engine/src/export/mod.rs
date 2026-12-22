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
//! - `follow`: JPEG, TIFF and JPEG XL written while the picture still loads (§6, P2-9);
//! - `extra`: the table of all save kinds, and the writers of the others;
//! - `reduced`: a picture held reduced; `anim`: several pictures in one file.
//!
//! `export` is `export_image`'s decision tree (§4.2), step by step, with
//! "not yet" (`Refusal::NotYet`) wherever Python takes a road the native
//! code doesn't have (libvips' streaming, resampling or colour engine).

pub mod anim;
pub mod colour_plan;
pub mod extra;
mod follow;
pub mod formats;
pub mod geometry;
pub mod jpeg;
pub mod jxl;
pub mod lzw;
pub mod png;
mod reduced;
pub mod target;
pub mod tiff;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use dfv_core::api::CoreError;

use crate::error::{Error, ErrorKind};
use crate::paths::long_path;
use crate::sink::Frame;
use crate::store::{Header, Store};
use crate::text::round_half_even;
use crate::{available_ram, sane_ppi, RAM_SHARE};

pub use colour_plan::Colour;
use colour_plan::{colour_plan, srgb_profile_bytes, Embed};
use formats::{check_size, memory_error, over_limit, saver, SaveFormat, STREAMED};
use geometry::{axis_crop_pixels, is_level, native_resized, native_turned, turn_copy_bytes, TurnFailed, View};

/// The formats whose writer is built (the rest answer "not yet", A.3 row 1).
pub const WRITERS: [&str; 4] = ["png", "jpeg", "tiff", "jxl"];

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
    pub lossless: bool,
    /// JPEG's chroma factors (hs, vs); (1, 1) for 4:4:4.
    pub subsampling: (u8, u8),
    /// (cx, cy, w, h) in source pixels; None: the whole picture.
    pub box_: Option<[f64; 4]>,
    pub out_size: Option<(u32, u32)>,
    /// Degrees, clockwise.
    pub angle: f64,
    /// None: the picture's own (`sane_ppi`), else 96.
    pub ppi: Option<f64>,
    pub colour: Colour,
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
}

impl Request {
    /// JPEG's (hs, vs).
    fn subsampling_u32(&self) -> (u32, u32) {
        (self.subsampling.0 as u32, self.subsampling.1 as u32)
    }
}

/// How long each part of the export took, in ms (for `--trace`).
#[derive(Clone, Debug, Default)]
pub struct Phases {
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
    pub from_ram: bool,
    /// The format's label.
    pub format: &'static str,
    pub phases: Phases,
}

/// What dfv_core was asked to do when it refused (A.3 row 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreWhat {
    Resampler,
    PngWriter,
    JpegEncoder,
}

/// Where Python takes a road native Phase 2 doesn't have (§11, A.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotYet {
    /// Row 1: no writer for this format yet.
    Format(&'static str),
    /// Row 3: no room to make the picture in memory; libvips would stream it.
    Memory,
    /// Row 4: dfv_core refused; Python's libvips or own writer would do it.
    Core { what: CoreWhat, words: String },
    /// Row 5: a colour conversion the engine can't match. The profile's name,
    /// when it has one that can be read.
    Colour { profile: Option<String> },
}

/// Why nothing was saved.
#[derive(Debug)]
pub enum Refusal {
    /// The load's error (`store.error`): "Couldn't read" (or "not yet" when
    /// the engine leaves the picture to a fallback).
    Load(Error),
    /// Python's own refusal: `plain_words(e, Save)` tells it.
    Words(Error),
    NotYet(NotYet),
    Cancelled,
}

fn cancelled(cancel: &AtomicI32) -> bool {
    cancel.load(Ordering::Acquire) != 0
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// A dfv_core refusal of a resample: Cancelled, or "not yet" (Python catches
/// the ValueError, MemoryError or OSError and lets libvips do the job).
fn resample_refused(e: CoreError, cancel: &AtomicI32) -> Refusal {
    if e.code == dfv_core::CANCELLED || cancelled(cancel) {
        Refusal::Cancelled
    } else {
        Refusal::NotYet(NotYet::Core { what: CoreWhat::Resampler, words: e.message })
    }
}

/// Wait for the load (`while not store.done.wait(0.1)`), passing a cancel on
/// to it; then Python's checks of the store (imaging.py:2496-2507).
fn wait_for_load(store: &Store, cancel: &AtomicI32) -> Result<(), Refusal> {
    let status = store.status();
    while !status.wait_timeout(Duration::from_millis(50)) {
        if cancelled(cancel) {
            status.cancel();
        }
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
    part: PathBuf,
    out_w: u32,
    out_h: u32,
    ppi: f64,
    /// `spec.quality or 90` unless asked for (save_array clamps it to 1..100).
    quality: i64,
    /// Asked for, and the format has it.
    lossless: bool,
    embed: Option<&'a [u8]>,
    note: String,
    /// The memory the writer may take beside the pixels (JPEG XL's asks).
    most: u64,
    cancel: &'a AtomicI32,
    started: Instant,
    phases: Phases,
}

impl Job<'_> {
    /// `save_pixels`: hand the pixels to the format's writer, which writes
    /// the `.part` file and removes it on any failure.
    fn save_pixels(&mut self, pixels: &View) -> Result<(), Refusal> {
        if let Some(path) = &self.req.dump_pixels {
            dump(path, pixels)?;
        }
        let t = Instant::now();
        let r = match self.req.fmt.key {
            "png" => png::write(&self.part, pixels, self.embed, self.ppi, self.req.threads, self.cancel).map(drop),
            "jpeg" => {
                let mut times = jpeg::Times::default();
                let r = jpeg::write_from(
                    &self.part,
                    pixels,
                    self.quality,
                    self.req.subsampling_u32(),
                    self.embed,
                    self.ppi,
                    self.req.threads,
                    self.cancel,
                    &mut times,
                );
                self.phases.count_ms = times.count_ms;
                self.phases.count_start = times.count_start;
                r.map(drop).map_err(|stop| jpeg::refusal(stop, self.cancel))
            }
            "tiff" => tiff::write(
                &self.part,
                pixels,
                self.embed,
                self.ppi,
                self.req.threads,
                self.req.bigtiff_from,
                self.cancel,
            )
            .map(drop),
            "jxl" => {
                let settings = jxl::Settings::new(self.quality, self.lossless);
                jxl::write(&self.part, pixels, settings, self.req.threads, self.most, self.cancel)
            }
            key => Err(Refusal::NotYet(NotYet::Format(formats::save(key).map_or(key, |f| f.name())))),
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
        let at = if self.req.part.is_some() {
            &self.part
        } else {
            let t = Instant::now();
            target::replace(&self.part, self.out).map_err(Refusal::Words)?;
            self.phases.replace_ms = Some(ms_since(t));
            self.out
        };
        let bytes = std::fs::metadata(long_path(at)).map(|m| m.len()).unwrap_or(0);
        Ok(Saved {
            path: at.to_path_buf(),
            width: self.out_w,
            height: self.out_h,
            ppi: self.ppi,
            bytes,
            seconds: self.started.elapsed().as_secs_f64(),
            resampler,
            colour: self.note,
            from_ram: true,
            format: self.req.fmt.label,
            phases: self.phases,
        })
    }

    /// `_converted_to_srgb`, in place: the engine's port of LittleCMS, or
    /// "not yet" where it can't match libvips (A.3 row 5).
    fn convert(&mut self, rgb: &mut [u8], icc: Option<&[u8]>, grey: bool) -> Result<(), Refusal> {
        let not_yet = || {
            let profile = crate::colour::profile_name(icc).ok().flatten();
            Refusal::NotYet(NotYet::Colour { profile })
        };
        let t = Instant::now();
        let to_srgb = match crate::colour::plan_saving(icc, grey) {
            Ok(Some(t)) => t,
            // (colour_plan said convert: the engine's own test disagrees.)
            Ok(None) | Err(_) => return Err(not_yet()),
        };
        to_srgb.convert_frame(rgb, self.out_w as usize).map_err(Refusal::Words)?;
        self.phases.colour_ms = Some(ms_since(t));
        Ok(())
    }
}

/// Steps 3 to 8 of the decision tree: what the header and the request
/// decide, before any pixel is read. `ram`: the free memory the room checks
/// see (None: `available_ram()` when asked).
struct Steps<'a> {
    icc: Option<&'a [u8]>,
    /// (cx, cy, w, h) and the angle.
    b: [f64; 4],
    angle: f64,
    out_w: u32,
    out_h: u32,
    ppi: f64,
    embed: Option<&'a [u8]>,
    convert: bool,
    note: String,
    part: PathBuf,
    raw: u64,
    working: f64,
    /// The free memory the room checks see; None: `available_ram()` each time.
    ram: Option<u64>,
}

impl Steps<'_> {
    /// `room(held)`: `working + held <= available_ram() * RAM_SHARE`.
    fn room(&self, held: f64) -> bool {
        self.working + held <= self.ram.unwrap_or_else(available_ram) as f64 * RAM_SHARE
    }

    /// The free memory once `held` bytes of pixels have been made.
    fn left(&self, held: u64) -> u64 {
        self.ram.map_or_else(available_ram, |ram| ram.saturating_sub(held))
    }
}

fn steps<'a>(h: &'a Header, req: &Request, out: &Path, lossless: bool, ram: Option<u64>) -> Result<Steps<'a>, Refusal> {
    let spec = req.fmt;
    let (sw, sh, grey) = (h.width, h.height, h.grey);

    // 3. The picture's profile (vips_image sets it when there is one).
    let icc = h.icc.as_deref().filter(|i| !i.is_empty());

    // 4. Box and size.
    let (b, angle) = match req.box_ {
        Some(b) => (b, req.angle),
        None => ([sw as f64 / 2.0, sh as f64 / 2.0, sw as f64, sh as f64], 0.0),
    };
    let (out_w, out_h) = match req.out_size {
        Some(size) => size,
        None => (round_half_even(b[2]).max(0.0) as u32, round_half_even(b[3]).max(0.0) as u32),
    };
    check_size(spec, out_w as u64, out_h as u64, Some(lossless)).map_err(Refusal::Words)?;
    if out_w == 0 || out_h == 0 {
        // A box under half a pixel wide: native.resize refuses it and Python
        // goes on to libvips (or trips over the zero), never to a file.
        let words = format!("can't make a picture of {out_w} x {out_h} pixels");
        return Err(Refusal::NotYet(NotYet::Core { what: CoreWhat::Resampler, words }));
    }

    // 5. ppi.
    let ppi = req.ppi.unwrap_or_else(|| h.ppi.and_then(sane_ppi).unwrap_or(96.0));

    // 6. Colour.
    let plan = match colour_plan(icc, req.colour, spec, grey, lossless) {
        Ok(p) => p,
        Err(_) => {
            let profile = crate::colour::profile_name(icc).ok().flatten();
            return Err(Refusal::NotYet(NotYet::Colour { profile }));
        }
    };
    let embed: Option<&[u8]> = match plan.embed {
        Embed::Nothing => None,
        Embed::Srgb => Some(srgb_profile_bytes()),
        Embed::Source => icc,
    };

    // 7. Threads, the part file, memory.
    let out_file = long_path(out);
    let part = req.part.as_deref().map_or_else(|| target::part_path(&out_file), long_path);
    let raw = out_w as u64 * out_h as u64 * 3;
    let working = spec.working_memory(raw as f64, lossless, req.threads);

    // 8. Better to hear now that the file can't go there than after a long
    // encode. (`reading` is None: the picture is held in memory.)
    if req.part.is_none() {
        target::check_there(out, None).map_err(Refusal::Words)?;
    }
    target::check_folder(out, req.folder_tried).map_err(Refusal::Words)?;

    Ok(Steps {
        icc,
        b,
        angle,
        out_w,
        out_h,
        ppi,
        embed,
        convert: plan.convert,
        note: plan.note,
        part,
        raw,
        working,
        ram,
    })
}

/// `imaging.export_image(store, out, ...)` for a picture held in `frame`,
/// which `store` is loading (or has loaded) into. Waits for the load, or
/// (JPEG, TIFF and JPEG XL on the shortest road, §6) encodes while it runs.
pub fn export(store: &Store, frame: &Frame, req: &Request, out: &Path, cancel: &AtomicI32) -> Result<Saved, Refusal> {
    // 1. The format (the parser has checked the key) and its settings.
    let spec = req.fmt;
    if !WRITERS.contains(&spec.key) {
        return Err(Refusal::NotYet(NotYet::Format(spec.name())));
    }
    let lossless = req.lossless && spec.lossless;
    let quality = req.quality.map_or(if spec.quality != 0 { spec.quality as i64 } else { 90 }, i64::from);
    let h = store.header();
    let (sw, sh, grey) = (h.width, h.height, h.grey);

    // §6: steps 3-8 worked out while the load runs. When they lead to the
    // shortest road with room, the encode follows the load; any other
    // answer (a refusal included) is worked out again once the load has
    // ended, so that the load's error comes first, as in Python.
    if let Some(saved) = follow::try_follow(store, frame, req, out, cancel, lossless, quality) {
        return saved;
    }

    // 2. The store: wait, raise its error, refuse a partial load. Native
    // holds every picture it opens (a TooBig one is refused at open), so
    // `in_ram` is always true.
    let waited = Instant::now();
    wait_for_load(store, cancel)?;
    let wait_ms = ms_since(waited);
    let started = Instant::now();
    if (frame.width(), frame.height()) != (sw, sh) {
        return Err(Refusal::Words(Error::internal("the frame is not the picture's size")));
    }
    // SAFETY: the load that writes the frame has finished (wait_for_load).
    let full = View { data: unsafe { frame.rows_shared() }, stride: frame.stride(), w: sw, h: sh };

    // 3-8.
    let s = steps(h, req, out, lossless, req.ram)?;
    let (b, angle, out_w, out_h, raw, working, convert, icc) =
        (s.b, s.angle, s.out_w, s.out_h, s.raw, s.working, s.convert, s.icc);
    let room = |held: f64| s.room(held);
    // Without room for the pixels libvips streams JPEG, PNG and TIFF; for
    // the others Python says what it would take, `need`.
    let no_room = |need: f64| {
        if STREAMED.contains(&spec.key) {
            Refusal::NotYet(NotYet::Memory)
        } else {
            let ram = req.ram.unwrap_or_else(available_ram);
            Refusal::Words(memory_error(spec, out_w.into(), out_h.into(), lossless, need, ram))
        }
    };

    let mut job = Job {
        req,
        out,
        part: s.part.clone(),
        out_w,
        out_h,
        ppi: s.ppi,
        quality,
        lossless,
        embed: s.embed,
        note: s.note.clone(),
        most: s.left(0),
        cancel,
        started,
        phases: Phases { wait_ms: Some(wait_ms), ..Phases::default() },
    };

    // 9. The shortest road: the pixels in memory go straight to the encoder.
    if is_level(angle) && !convert && saver(spec) == "array" {
        let (x, y, w, hh) = axis_crop_pixels(b, sw, sh);
        if (w, hh) == (out_w, out_h) {
            // (The native writers read a crop in place: nothing is copied.)
            if room(0.0) {
                job.save_pixels(&full.crop(x, y, w, hh))?;
                return job.finish(None);
            }
            return Err(no_room(working));
        }
    }

    // 10. Memory before the picture is made.
    if over_limit(raw as f64) || !room(raw as f64) {
        return Err(no_room(working + raw as f64));
    }

    // 11. What makes the pixels.
    let level = is_level(angle);
    let (x, y, w, hh) = axis_crop_pixels(b, sw, sh);
    let resampler = !level || (out_w, out_h) != (w, hh);

    // 12. dfv_core makes them, when there is room to hold them.
    if resampler {
        let copy = if level {
            0
        } else {
            // (Python's ValueError when the box lies outside the picture.)
            turn_copy_bytes(sw, sh, b, angle, out_w).map_err(Refusal::Words)?
        };
        let again = if convert { raw } else { 0 };
        let held = raw as f64 + (copy as f64 - working).max(again as f64);
        if over_limit(raw.max(copy) as f64) || !room(held) {
            return Err(Refusal::NotYet(NotYet::Memory));
        }
        let t = Instant::now();
        let made = if level {
            native_resized(&full.crop(x, y, w, hh), out_w, out_h, req.linear, req.threads, cancel)
                .map_err(|e| resample_refused(e, cancel))
        } else {
            native_turned(&full, b, angle, out_w, out_h, req.linear, req.threads, cancel).map_err(|e| match e {
                TurnFailed::Python(e) => Refusal::Words(e),
                TurnFailed::Core(e) => resample_refused(e, cancel),
            })
        };
        let mut made = made?;
        job.phases.resample_ms = Some(ms_since(t));
        if cancelled(cancel) {
            return Err(Refusal::Cancelled);
        }
        if convert {
            // Converted in place: no second copy (D4).
            job.convert(&mut made, icc, grey)?;
        }
        let view = View { data: &made, stride: out_w as usize * 3, w: out_w, h: out_h };
        job.most = s.left(raw);
        job.save_pixels(&view)?;
        drop(made);
        return job.finish(Some("dfv_core"));
    }

    // 13. Level, the crop's own size, but converted: a copy of the crop
    // (the `raw` bytes step 10 made room for), converted in place.
    let mut copy = geometry::pixels(out_w, out_h).map_err(|e| resample_refused(e, cancel))?;
    let crop = full.crop(x, y, w, hh);
    let row = w as usize * 3;
    for (yy, dst) in copy.chunks_exact_mut(row).enumerate() {
        let at = yy * crop.stride;
        dst.copy_from_slice(&crop.data[at..at + row]);
    }
    job.convert(&mut copy, icc, grey)?;
    let view = View { data: &copy, stride: row, w: out_w, h: out_h };
    job.most = s.left(raw);
    job.save_pixels(&view)?;
    drop(copy);
    // 14. In place.
    job.finish(None)
}
