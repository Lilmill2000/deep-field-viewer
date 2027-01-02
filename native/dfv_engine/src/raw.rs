//! A camera RAW's sensor data, developed by the flashraw crate (item F10;
//! the rules are PHASE6_DESIGN 5.2's). flashraw-formats is the vendored copy
//! that finds Canon's white level in the file's own samples.
//!
//! At open only the header is read: the size, whether the shape fits the
//! camera's own preview, whether the file ends where it says. The sensor data
//! is developed at load, straight before the rows are wanted, on dfv_core's
//! pool, and can be cancelled. (A file that seems cut short, or whose size
//! only the development tells, is developed at open.)
//!
//! What stands in when it can't be developed:
//! - for data that is cut short or damaged the camera's preview, which is
//!   whole, then what could be developed. The system's codec comes last:
//!   Windows' shows such a file with the bad part made up or in noise, without
//!   a word (10 of 29 cut samples and a CR2 damaged half-way, 2026-12-21).
//! - for a file that holds a finished picture and no sensor data (a TIFF with a
//!   DNG's version in it) the TIFF reader, on every system.
//! - for a variety flashraw doesn't read the system's codec (Linux has none:
//!   `small::raw_by_system`), then the preview.
//! - for too little memory (P6-F20b) the development some rows at a time (`ByRows`,
//!   `big::plan`), then on one thread, then the camera's preview, with a note; then it is refused with the
//!   words of the other whole-file readers. An allocation that fails would end the program, so the need is
//!   checked against free memory first, at open and again at load, where it
//!   stays promised until the development ends (`room`).
//!
//! Where a much smaller picture is made of it (`How::enough`) the camera's own JPEG
//! will do, if it is large enough and shows the same (`plan_smaller`).
//!
//! `DFV_RAW=windows` reads RAW with Windows' codec alone, as before F10: for
//! one release, should a camera's files come out wrong. (On Windows only.)

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use flashraw::low_level::formats::canon::levels;
use flashraw::low_level::formats::exif;
use flashraw::own::OwnRows;
use flashraw::{
    lens, Bands, CancelToken, Compression, CorruptReason, DecodeOptions, Error as RawError, FlashRaw, FrameInfo, Highlights, Limits, OutputFormat,
    PreviewEncoding, RawFrame, RawPixelData, SampleFormat, SensorLayout,
};

use crate::budget::{available_ram, Budget};
use crate::error::{Error, ErrorKind};
use crate::jpeg::scaled::Smaller;
use crate::jpeg::segments::read_header;
use crate::mapped::Mapped;
use crate::messages;
use crate::planner::Planned;
use crate::raw_preview::{find_in, RawPreview};
use crate::room::Room;
use crate::sink::{upright_size, Frame};
use crate::small::{self, Decoded, Refused, Samples, SYSTEM};
use crate::sniff::{is_raw_ext, Kind};
use crate::store::{Header, Plan, Store, Whole};
use crate::work::{next_reader, panic_error, run_tasks, stopping};
use crate::{BAND, RAM_SHARE};

/// The kind can be opened: on every system (P6-S4), as nothing here is any one's own.
pub const READY: bool = true;

/// The reader's name in the status line.
pub const HOW: &str = "camera RAW via flashraw";

/// Bytes a development on `threads` threads holds at its peak, the finished
/// rows not counted: measured on 23 files with 1 to 64 threads (the tests
/// below, PHASE6_DESIGN 5.2). `square`: as for `Look::foreseen`; `lens`: with
/// a lens correction.
fn held(f: &FrameInfo, square: bool, lens: bool, threads: usize) -> u128 {
    let (width, threads) = (f.width as u128, threads as u128);
    let samples = width * f.height as u128 * f.cpp.max(1) as u128;
    // Each thread that makes up the colours between the samples has a strip
    // of its own: 64 rows and their neighbours in floating point, and the
    // planes of the piece it is at.
    let strips = threads * (80 * 4 * width + (2 << 20));
    let most = if !square {
        // Resampled in floating point, to as many as two pixels a sample.
        samples * 48 + strips
    } else if lens {
        // The correction reads and writes bands of 64 rows for each thread.
        samples * 7 + (64 * threads).clamp(256, 1024) * 36 * width
    } else if f.cfa.is_none() && f.cpp >= 3 {
        samples * 6
    } else {
        // While it unpacks the samples, or while it develops them.
        (samples * 8).max(samples * 6 + strips)
    };
    // (Samples stored in floating point take four bytes more each.)
    let float = if f.sample_format == SampleFormat::F32 { samples * 4 } else { 0 };
    most + float + (16 << 20)
}

/// The threads flashraw works on: all of the pool it is called on, however
/// many workers were asked for; or, with one worker, that one.
fn threads(workers: usize) -> usize {
    if workers > 1 {
        dfv_core::api::pool_threads()
    } else {
        1
    }
}

/// How often a cancel is looked for while flashraw works.
const LOOK: Duration = Duration::from_millis(4);

/// Whether RAW goes to flashraw at all (`DFV_RAW=windows`, on Windows: it does not).
fn wanted() -> bool {
    READY && (!cfg!(windows) || std::env::var_os("DFV_RAW").is_none_or(|v| !v.eq_ignore_ascii_case("windows")))
}

/// The longest side a preview has at least; anything smaller is a thumbnail,
/// which stands in for no picture.
const PREVIEW_MIN: u32 = 1000;

/// A picture with more than one sample in this many lost to damage counts as
/// not developed (one of 60 tiles lost stays a picture, with a warning).
const LOST: u64 = 20;

/// Why flashraw gave no picture.
enum Failed {
    /// The sensor data is damaged, or not all of it is in the file.
    Damaged {
        said: String,
        /// Not all is in the file: how long that must have been, as far as
        /// its header tells.
        cut: Option<u64>,
        /// What could be developed, black where the data is missing.
        part: Option<Box<RawFrame>>,
    },
    /// The file as a whole is one flashraw doesn't read: its words.
    Unread(String),
    /// It holds a finished picture, not a camera's sensor data.
    Finished,
    /// An answer no other reader changes (too little memory, cancelled).
    Final(Error),
}

const FINISHED: &str = "the file holds a finished picture, not a camera's sensor data";

/// flashraw's error from reading the header (`data` false) or the data.
fn failed(e: RawError, data: bool) -> Failed {
    match &e {
        RawError::Cancelled => Failed::Final(Error::cancelled()),
        RawError::OutOfMemory(_) => Failed::Final(Error::memory(messages::NO_MEMORY_TO_READ)),
        RawError::CorruptFile { .. } if data || e.truncation().is_some() => Failed::Damaged {
            said: e.to_string(),
            cut: e.truncation().map(|t| t.offset.saturating_add(t.expected)),
            part: None,
        },
        _ => Failed::Unread(e.to_string()),
    }
}

/// What it unwound with: it had no memory for a buffer, or has a fault.
#[cold]
#[inline(never)]
fn panicked(panic: Box<dyn std::any::Any + Send>) -> Failed {
    let e = panic_error(panic);
    if e.kind == ErrorKind::Memory { Failed::Final(e) } else { Failed::Unread(e.reason) }
}

/// What the header says.
struct Look {
    width: u32,
    height: u32,
    /// The developed picture will have this size. Not sure for a file that
    /// seems cut short, nor on sensors whose samples lie askew or are not
    /// square (a few old Fujifilm and Kodak bodies: flashraw brings them to
    /// square pixels, and says the size after).
    foreseen: bool,
    /// Bytes the development holds beside the finished rows, on the
    /// workers `look` was told.
    need: u128,
    preview: Option<RawPreview>,
}

/// flashraw's limits, which end at 320 million samples (a picture of three a pixel at 107
/// megapixels), as wide as a file of `len` bytes can fill. What the memory holds is
/// looked at before anything is decoded.
fn limits(len: usize) -> Limits {
    let usual = Limits::default();
    usual.with_max_samples(usual.max_samples.max(len as u64 * 16))
}

#[inline(never)]
fn open(data: &[u8]) -> Result<FlashRaw<'_>, RawError> {
    FlashRaw::open_with(data, limits(data.len()))
}

/// The options every development starts from.
#[inline(never)]
fn options(raw: &FlashRaw, output: OutputFormat) -> DecodeOptions {
    let mut o = DecodeOptions::new(output);
    o.limits = limits(raw.bytes().len());
    // The new white levels keep the brightness they had, but a lower one is
    // not made up for so far that blown parts end as grey (EOS M and M3:
    // the camera's JPEG is the brighter one, too).
    o.exposure = levels::exposure(raw.metadata()).max(-raw.tone_exposure().max(0.0)) as f32;
    if raw.frame_info().compression == Compression::CanonSraw {
        // Developed by the camera already: blown parts carry its white
        // balance, blue far below white, and would come out tinted.
        o.highlights = Highlights::Neutral;
    }
    // Only where the result was seen to meet the camera's JPEG (rule 7).
    let make = raw.metadata().make.to_ascii_uppercase();
    if ["NIKON", "OLYMPUS", "OM DIGITAL", "OM SYSTEM", "PANASONIC"].iter().any(|m| make.starts_with(m)) {
        o.lens_correction = Some(lens::LensCorrectionOptions { policy: lens::LensPolicy::Camera, ..Default::default() });
    }
    o
}

/// The largest JPEG among the previews flashraw lists, inside the `len`
/// bytes there are. (Its colours: as the RAW's EXIF has it, which not every maker
/// says all in; `find_in` knows more of the common ones.)
///
/// An error when there was no memory for the EXIF, in which some cameras have a maker's note
/// of megabytes. (What this small, short need takes is asked for where it is taken, never by
/// a `Room`: beside a development that would count what that has taken by now twice.)
fn preview_in(raw: &FlashRaw, len: usize) -> Result<Option<RawPreview>, Error> {
    let found = raw
        .previews()
        .iter()
        .filter(|p| p.encoding == PreviewEncoding::Jpeg && p.width > 0 && p.height > 0)
        .filter(|p| p.offset.checked_add(p.length).is_some_and(|end| end <= len as u64))
        .max_by_key(|p| p.width as u64 * p.height as u64)
        .map(|p| RawPreview {
            offset: p.offset,
            len: p.length,
            width: p.width,
            height: p.height,
            orientation: p.orientation.exif() as u8,
            ifd: u8::MAX,
            adobe_rgb: crate::colour::adobe_rgb::said_by(raw.exif_bytes()),
        });
    if exif::no_room() { Err(Error::memory(messages::NO_MEMORY_TO_READ)) } else { Ok(found) }
}

/// The preview of a file of `data` in which `find_in` finds none, or a thumbnail. The
/// header is read for it, nothing decoded.
pub(crate) fn preview_listed(data: &[u8]) -> Result<Option<RawPreview>, Error> {
    let listed = || open(data).map_or(Ok(None), |raw| preview_in(&raw, data.len()));
    catch_unwind(AssertUnwindSafe(listed)).unwrap_or(Ok(None))
}

/// Whether a TIFF of one page is a camera RAW all the same: that page is only a small
/// part of the file and not marked as a thumbnail, and sensor data that no directory
/// names lies beside it (as in Phase One's IIQ). flashraw reads the header for it, and
/// has to find a larger picture than the page; Phase One's own mark is enough by itself,
/// so that a damaged one is not shown as its thumbnail.
pub(crate) fn behind_a_small_page(file: &Path) -> bool {
    let Some(data) = Mapped::open_view(file) else { return false };
    let data = &data[..];
    let Some(page) = crate::tiff::small_first_page(&data) else { return false };
    let mark = data.get(8..16).is_some_and(|m| (&m[..4] == b"IIII" && &m[5..] == b"waR") || (&m[..4] == b"MMMM" && &m[4..7] == b"Raw"));
    let larger = || {
        let raw = open(data).ok()?;
        let crop = raw.frame_info().crop;
        Some(crop.width as u64 * crop.height as u64 > page)
    };
    mark || catch_unwind(AssertUnwindSafe(larger)).ok().flatten().unwrap_or(false)
}

/// Long side over short side.
fn shape(w: u32, h: u32) -> f64 {
    w.max(h) as f64 / w.min(h).max(1) as f64
}

/// Whether a picture of `size` can be the one the camera made `preview` of
/// (rule 4: a damaged height once gave 65,517 rows). The same shape, either
/// way up; or, as a camera crops its JPEG to the shape it is set to and
/// leaves the RAW whole, one of the shapes sensors have.
fn plausible(size: (u32, u32), preview: (u32, u32)) -> bool {
    let near = |a: f64, b: f64| (a / b - 1.0).abs() <= 0.025;
    let ours = shape(size.0, size.1);
    near(ours, shape(preview.0, preview.1)) || [1.0, 5.0 / 4.0, 4.0 / 3.0, 3.0 / 2.0, 16.0 / 9.0].iter().any(|&s| near(ours, s))
}

/// Whether the file names data past its end, by the tables its kind keeps at
/// known places (TIFF's strips and tiles, Fujifilm's header, ISO's boxes). A
/// suspicion only, as some bodies write wrong lengths: the development tells.
fn ends_early(data: &[u8]) -> bool {
    let len = data.len() as u64;
    let past = |offset: u64, size: u64| offset.checked_add(size).is_none_or(|end| end > len);
    let be32 = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64);
    if data.starts_with(b"FUJIFILM") {
        return [84, 92, 100].iter().any(|&at| matches!((be32(at), be32(at + 4)), (Some(o), Some(n)) if past(o, n)));
    }
    if data.get(4..8) == Some(b"ftyp") {
        let mut at = 0u64;
        while at + 8 <= len {
            let size = match be32(at as usize) {
                Some(0) => return false, // up to the file's end
                Some(1) => match (be32(at as usize + 8), be32(at as usize + 12)) {
                    (Some(high), Some(low)) => high << 32 | low,
                    _ => return true,
                },
                size => size.unwrap_or(0),
            };
            if size < 8 {
                return false;
            }
            at = at.saturating_add(size);
        }
        return at > len;
    }
    // TIFF, and its cousins that only have a magic number of their own.
    let little = data.starts_with(b"II");
    if !little && !data.starts_with(b"MM") {
        return false;
    }
    let number = |at: usize, bytes: usize| {
        let b = data.get(at..at.checked_add(bytes)?)?;
        let add = |v: u64, &x: &u8| v << 8 | x as u64;
        Some(if little { b.iter().rev().fold(0, add) } else { b.iter().fold(0, add) })
    };
    let mut ifds: Vec<usize> = number(4, 4).into_iter().map(|v| v as usize).collect();
    let mut seen = 0;
    while seen < ifds.len() && seen < 32 {
        let ifd = ifds[seen];
        seen += 1;
        let Some(count) = number(ifd, 2) else { return true };
        let entry = |tag: u64| (0..count as usize).map(|i| ifd + 2 + 12 * i).find(|&e| number(e, 2) == Some(tag));
        // A tag's values, up to 4096 of them.
        let values = |tag: u64| -> Vec<u64> {
            let Some(e) = entry(tag) else { return Vec::new() };
            let size = if number(e + 2, 2) == Some(3) { 2 } else { 4 };
            let n = (number(e + 4, 4).unwrap_or(0) as usize).min(4096);
            let at = if n * size <= 4 { e + 8 } else { number(e + 8, 4).unwrap_or(0) as usize };
            (0..n).map_while(|i| number(at + size * i, size)).collect()
        };
        // Strips, tiles, and Panasonic's own offset of the sensor data.
        for (offsets, lengths) in [(0x111, 0x117), (0x144, 0x145), (0x118, 0x117)] {
            if values(offsets).iter().zip(values(lengths)).any(|(&o, n)| past(o, n)) {
                return true;
            }
        }
        if data.starts_with(b"IIU") {
            // Panasonic's newest: up to 12 strips, their lengths in bits.
            let list = |tag: u64| entry(tag).and_then(|e| number(e + 8, 4)).map_or(usize::MAX - 64, |v| v as usize + 2);
            let (offsets, bits) = (list(0x44), list(0x46));
            if (0..12).any(|i| matches!((number(offsets + 4 * i, 4), number(bits + 4 * i, 4)), (Some(o), Some(n)) if past(o, n / 8))) {
                return true;
            }
        }
        ifds.extend(values(0x14A).iter().map(|&v| v as usize).filter(|&v| v > 0));
        ifds.extend(number(ifd + 2 + 12 * count as usize, 4).map(|v| v as usize).filter(|&v| v > 0));
    }
    false
}

/// The header, read: nothing is decoded. `workers`: for the development.
fn look(data: &[u8], workers: usize) -> Result<Look, Failed> {
    let read = || -> Result<Look, Failed> {
        let raw = open(data).map_err(|e| failed(e, false))?;
        let f = raw.frame_info();
        let (w, h) = (f.crop.width, f.crop.height);
        let o = options(&raw, OutputFormat::Rgba8);
        let turned = raw.metadata().orientation.exif() >= 5;
        let (width, height) = if turned { (h, w) } else { (w, h) };
        let size = |p: &RawPreview| p.width as u64 * p.height as u64;
        // (Of two alike the last: `find_in`'s, the one that is drawn first and that
        // knows what the file says of its colours.)
        let preview = preview_in(&raw, data.len()).map_err(Failed::Final)?.into_iter().chain(find_in(data)).max_by_key(size);
        let m = raw.metadata();
        if f.cfa.is_none() && m.make.is_empty() && m.model.is_empty() {
            // An ordinary picture with a DNG's version in it (one grey or RGB
            // value per pixel, no camera named): developed, it would come out
            // far too bright.
            return Err(Failed::Finished);
        }
        if width == 0 || height == 0 {
            return Err(Failed::Unread("the picture has no pixels".into()));
        }
        if let Some(p) = preview.filter(|p| !plausible((width, height), (p.width, p.height))) {
            let said = format!("the header says {width} x {height}, the camera's preview is {} x {}", p.width, p.height);
            return Err(Failed::Unread(said));
        }
        let square = f.pixel_aspect == 1.0 && f.layout != SensorLayout::OtherCfa;
        let lens = o.lens_correction.is_some() && m.lens_calibration.is_some();
        let need = held(f, square, lens, threads(workers));
        Ok(Look { width, height, foreseen: square && !ends_early(data), need, preview })
    };
    catch_unwind(AssertUnwindSafe(read)).unwrap_or_else(|p| Err(panicked(p)))
}

pub(crate) fn worth_showing(p: &RawPreview) -> bool {
    p.width.max(p.height) >= PREVIEW_MIN
}

/// The preview of a file whose sensor data flashraw finds cut short. What
/// is missing is made up with zeros, so that the header can be read: only
/// the directory is asked for.
fn preview_of_cut(data: &[u8], mut whole: u64, budget: Budget) -> Result<Option<RawPreview>, Error> {
    if let Some(p) = find_in(data).filter(worth_showing) {
        return Ok(Some(p));
    }
    // (A second strip may lie further on: three goes.)
    for _ in 0..3 {
        if whole <= data.len() as u64 || whole as f64 > budget.ram as f64 * RAM_SHARE || whole > crate::sniff::RAW_MAX {
            return Ok(None);
        }
        let mut long = Vec::new();
        long.try_reserve_exact(whole as usize).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
        long.extend_from_slice(data);
        long.resize(whole as usize, 0);
        let found = catch_unwind(AssertUnwindSafe(|| match open(&long[..]) {
            Ok(raw) => Ok(preview_in(&raw, data.len())),
            Err(e) => Err(e.truncation().map(|t| t.offset.saturating_add(t.expected))),
        }));
        match found {
            Ok(Ok(p)) => return Ok(p?.filter(worth_showing)),
            Ok(Err(Some(next))) => whole = next,
            _ => break,
        }
    }
    Ok(None)
}

/// Run `f` on dfv_core's pool with a token that follows `cancel`. flashraw
/// spreads its work over the pool it is called on; with one worker it stays
/// on one thread (`f` is told how many). All the threads it can take are
/// leased, so that a drawing meanwhile puts no helper behind a long task of
/// its and waits (PHASE4_DESIGN 3.6): it draws on its own thread.
fn on_pool<T: Send>(cancel: &AtomicI32, workers: usize, f: impl FnOnce(&CancelToken, usize) -> Result<T, Failed> + Send) -> Result<T, Failed> {
    as_this_pc();
    let token = CancelToken::new();
    let lease = dfv_core::api::pool_for(threads(workers));
    let mut out: Option<Result<T, Failed>> = None;
    let ended = (Mutex::new(false), Condvar::new());
    /// Tells the waiting thread that the work has ended, however it ends.
    struct Ends<'a>(&'a (Mutex<bool>, Condvar));
    impl Drop for Ends<'_> {
        fn drop(&mut self) {
            *self.0 .0.lock().unwrap_or_else(|p| p.into_inner()) = true;
            self.0 .1.notify_all();
        }
    }
    let on_the_pool = lease.current_thread_index().is_some();
    let ran = catch_unwind(AssertUnwindSafe(|| {
        if on_the_pool {
            // (Waiting here could wait for this very thread.)
            out = Some(f(&token, workers));
            return;
        }
        lease.in_place_scope(|s| {
            s.spawn(|_| {
                let _ends = Ends(&ended);
                out = Some(f(&token, workers));
            });
            let mut done = ended.0.lock().unwrap_or_else(|p| p.into_inner());
            while !*done {
                if cancel.load(Ordering::Relaxed) != 0 {
                    token.cancel();
                }
                done = ended.1.wait_timeout(done, LOOK).unwrap_or_else(|p| p.into_inner()).0;
            }
        });
    }));
    match (ran, out) {
        (Err(panic), _) => Err(panicked(panic)),
        (Ok(()), Some(r)) => r,
        (Ok(()), None) => Err(Failed::Unread("the reader stopped".into())),
    }
}

/// The sensor data of `data` developed in the form `output`, upright. The
/// caller has the `Room` for it.
fn develop(data: &[u8], output: OutputFormat, cancel: &AtomicI32, workers: usize) -> Result<RawFrame, Failed> {
    develop_into(data, output, None, cancel, workers)
}

/// `develop`; of `Rgba8` the pixels go to `own`, without the alpha, where that can be done as
/// they are made (P6-R5z): the frame has none then, `in_place`.
fn develop_into(data: &[u8], output: OutputFormat, own: Option<Arc<OwnRows>>, cancel: &AtomicI32, workers: usize) -> Result<RawFrame, Failed> {
    on_pool(cancel, workers, |token, workers| {
        let run = || {
            let raw = levels::measured(token, || open(data)).map_err(|e| failed(e, true))?;
            let mut o = options(&raw, output).with_cancel(token.clone());
            o.threads = (workers <= 1).then_some(1);
            o.own = own;
            raw.decode(o).map_err(|e| failed(e, true))
        };
        let frame = if workers <= 1 { flashraw::low_level::core::par::sequential(run) } else { run() }?;
        let lost: u64 = frame.warnings.iter().map(|w| w.samples_filled).sum();
        let cut = frame.warnings.iter().find_map(|w| match &w.reason {
            CorruptReason::Truncated(t) => Some(t.offset.saturating_add(t.expected)),
            _ => None,
        });
        let samples = frame.width as u64 * frame.height as u64;
        if cut.is_none() && lost <= samples / LOST {
            return Ok(frame);
        }
        let said = match cut {
            Some(whole) => format!("the sensor data ends at byte {whole}, the file at {}", data.len()),
            None => format!("{lost} of {samples} samples are damaged"),
        };
        // (Next to nothing left is no picture either.)
        let part = (lost < samples - samples / LOST).then(|| Box::new(frame));
        Err(Failed::Damaged { said, cut, part })
    })
}

fn in_place(f: &RawFrame) -> bool {
    f.as_u8().is_some_and(|px| px.is_empty())
}

/// flashraw looks at the CPU itself: what it can't see of the PC it is told, once.
fn as_this_pc() {
    static TOLD: std::sync::Once = std::sync::Once::new();
    TOLD.call_once(|| {
        use dfv_core::api::{cpu_level, usable_cpus};
        flashraw::low_level::formats::few::two_cores(usable_cpus() <= 2);
        if cfg!(target_arch = "x86_64") && cpu_level() < 3 {
            flashraw::own::without_avx2(); // (`DFV_SIM_CPU`)
        }
    });
}

/// A planned RAW: its file, and what its header said.
struct Sensor {
    data: Mapped,
    /// `Header::path` and the extension the system's codec is told.
    path: PathBuf,
    ext: String,
    look: Look,
    /// `look.need` is that of one thread.
    alone: bool,
    /// The reader that gave the picture, when it was not flashraw.
    how: Mutex<Option<String>>,
}

impl Whole for Sensor {
    fn spreads(&self) -> bool {
        true
    }

    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        let workers = if self.alone { 1 } else { workers };
        let w = self.look.width as usize;
        if out.len() != w * self.look.height as usize * 3 {
            return Err(Error::internal("the picture and the frame differ in size"));
        }
        // (Held until the developed picture has gone, too: who waits for room
        // finds that free.)
        let room = Room::take(self.look.need, cancel)?;
        // SAFETY: `out` is touched again only once the develop has ended.
        let own = Some(Arc::new(unsafe { OwnRows::new(out) }));
        let failed = match develop_into(&self.data, OutputFormat::Rgba8, own, cancel, workers).and_then(|f| self.right_size(f)) {
            Ok(f) => {
                if !in_place(&f) {
                    without_alpha(pixels(&f)?, out, w, cancel, workers)?;
                }
                return Ok(f.is_incomplete().then(|| messages::DAMAGED_PART.to_string()));
            }
            // (What there is of it is wanted apart: `out` is for the others first.)
            Err(Failed::Damaged { part: Some(f), .. }) if in_place(&f) => match develop(&self.data, OutputFormat::Rgba8, cancel, workers) {
                Err(failed) => failed,
                Ok(_) => Failed::Unread("it was damaged, and then it was not".into()),
            },
            Err(failed) => failed,
        };
        drop(room);
        if cancel.load(Ordering::Relaxed) != 0 {
            return Err(Error::cancelled());
        }
        self.rescue(out, failed, cancel, workers)
    }

    fn how(&self) -> Option<String> {
        self.how.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl Sensor {
    fn right_size(&self, f: RawFrame) -> Result<RawFrame, Failed> {
        let (w, h) = (self.look.width, self.look.height);
        if (f.width, f.height) == (w, h) {
            return Ok(f);
        }
        Err(Failed::Unread(format!("a picture of {} x {} where the header says {w} x {h}", f.width, f.height)))
    }

    /// flashraw failed on a file whose header it had read: the others, in
    /// the size the picture was given (see the top of this file).
    fn rescue(&self, out: &mut [u8], failed: Failed, cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        let (said, cut, part, damaged) = match failed {
            Failed::Final(e) => return Err(e),
            Failed::Damaged { said, cut, part } => (said, cut.is_some(), part.and_then(|f| self.right_size(*f).ok()), true),
            Failed::Unread(said) => (said, false, None, false),
            Failed::Finished => (FINISHED.into(), false, None, false),
        };
        next_reader();
        let mut said = vec![format!("flashraw: {said}")];
        let budget = Budget { ram: available_ram(), workers };
        let flawed = if cut { messages::INCOMPLETE } else { messages::DAMAGED_PART };
        for preview in [damaged, !damaged] {
            if cancel.load(Ordering::Relaxed) != 0 {
                return Err(Error::cancelled());
            }
            if preview {
                match self.by_preview(out, budget, cancel) {
                    Ok(how) => {
                        self.read_by(how);
                        return Ok(Some(messages::raw_is_preview(cut)));
                    }
                    Err(why) => said.extend(why),
                }
                if let Some(f) = &part {
                    without_alpha(pixels(f)?, out, self.look.width as usize, cancel, workers)?;
                    return Ok(Some(flawed.to_string()));
                }
            } else {
                match stopping(cancel, || self.by_system(out, budget)) {
                    Ok(how) => {
                        self.read_by(how);
                        return Ok(damaged.then(|| flawed.to_string()));
                    }
                    Err(_) if cancel.load(Ordering::Relaxed) != 0 => return Err(Error::cancelled()),
                    Err(why) => said.push(why),
                }
            }
        }
        Err(unreadable(said))
    }

    fn read_by(&self, how: String) {
        *self.how.lock().unwrap_or_else(|p| p.into_inner()) = Some(how);
    }

    /// The picture of the system's codec. Windows' has edges a few pixels
    /// wider than the camera's: its middle.
    fn by_system(&self, out: &mut [u8], budget: Budget) -> Result<String, String> {
        let (w, h) = (self.look.width as usize, self.look.height as usize);
        let (d, how) = small::raw_by_system(&self.data, &self.ext, budget).map_err(words)?;
        let over = |have: usize, want: usize| have.checked_sub(want).filter(|&d| d <= (want / 25).max(16));
        let (Some(dx), Some(dy)) = (over(d.width, w), over(d.height, h)) else {
            return Err(format!("{SYSTEM}: a picture of {} x {} where the header says {w} x {h}", d.width, d.height));
        };
        let (rgb, _) = small::to_rgb8(&d).map_err(|e| e.reason)?;
        for (row, have) in out.chunks_exact_mut(w * 3).zip(rgb.chunks_exact(d.width * 3).skip(dy / 2)) {
            row.copy_from_slice(&have[dx / 2 * 3..][..w * 3]);
        }
        Ok(how)
    }

    /// The camera's preview, brought to the picture's size and, as the
    /// picture has no profile, to sRGB; the error is what its reader said, if
    /// there is a preview at all.
    fn by_preview(&self, out: &mut [u8], budget: Budget, cancel: &AtomicI32) -> Result<String, Option<String>> {
        let p = self.look.preview.filter(worth_showing).ok_or(None)?;
        let said = |e: Error| Some(format!("the camera's preview: {}", e.reason));
        let store = Store::open_preview(&self.path, &p, budget).map_err(said)?;
        let (w, h) = (self.look.width, self.look.height);
        let (pw, ph) = (store.header().width, store.header().height);
        if (pw as f64 * h as f64 / (ph as f64 * w as f64) - 1.0).abs() > 0.025 {
            return Err(Some(format!("the camera's preview: {pw} x {ph}, another shape")));
        }
        let frame = store.frame().map_err(said)?;
        store.load(&frame).map_err(said)?;
        // SAFETY: the load has ended; nothing writes the frame.
        let rows = unsafe { frame.rows_at(0, ph) };
        if (pw, ph) == (w, h) {
            out.copy_from_slice(rows);
        } else {
            let (from, to) = (pw as usize * 3, w as usize * 3);
            let whole = [0.0, 0.0, pw as f64, ph as f64];
            dfv_core::api::resize_rgb8(rows, from, pw, ph, whole, out, to, w, h, 0, 0, budget.workers as i32, cancel)
                .map_err(|e| Some(format!("the camera's preview: {}", e.message)))?;
        }
        // (After the scaling, as the window does with the preview it draws first. With
        // a profile that can't be used the numbers stay as they are.)
        if let Ok(Some(to)) = crate::colour::plan(store.header().icc.as_deref(), store.header().grey) {
            to.convert_frame(out, w as usize).map_err(said)?;
        }
        Ok(preview_how(store.header()))
    }
}

/// A RAW as `ByRows` takes it: its size as stored, and what its rows take.
pub(crate) struct Shape {
    pub width: usize,
    pub height: usize,
    /// EXIF's.
    pub turn: u8,
    frame: FrameInfo,
    lens: bool,
    /// `Bands`': the rows decoded together, 0 for all.
    unit: usize,
    margin: usize,
    /// The file's length.
    len: usize,
}

/// `data` for a development of some rows at a time.
#[inline(never)]
fn open_bands(data: &[u8]) -> Result<Bands<'_>, Failed> {
    let raw = open(data).map_err(|e| failed(e, true))?;
    let o = options(&raw, OutputFormat::Rgba8);
    Bands::new(raw, o).map_err(|e| failed(e, true))?.ok_or_else(|| Failed::Unread("not by rows".into()))
}

/// None: it isn't one, or can only be developed whole.
pub(crate) fn shape_of(data: &[u8], ext: &str) -> Option<Shape> {
    if !wanted() || !is_raw_ext(ext) {
        return None;
    }
    look(data, 1).ok()?;
    let read = || {
        let bands = open_bands(data).ok()?;
        let f = bands.raw().frame_info().clone();
        let turn = bands.raw().metadata().orientation.exif() as u8;
        let (unit, margin, lens) = (bands.unit() as usize, bands.margin() as usize, bands.corrected());
        (f.pixel_aspect == 1.0).then(|| Shape { width: f.crop.width as usize, height: f.crop.height as usize, turn, frame: f, lens, unit, margin, len: data.len() })
    };
    catch_unwind(AssertUnwindSafe(read)).ok()?
}

impl Shape {
    /// What is held to develop `rows` rows at a time, the RGB made of them not counted.
    /// `sparing`: as `ByRows` has it. (Measured on the 22 files of the tests below, one of
    /// 150 megapixels in one strip, and pieces of it: 2 to 60% less than this.)
    pub fn takes(&self, rows: usize, threads: usize, sparing: bool) -> u128 {
        self.samples(rows, sparing) + self.work(rows, threads)
    }

    /// Of that the sensor's samples, as they are unpacked.
    fn samples(&self, rows: usize, sparing: bool) -> u128 {
        let (width, height) = (self.frame.width as u128, self.frame.height as usize);
        let line = width * self.frame.cpp.max(1) as u128 * if self.frame.sample_format == SampleFormat::F32 { 4 } else { 2 };
        match self.unit {
            // (While it unpacks: as `held` counts it; or the samples, and as much for the
            // decoder: its own copy of the file's stream, or of the samples.)
            0 if sparing => line * height as u128 + (line * height as u128).max(self.len as u128),
            0 => line * height as u128 * 4,
            // (Those there already, those to come, and both together.)
            unit => line * (((rows + 2 * self.margin).div_ceil(unit) + 1) * unit).min(height) as u128 * 2,
        }
    }

    /// And what they are developed with.
    fn work(&self, rows: usize, threads: usize) -> u128 {
        let width = self.frame.width as u128;
        let strips = threads as u128 * (80 * 4 * width + (2 << 20));
        let lens = if self.lens { (64 * threads as u128).clamp(256, 1024) * 36 * width } else { 0 };
        rows as u128 * width * 4 + strips + lens + 256 * width + (16 << 20)
    }
}

/// The development of a RAW too big for the memory, for some rows at a time.
pub(crate) struct ByRows {
    /// (Before the file it reads.)
    bands: Mutex<Option<Bands<'static>>>,
    data: Arc<Mapped>,
    shape: Shape,
    threads: usize,
    /// `Bands`': the samples unpacked in the least memory.
    sparing: bool,
    /// Samples lost to damage, and whether the file ends too early.
    lost: Mutex<(u64, bool)>,
}

impl ByRows {
    pub(crate) fn new(data: Arc<Mapped>, shape: Shape, threads: usize, sparing: bool) -> ByRows {
        ByRows { bands: Mutex::new(None), data, shape, threads, sparing, lost: Mutex::default() }
    }

    /// RGB of rows `y0..y1` of the picture as stored into `out`, packed.
    pub(crate) fn rows(&self, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let token = CancelToken::new();
        let mut held = self.bands.lock().unwrap_or_else(|p| p.into_inner());
        // (One that failed or was stopped begins anew.)
        let bands = held.take();
        // (Not waited for: whoever has it may wait for these rows.)
        let samples = if self.shape.unit == 0 && bands.is_some() { 0 } else { self.shape.samples(y1 - y0, self.sparing) };
        let need = (samples + self.shape.work(y1 - y0, self.threads)).saturating_sub(bands.as_ref().map_or(0, |b| b.held_bytes()) as u128);
        let _room = Room::now_held(need as u64).ok_or_else(|| Error::memory(messages::NO_MEMORY_TO_READ))?;
        let work = || -> Result<(RawFrame, Bands<'static>), Failed> {
            let mut bands = match bands {
                Some(bands) => bands,
                None => {
                    // SAFETY: `self` holds the file for as long as the reader.
                    let data = unsafe { &*(&self.data[..] as *const [u8]) };
                    let read = || levels::measured(&token, || open_bands(data));
                    let bands = if self.sparing { flashraw::low_level::core::par::sequential(read) } else { read() }?;
                    bands.sparing(self.sparing)
                }
            };
            let f = bands.rows(y0 as u32, y1 as u32, &token, self.threads).map_err(|e| failed(e, true))?;
            Ok((f, bands))
        };
        // On a thread of its own, and flashraw's own pool: the rows are held here while the
        // threads of the engine's pool may wait for them.
        let ended = AtomicBool::new(false);
        let got = std::thread::scope(|s| {
            let (done, waits) = (&ended, std::thread::current());
            let work = dfv_core::api::room_for_a_thread().and_then(|()| std::thread::Builder::new().spawn_scoped(s, move || {
                let got = catch_unwind(AssertUnwindSafe(work));
                done.store(true, Ordering::Release);
                waits.unpark();
                got
            }));
            let Ok(work) = work else { return Err(Failed::Final(Error::memory(messages::NO_MEMORY_TO_READ))) };
            while !done.load(Ordering::Acquire) {
                std::thread::park_timeout(LOOK);
                if cancel.load(Ordering::Relaxed) != 0 {
                    token.cancel();
                }
            }
            work.join().and_then(|got| got).unwrap_or_else(|p| Err(panicked(p)))
        });
        let (f, bands) = got.map_err(|e| match e {
            Failed::Final(e) => e,
            Failed::Damaged { .. } => Error::damaged(messages::DAMAGED_PART),
            Failed::Unread(said) => unreadable(vec![format!("flashraw: {said}")]),
            Failed::Finished => unreadable(vec![format!("flashraw: {FINISHED}")]),
        })?;
        let px = pixels(&f)?;
        if out.len() / 3 != px.len() / 4 {
            return Err(Error::internal("the rows and the band differ in size"));
        }
        for (d, s) in out.chunks_exact_mut(3).zip(px.chunks_exact(4)) {
            d.copy_from_slice(&s[..3]);
        }
        *self.lost.lock().unwrap_or_else(|p| p.into_inner()) = bands.damage();
        *held = Some(bands);
        Ok(())
    }

    pub(crate) fn warning(&self) -> Option<String> {
        match *self.lost.lock().unwrap_or_else(|p| p.into_inner()) {
            (_, true) => Some(messages::INCOMPLETE.to_string()),
            (0, _) => None,
            _ => Some(messages::DAMAGED_PART.to_string()),
        }
    }
}

/// What a RAW that needs too much memory (`why`) is shown by: its own rows, some at a
/// time; else the development on one thread, which needs less; else the camera's preview.
fn smaller(path: &Path, kind: Kind, file: &Path, budget: Budget, why: Error) -> Result<Planned, Error> {
    if let Some(planned) = crate::big::plan(path, kind, budget, true)? {
        return Ok(planned);
    }
    if budget.workers > 1 {
        return plan(path, kind, Budget { workers: 1, ..budget })?.ok_or(why);
    }
    next_reader();
    let Ok(data) = Mapped::open(file, budget.ram, "camera RAW") else { return Err(why) };
    let size = |p: &RawPreview| p.width as u64 * p.height as u64;
    let preview = preview_listed(&data)?.into_iter().chain(find_in(&data)).max_by_key(size).filter(worth_showing);
    drop(data);
    match preview.map(|p| Store::plan_preview(path, &p, budget)) {
        Some(Ok((mut h, plan))) => {
            h.kind = kind;
            h.how = preview_how(&h);
            h.note = Some(messages::RAW_TOO_BIG.to_string());
            Ok((h, plan))
        }
        _ => Err(why),
    }
}

/// The camera's own JPEG shows all that the sensor's picture does if their shapes differ by
/// no more than this. (What a camera cuts off at the edges is less.)
const SAME_SHAPE: f64 = 0.02;

/// A camera's own JPEG takes the sensor data's place if it has so many pixels for one of the
/// result's, each way. (It is read whole then, if it isn't `jpeg::scaled`'s to read it smaller.)
const ENOUGH: f64 = 1.5;

/// For a smaller picture (`How::enough`): the camera's own JPEG, read now, in place of the
/// sensor data. None: there is none that is large enough, or anything is wrong.
pub(crate) fn plan_smaller(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Planned>, Error> {
    let how = crate::how::asked();
    if how.enough.is_none() || !matches!(kind, Kind::Raw | Kind::RawMaybe) {
        return Ok(None);
    }
    let file = Header::new(path, kind).file;
    if !wanted() || !is_raw_ext(&crate::sniff::extension(&file)) {
        return Ok(None);
    }
    let Ok(data) = Mapped::open(&file, budget.ram, "camera RAW") else { return Ok(None) };
    let Ok(look) = look(&data, budget.workers) else { return Ok(None) };
    let Some(p) = look.preview.filter(|_| look.foreseen) else { return Ok(None) };
    let jpeg = data.get(p.offset as usize..(p.offset + p.len) as usize).and_then(|jpeg| read_header(jpeg).ok());
    let Some(facts) = jpeg.map(|jpeg| jpeg.facts) else { return Ok(None) };
    drop(data);
    let full = (look.width, look.height);
    let Some(smaller) = Smaller::of(&how, Some(full), budget) else { return Ok(None) };
    let own = upright_size(p.turn(facts.turn_given.then_some(facts.turn)), p.width, p.height);
    let shape = |(w, h): (u32, u32)| f64::from(w) / f64::from(h);
    if (shape(own) / shape(full) - 1.0).abs() > SAME_SHAPE || smaller.shrinks(own) < ENOUGH {
        return Ok(None);
    }
    // (A flaw in it is found now, when there is still the sensor data.)
    let read = || -> Result<Option<Planned>, Error> {
        let (header, plan) = Store::plan_range(path, p.offset, p.len, budget, Some(&p), Some(smaller))?;
        if header.full.is_some() {
            return Ok(Some((header, plan)));
        }
        let store = Store::with_plan(header, plan, budget)?;
        let raw = own.0 as u128 * own.1 as u128 * 3;
        crate::how::decodes(own.0 as usize, own.1 as usize, raw * 2 + store.scratch() + u128::from(store.holds()), 0, store.spreads())?;
        let (frame, outcome) = store.load_frame()?;
        let header = Header { turn: 1, ..store.header().clone() };
        let plan = Plan::Whole { decode: Box::new(Ready(Mutex::new(Some(frame)))), scratch: 0 };
        Ok(outcome.warning.is_none().then_some((header, plan)))
    };
    let (mut header, plan) = match read() {
        Ok(Some(planned)) => planned,
        Err(e) if e.kind == ErrorKind::Cancelled => return Err(e.final_()),
        _ => return Ok(None),
    };
    header.kind = kind;
    header.how = preview_how(&header);
    header.full = ((header.width, header.height) != full).then_some(full);
    header.ppi = None; // (as of the sensor's picture)
    Ok(Some((header, plan)))
}

/// A picture that is decoded already, upright.
struct Ready(Mutex<Option<Frame>>);

impl Whole for Ready {
    fn decode(&self, out: &mut [u8], _cancel: &AtomicI32, _workers: usize) -> Result<Option<String>, Error> {
        let frame = self.0.lock().unwrap_or_else(|p| p.into_inner()).take();
        // SAFETY: its load has ended; nothing writes it.
        match frame.as_ref().map(|frame| unsafe { frame.rows_shared() }) {
            Some(rows) if rows.len() == out.len() => out.copy_from_slice(rows),
            _ => return Err(Error::internal("the picture was handed over already")),
        }
        Ok(None)
    }
}

/// The samples of a frame developed as RGBA8.
fn pixels(f: &RawFrame) -> Result<&[u8], Error> {
    f.as_u8().ok_or_else(other_form)
}

fn other_form() -> Error {
    Error::internal("flashraw gave another form")
}

/// RGBA8 rows as RGB8 (flashraw's alpha is always 255).
fn without_alpha(px: &[u8], out: &mut [u8], w: usize, cancel: &AtomicI32, workers: usize) -> Result<(), Error> {
    const ROWS: usize = 64;
    let pieces: Vec<Mutex<(&[u8], &mut [u8])>> = px.chunks(w * 4 * ROWS).zip(out.chunks_mut(w * 3 * ROWS)).map(Mutex::new).collect();
    run_tasks(pieces.len(), workers, cancel, |i| {
        let mut piece = pieces[i].lock().unwrap_or_else(|p| p.into_inner());
        let (from, to) = &mut *piece;
        for (d, s) in to.chunks_exact_mut(3).zip(from.chunks_exact(4)) {
            d.copy_from_slice(&s[..3]);
        }
        Ok(())
    })
}

/// How long each stage of reading `data` takes, in milliseconds, for `engine_bench`: what
/// `Sensor::decode` does, into a frame of its own. ("drop": giving the memory back.)
pub fn stages(data: &[u8], workers: usize) -> Result<Vec<(&'static str, f64)>, Error> {
    use flashraw::low_level::core::profile::Stage;
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    let never = AtomicI32::new(0);
    let t = Instant::now();
    let look = look(data, workers).map_err(|_| Error::damaged("not a RAW flashraw reads"))?;
    let looked = ms(t);
    let t = Instant::now();
    let mut out = vec![0u8; look.width as usize * look.height as usize * 3];
    // SAFETY: as in `decode`.
    let own = Some(Arc::new(unsafe { OwnRows::new(&mut out) }));
    let frame = develop_into(data, OutputFormat::Rgba8, own, &never, workers).map_err(|_| Error::damaged(messages::DAMAGED_PART))?;
    let developed = ms(t);
    let t = Instant::now();
    if !in_place(&frame) {
        without_alpha(pixels(&frame)?, &mut out, look.width as usize, &never, workers)?;
    }
    let rgb = ms(t);
    let of = |s: Stage| frame.stats.stage_ms(s);
    let (header, unpack) = (of(Stage::ContainerParse) + of(Stage::Metadata), of(Stage::EntropyDecode) + of(Stage::Unpack) + of(Stage::Predictor));
    let (levels, post) = (of(Stage::Calibration), of(Stage::Postprocess));
    let t = Instant::now();
    drop((frame, out));
    let rest = developed - header - unpack - levels - post;
    Ok(vec![
        ("look_ms", looked),
        ("header_ms", header),
        ("unpack_ms", unpack),
        ("levels_ms", levels),
        ("develop_ms", post),
        ("rest_ms", rest),
        ("rgb_ms", rgb),
        ("free_ms", ms(t)),
    ])
}

/// A refusal of the system's codec in words.
fn words(r: Refused) -> String {
    match r {
        Refused::Said(why) => why,
        Refused::Unidentified => format!("{SYSTEM}: not known"),
        Refused::Error(e) => format!("{SYSTEM}: {}", e.reason),
    }
}

fn preview_how(h: &Header) -> String {
    format!("the camera's preview, {}", h.how)
}

fn unreadable(said: Vec<String>) -> Error {
    Error::unreadable(messages::unreadable_kind(Kind::Raw.display_name()), said).final_()
}

/// The developed picture. (The camera's own JPEG is `Store::open_how`'s
/// business: it never comes here.) `Ok(None)`: the system's codec is to read
/// the file, as before F10.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget) -> Result<Option<Planned>, Error> {
    let mut header = Header::new(path, kind);
    let ext = crate::sniff::extension(&header.file);
    // (flashraw takes some Nikon TIFFs for RAW: rule 5.)
    if !wanted() || !is_raw_ext(&ext) {
        return Ok(None);
    }
    let data = match small::slurp(&header.file, budget, "camera RAW", false) {
        Ok(data) => data,
        Err(Refused::Error(e)) if e.kind == ErrorKind::TooBig && kind == Kind::Raw => {
            return smaller(path, kind, &header.file, budget, e).map(Some);
        }
        Err(Refused::Error(e)) => return Err(e),
        Err(other) => return Err(unreadable(vec![words(other)])),
    };
    header.how = HOW.to_string();
    let never = AtomicI32::new(0);
    let failed = match look(&data, budget.workers) {
        Ok(look) => {
            if let Err(e) = enough(&look, look.need, budget) {
                if kind != Kind::Raw {
                    return Err(e);
                }
                drop(data);
                return smaller(path, kind, &header.file, budget, e).map(Some);
            }
            if look.foreseen {
                header.width = look.width;
                header.height = look.height;
                header.band_h = BAND;
                let scratch = look.need;
                let sensor = Sensor { data, path: header.path.clone(), ext, look, alone: budget.workers <= 1, how: Mutex::new(None) };
                return Ok(Some((header, Plan::Whole { decode: Box::new(sensor), scratch })));
            }
            // (The finished rows are RGBA.)
            let rows = look.width as u128 * look.height as u128 * 4;
            crate::how::decodes(look.width as usize, look.height as usize, look.need + rows, 0, true)?;
            let room = Room::take(look.need, &never)?;
            let developed = develop(&data, OutputFormat::Rgba8, &never, budget.workers);
            drop(room);
            match developed {
                Ok(f) => {
                    let warning = f.is_incomplete().then(|| messages::DAMAGED_PART.to_string());
                    return as_developed(header, f, warning).map(Some);
                }
                Err(failed) => failed,
            }
        }
        Err(failed) => failed,
    };
    let (said, cut, mut part, damaged) = match failed {
        Failed::Final(e) => return Err(e),
        // Not known for a RAW by its content either: as before.
        _ if kind != Kind::Raw => {
            next_reader();
            return Ok(None);
        }
        Failed::Damaged { said, cut, part } => (said, cut, part, true),
        // (Asked of any other, too: flashraw takes no palette and no inks.)
        Failed::Unread(_) | Failed::Finished if crate::tiff::finished(&&data[..]) => return crate::planner::plan_as_tiff(path, budget).map(Some),
        Failed::Unread(said) => (said, None, None, false),
        Failed::Finished => (FINISHED.into(), None, None, false),
    };
    next_reader();
    let mut said = vec![format!("flashraw: {said}")];
    let flawed = if cut.is_some() { messages::INCOMPLETE } else { messages::DAMAGED_PART };
    for preview in [damaged, !damaged] {
        if preview {
            let found = match cut {
                Some(whole) => preview_of_cut(&data, whole, budget)?,
                None => find_in(&data).filter(worth_showing),
            };
            match found.map(|p| Store::plan_preview(path, &p, budget)) {
                Some(Ok((mut h, plan))) => {
                    h.kind = kind;
                    h.how = preview_how(&h);
                    h.note = Some(messages::raw_is_preview(cut.is_some()));
                    return Ok(Some((h, plan)));
                }
                Some(Err(e)) if matches!(e.kind, ErrorKind::Memory | ErrorKind::TooBig) => return Err(e),
                Some(Err(e)) => said.push(format!("the camera's preview: {}", e.reason)),
                None => {}
            }
            if let Some(f) = part.take() {
                return as_developed(header, *f, Some(flawed.to_string())).map(Some);
            }
        } else {
            // (Windows' codec may give a TIFF's thumbnail for the picture.)
            let page = crate::tiff::small_first_page(&&data[..]);
            match small::raw_by_system(&data, &ext, budget) {
                Ok((d, _)) if page.is_some_and(|page| d.width as u64 * d.height as u64 <= page) => said.push(format!("{SYSTEM}: a thumbnail only")),
                Ok((mut d, how)) if d.width > 0 && d.height > 0 => {
                    header.how = how;
                    d.warning = damaged.then(|| flawed.to_string());
                    return small::whole_from_decoded(header, d).map(Some);
                }
                Ok(_) => said.push(format!("{SYSTEM}: the picture has no pixels")),
                Err(Refused::Error(e)) => return Err(e),
                Err(other) => said.push(words(other)),
            }
        }
    }
    Err(unreadable(said))
}

/// The plan for a picture developed already.
fn as_developed(header: Header, f: RawFrame, warning: Option<String>) -> Result<Planned, Error> {
    let RawPixelData::U8(samples) = f.data else { return Err(other_form()) };
    let samples = Samples::U8(samples);
    // (`to_rgb8` makes the rows of it.)
    let _room = Room::take(f.width as u128 * f.height as u128 * 3, &AtomicI32::new(0))?;
    small::whole_from_decoded(header, Decoded { width: f.width as usize, height: f.height as usize, channels: 4, samples, warning })
}

/// Refuses a picture whose development needs more than the share of memory
/// any whole-file reader gets. (The frame is counted by `Store::with_plan`.)
fn enough(look: &Look, need: u128, budget: Budget) -> Result<(), Error> {
    let share = budget.ram as f64 * RAM_SHARE;
    if need as f64 > share {
        let why = messages::unpacked_whole(look.width.into(), look.height.into(), need as f64, share);
        return Err(Error::too_big(why).final_());
    }
    Ok(())
}

/// A RAW developed to 16 bits a channel.
pub struct Deep {
    pub width: u32,
    pub height: u32,
    /// RGB in sRGB's colours and curve, rows packed, upright.
    pub samples: Vec<u16>,
    pub warning: Option<String>,
}

/// The sensor data in 16 bits a channel, with the brightness and the colours
/// of the 8-bit picture, for the readers of 16-bit pixels to come. No other
/// reader stands in for flashraw here: Windows' gives 8 bits.
pub fn develop16(path: &Path, budget: Budget, cancel: &AtomicI32) -> Result<Deep, Error> {
    let header = Header::new(path, Kind::Raw);
    let refused = |f: Failed| match f {
        Failed::Final(e) => e,
        Failed::Damaged { said, .. } | Failed::Unread(said) => unreadable(vec![format!("flashraw: {said}")]),
        Failed::Finished => unreadable(vec![format!("flashraw: {FINISHED}")]),
    };
    let data = Mapped::open(&header.file, budget.ram, "camera RAW")?;
    let look = look(&data, budget.workers).map_err(refused)?;
    // (Six bytes a pixel are the picture itself.)
    let need = look.need + look.width as u128 * look.height as u128 * 6;
    enough(&look, need, budget)?;
    let _room = Room::take(need, cancel)?;
    let frame = develop(&data, OutputFormat::Rgb16, cancel, budget.workers).map_err(refused)?;
    let warning = frame.is_incomplete().then(|| messages::DAMAGED_PART.to_string());
    let RawPixelData::U16(samples) = frame.data else { return Err(other_form()) };
    Ok(Deep { width: frame.width, height: frame.height, samples, warning })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Three samples a pixel, at 400 megapixels: only in a file that can hold them.
    #[test]
    fn a_large_file_may_hold_a_large_picture() {
        assert_eq!(limits(4096).max_samples, Limits::default().max_samples);
        assert!(limits(800 << 20).max_samples > 1_200_000_000);
    }

    /// The plan covers what each file was seen to take: `decode`'s peak of
    /// committed memory without the frame, on 32 CPUs (2026-12-21).
    #[test]
    fn the_plan_covers_what_was_measured() {
        const THREADS: [usize; 7] = [1, 2, 4, 8, 16, 32, 64];
        // (file, sensor's width, height, samples a pixel, lens, MB by threads)
        for (name, width, height, cpp, lens, peaks) in [
            ("photo.CR2", 5344, 3516, 1, false, [110, 146, 147, 145, 162, 218, 275]),
            ("canon_eos_2000d.cr2", 6096, 4051, 1, false, [145, 184, 191, 195, 200, 258, 349]),
            ("canon_eos_r5_mark_ii.cr3", 8480, 5650, 1, false, [269, 274, 283, 301, 335, 404, 513]),
            ("fujifilm_x_t4.raf", 6384, 4182, 1, false, [156, 160, 168, 182, 208, 259, 356]),
            ("google_pixel_7_pro.dng", 3882, 2924, 1, false, [70, 73, 79, 91, 117, 160, 195]),
            ("sony_ilce_7m4.arw", 7040, 4688, 1, false, [194, 198, 206, 222, 253, 309, 418]),
            ("canon_eos_5d_mark_iii_sraw.cr2", 2880, 1920, 3, false, [55, 92, 94, 96, 97, 102, 103]),
            ("apple_iphone_12_pro.dng", 4032, 3024, 3, false, [120, 121, 122, 124, 128, 137, 146]),
            ("nikon_z_6.nef", 6064, 4040, 1, true, [192, 196, 203, 255, 358, 367, 372]),
            ("nikon_z_8.nef", 8280, 5520, 1, true, [329, 334, 342, 411, 550, 555, 558]),
            ("om_system_om_1.orf", 5220, 3912, 1, true, [157, 161, 168, 214, 307, 309, 313]),
            ("panasonic_dc_s5m2.rw2", 6008, 4008, 1, true, [185, 189, 197, 249, 351, 361, 363]),
        ] {
            let mut f = FrameInfo::new(width, height, 14);
            f.cpp = cpp;
            f.cfa = if cpp == 1 { flashraw::CfaPattern::parse("RGGB") } else { None };
            for (threads, peak) in THREADS.into_iter().zip(peaks) {
                let plan = held(&f, true, lens, threads) >> 20;
                assert!(plan >= peak && plan < peak * 2 + 20, "{name}, {threads} threads: {plan} MB planned, {peak} MB seen");
            }
        }
        // No camera's file of these kinds was here: made up. Samples in
        // floating point, one and three a pixel; samples that lie askew, two
        // pixels made of each.
        let of = |width, height, cpp, sample_format| {
            let mut f = FrameInfo::new(width, height, 16);
            (f.cpp, f.sample_format) = (cpp, sample_format);
            f.cfa = if cpp == 1 { flashraw::CfaPattern::parse("RGGB") } else { None };
            f
        };
        for (f, square, peaks) in [
            (of(4800, 3200, 1, SampleFormat::F32), true, [123, 132, 205]),
            (of(4000, 3000, 3, SampleFormat::F32), true, [186, 187, 196]),
            (of(6000, 2000, 1, SampleFormat::U16), false, [529, 529, 532]),
        ] {
            for (threads, peak) in [1, 4, 32].into_iter().zip(peaks) {
                let plan = held(&f, square, false, threads) >> 20;
                assert!(plan >= peak, "{} x {}, {threads} threads: {plan} MB planned, {peak} MB seen", f.width, f.height);
            }
        }
    }

    #[test]
    fn shapes_a_camera_can_have_made() {
        // The size of every sample, and its preview.
        for (size, preview) in [
            ((5184, 3456), (5184, 3456)),
            ((2880, 1920), (5760, 3840)),
            ((3866, 2908), (1280, 964)),
            ((3024, 4032), (4032, 3024)),
            ((6000, 4000), (1616, 1080)),
            ((5184, 3888), (3200, 2400)),
            // A JPEG set to 16:9 or to a square, the RAW whole.
            ((6000, 4000), (1920, 1080)),
            ((4608, 3456), (2880, 2880)),
        ] {
            assert!(plausible(size, preview), "{size:?} {preview:?}");
        }
        for (size, preview) in [((6014, 65517), (1616, 1080)), ((5184, 2000), (5184, 3456)), ((5184, 1), (5184, 3456)), ((800, 3456), (5184, 3456))] {
            assert!(!plausible(size, preview), "{size:?} {preview:?}");
        }
    }

    #[test]
    fn a_cancel_reaches_the_work_and_a_panic_does_not_leave_it() {
        let cancel = AtomicI32::new(0);
        let r = on_pool(&cancel, 2, |token, workers| {
            assert_eq!(workers, 2);
            cancel.store(1, Ordering::Relaxed);
            while !token.is_cancelled() {
                std::thread::yield_now();
            }
            Err::<(), _>(failed(RawError::Cancelled, true))
        });
        assert!(matches!(r, Err(Failed::Final(e)) if e.kind == ErrorKind::Cancelled));
        let r = on_pool(&AtomicI32::new(0), 1, |_, _| -> Result<(), Failed> { panic!("a damaged file") });
        assert!(matches!(r, Err(Failed::Unread(why)) if why.contains("a damaged file")));
    }

    #[test]
    fn a_file_that_names_data_past_its_end() {
        // One IFD of a strip: 100 bytes at 50.
        let tiff = |magic: &[u8; 4], len: usize| {
            let mut v = magic.to_vec();
            v.extend_from_slice(&8u32.to_le_bytes());
            v.extend_from_slice(&2u16.to_le_bytes());
            for (tag, value) in [(0x111u16, 50u32), (0x117, 100)] {
                v.extend_from_slice(&tag.to_le_bytes());
                v.extend_from_slice(&4u16.to_le_bytes());
                v.extend_from_slice(&1u32.to_le_bytes());
                v.extend_from_slice(&value.to_le_bytes());
            }
            v.resize(len, 0);
            v
        };
        for magic in [b"II*\0", b"IIRO", b"IIU\0"] {
            assert!(!ends_early(&tiff(magic, 150)));
            assert!(ends_early(&tiff(magic, 149)));
        }
        let boxes = |size: u32, len: usize| {
            let mut v = b"\0\0\0\x10ftypcrx \0\0\0\x01".to_vec();
            v.extend_from_slice(&size.to_be_bytes());
            v.extend_from_slice(b"mdat");
            v.resize(len, 0);
            v
        };
        assert!(!ends_early(&boxes(64, 80)));
        assert!(ends_early(&boxes(64, 79)));
        assert!(!ends_early(&boxes(0, 79)));
        let mut raf = b"FUJIFILMCCD-RAW ".to_vec();
        raf.resize(200, 0);
        raf[100..104].copy_from_slice(&150u32.to_be_bytes());
        raf[104..108].copy_from_slice(&50u32.to_be_bytes());
        assert!(!ends_early(&raf));
        assert!(ends_early(&raf[..199]));
        for junk in [&b""[..], b"II", b"II*\0", b"MM\0*\xff\xff\xff\xff", b"\0\0\0\x08ftyp"] {
            ends_early(junk);
        }
    }

    #[test]
    fn alpha_is_left_out() {
        let px: Vec<u8> = (0..200u32 * 7 * 4).map(|i| if i % 4 == 3 { 255 } else { (i % 251) as u8 }).collect();
        let mut out = vec![0u8; 200 * 7 * 3];
        without_alpha(&px, &mut out, 7, &AtomicI32::new(0), 3).unwrap();
        let want: Vec<u8> = px.chunks(4).flat_map(|p| p[..3].to_vec()).collect();
        assert_eq!(out, want);
    }
}
