//! `dfv_app convert <in> <out> [options]` (PHASE2_DESIGN §3.4): what
//! `bench/tools/dfv_export.py` does in Python.
//!
//! 1. A format whose writer isn't built gives exit 3 before anything is opened
//!    (A.3 row 1); a switch that the format has no use for, exit 2.
//! 2. `Store::open_to_save`: an error is `Can't open {name}:` (exit 1).
//! 3. `dfv_engine::export::save` does the rest: which writers there are, which
//!    way the pixels take to them and what a format can't hold are its business.
//! 4. A load error is `Couldn't read {name}:` (exit 1).
//! 5. Saved: the success line on stdout, the notes on stderr. A refusal is
//!    `Couldn't save {name}:` + `plain_words(e, Save)` (exit 1), "not yet"
//!    (exit 3), or cancelled (exit 4).

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dfv_engine::export::{self, extra, formats, NotYet, Progress, Refusal, Request, Road};
use dfv_engine::meta::Remove;
use dfv_engine::{plain_words, sizeless, Budget, Doing, Error, ErrorKind, How, Store};

use crate::args::{Colour, Convert};
use crate::cmd_decode::{failure, name_of};
use crate::trace::{ms, Trace};
use crate::{console, json, words, EXIT_CANCELLED, EXIT_DONE, EXIT_FAILED, EXIT_NOT_YET, EXIT_USAGE};

/// The engine's request for these arguments, on `threads` threads: every switch
/// goes over here, but for those that say how the picture is opened (`opening`).
fn request(c: &Convert, fmt: &'static formats::SaveFormat, threads: usize, many: Option<&OneOfMany>) -> Request {
    let (hs, vs) = c.subsampling.factors();
    Request {
        fmt,
        quality: c.quality.map(|q| q as u8),
        lossless: c.lossless,
        subsampling: (hs as u8, vs as u8),
        box_: c.box_,
        out_size: c.size,
        angle: c.angle,
        ppi: c.ppi,
        colour: match c.colour {
            Colour::Auto => export::Colour::Auto,
            Colour::Srgb => export::Colour::Srgb,
        },
        linear: c.linear,
        threads: c.testing.workers.unwrap_or(threads),
        ram: c.testing.ram,
        bigtiff_from: c.testing.bigtiff_from.unwrap_or(formats::TIFF_CLASSIC_MAX),
        overlap: !c.testing.no_overlap,
        dump_pixels: c.testing.dump_pixels.as_ref().map(PathBuf::from),
        folder_tried: many.is_some_and(|m| m.folder_tried),
        all_or_none: many.is_some_and(|m| m.beside),
        part: many.map(|m| m.part.clone()),
        eight_bits: c.eight_bits,
        remove: Remove { location: c.remove.location, all: c.remove.all },
        progress: None,
        webp_refuse: c.testing.webp_refuse,
    }
}

/// The page to open, of a RAW whether its camera's own JPEG, and the size at which a
/// drawing (SVG) is drawn, when the whole of it is saved (a part: `anew`).
pub fn opening(c: &Convert) -> How {
    let size = c.size.filter(|_| c.box_.is_none());
    How { page: c.page.unwrap_or(0), camera_preview: c.raw_preview, size, ..How::default() }
}

/// `store` opened again if it is a drawing, for the part of it that `req` asks
/// for at another size to be drawn at that size: `req`'s box is then one in that.
fn anew(store: Store, input: &Path, budget: Budget, req: &mut Request) -> Result<Store, Error> {
    let (Some(box_), Some(size)) = (req.box_, req.out_size) else { return Ok(store) };
    let Some((how, box_)) = sizeless::to_save(store.header(), box_, req.angle, size) else { return Ok(store) };
    drop(store);
    req.box_ = box_;
    Store::open_to_save(input, budget, how)
}

/// A.3's words for a "not yet".
fn not_yet_words(n: &NotYet) -> String {
    match n {
        NotYet::Format(name) => words::not_yet_format(name),
    }
}

/// What `batch` says of a picture that is one of many.
pub struct OneOfMany<'a> {
    /// The file to write, which `batch` puts in its place.
    pub part: PathBuf,
    /// One was saved in the same folder before.
    pub folder_tried: bool,
    /// Others are converted beside it: if it is too big for the memory it was
    /// given, it is to be tried again with all there is.
    pub beside: bool,
    /// `How::cpus`.
    pub cpus: usize,
    /// Other than 0: it is given up. (Of a single one that is Ctrl+C's.)
    pub stop: &'a AtomicI32,
}

/// How the conversion of one picture went.
pub struct Done {
    pub exit: i32,
    /// The line about it: saved, or why it isn't.
    pub said: String,
    pub saved: Option<export::Saved>,
    /// The load's warning.
    pub warning: Option<String>,
    /// It failed for want of memory: with more it may go.
    pub memory: bool,
}

impl Done {
    pub fn failed(exit: i32, said: String) -> Done {
        Done { exit, said, saved: None, warning: None, memory: false }
    }

    pub fn error(e: &Error, doing: Doing, name: &str) -> Done {
        let f = failure(e, doing, name);
        Done { memory: short(e), ..Done::failed(f.exit, f.said) }
    }
}

/// Whether more memory would help.
fn short(e: &Error) -> bool {
    matches!(e.kind, ErrorKind::TooBig | ErrorKind::Memory)
}

/// How far it is, for a person who looks on: a line that is written over and
/// over once a second has gone by.
struct Line {
    progress: Arc<Progress>,
    /// Something is on the line.
    shown: Arc<AtomicBool>,
}

impl Line {
    fn new() -> Option<Line> {
        if !std::io::stderr().is_terminal() {
            return None;
        }
        let shown = Arc::new(AtomicBool::new(false));
        let (seen, last) = (Arc::clone(&shown), Mutex::new(Instant::now() + Duration::from_millis(900)));
        let progress = Progress::telling(move |share| {
            let mut last = last.lock().unwrap_or_else(|p| p.into_inner());
            if last.elapsed() >= Duration::from_millis(100) {
                *last = Instant::now();
                seen.store(true, Ordering::Relaxed);
                let mut err = std::io::stderr().lock();
                let _ = write!(err, "\r{}\r", words::share_done(share)).and_then(|_| err.flush());
            }
        });
        Some(Line { progress: Arc::new(progress), shown })
    }

    fn clear(&self) {
        if self.shown.load(Ordering::Relaxed) {
            // (In one piece, not blank by blank: see `batch`'s.)
            let _ = std::io::stderr().write_all(format!("\r{:1$}\r", "", words::share_done(1.0).len()).as_bytes());
        }
    }
}

/// Convert one picture and say how it went. Gives the exit code.
pub fn run(c: &Convert, budget: Budget, trace: &mut Trace) -> i32 {
    let line = Line::new();
    let done = convert(c, budget, None, None, line.as_ref().map(|l| Arc::clone(&l.progress)), trace);
    if let Some(line) = line {
        line.clear();
    }
    if done.exit != EXIT_DONE {
        crate::tell(&done.said);
        return done.exit;
    }
    crate::say(&done.said);
    if let Some(w) = &done.warning {
        crate::tell(&words::note(w));
    }
    for lost in done.saved.iter().flat_map(|s| &s.lost) {
        crate::tell(&words::note(&lost.words()));
    }
    done.exit
}

/// Why no picture can be converted like this, whatever it is: the exit code and
/// the words.
pub fn refused(c: &Convert) -> Option<(i32, String)> {
    let Some(fmt) = formats::save(c.format).filter(|f| extra::ready(f.key)) else {
        return Some((EXIT_NOT_YET, words::not_yet_format(formats::save(c.format).map_or(c.format, |f| f.name()))));
    };
    request(c, fmt, 1, None).no_such_thing().map(|said| (EXIT_USAGE, words::usage(&said)))
}

/// Convert one picture. `budget`: the memory and the threads to open it with, a
/// share of the PC's for one of many at once (`batch`); the export runs on as
/// many threads. What the export takes for free memory is `c.testing.ram`, else
/// all that is free. `opened`: the picture, if it is open already. `progress`:
/// told how far it is.
pub fn convert(
    c: &Convert,
    budget: Budget,
    opened: Option<Store>,
    many: Option<OneOfMany>,
    progress: Option<Arc<Progress>>,
    trace: &mut Trace,
) -> Done {
    let input = PathBuf::from(&c.input);
    let output = PathBuf::from(&c.output);
    trace.set("in", json::path(&input));
    trace.set("out", json::path(&output));
    trace.set("fmt", json::str(c.format));
    if c.testing.no_overlap {
        trace.set("overlap", json::str("off"));
    }

    // 1. What can't be, before anything is opened.
    if let Some((exit, said)) = refused(c) {
        return Done::failed(exit, said);
    }
    let fmt = formats::save(c.format).expect("`refused` looked it up");
    let alone = many.is_none();
    let (beside, cpus) = many.as_ref().map_or((false, 0), |m| (m.beside, m.cpus));
    let mut req = Request { progress, ..request(c, fmt, budget.workers, many.as_ref()) };
    let stop = many.as_ref().map_or(console::cancel_flag(), |m| m.stop);
    trace.set("threads", req.threads.to_string());
    if stop.load(Ordering::Acquire) != 0 {
        return Done::failed(EXIT_CANCELLED, words::CANCELLED_SAVE.into());
    }

    // 2. Open.
    let t0 = Instant::now();
    let opened = opened.map_or_else(|| Store::open_to_save(&input, budget, How { cpus, ..opening(c) }), Ok);
    let store = match opened.and_then(|store| anew(store, &input, budget, &mut req)) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            trace.set_ms("open_ms", ms(t0, Instant::now()));
            return Done::error(&e, Doing::Open, &name_of(&input));
        }
    };
    let t_open = Instant::now();
    trace.set_ms("open_ms", ms(t0, t_open));
    let h = store.header().clone();
    trace.set("how", json::str(&h.how));
    let read_name = name_of(&h.path);
    // One that takes a while can be stopped by Ctrl+C also when what it says goes
    // elsewhere. (Joining the console takes 0.4 ms.)
    if alone && h.width as u64 * h.height as u64 >= 4_000_000 {
        console::join();
    }
    if beside && store.on_disk() {
        // (It would go through the disk, for want of memory that others have.)
        return Done::error(&Error::memory(""), Doing::Read, &read_name);
    }

    // 3. Load and save.
    let t_load = Instant::now();
    let result = export::save(&store, &req, &output, stop);
    let status = store.status();
    if let Some(s) = status.load_seconds() {
        trace.set_ms("load_ms", s * 1000.0);
    }
    if let Some(at) = status.first_band_at() {
        trace.set_ms("first_band_ms", ms(t0, at));
    }

    match result {
        Ok(saved) => {
            let p = &saved.phases;
            for (key, v) in [
                ("wait_ms", p.wait_ms),
                ("count_ms", p.count_ms),
                ("resample_ms", p.resample_ms),
                ("colour_ms", p.colour_ms),
                ("encode_ms", p.encode_ms),
                ("replace_ms", p.replace_ms),
            ] {
                if let Some(v) = v {
                    trace.set_ms(key, v);
                }
            }
            if let Some(at) = p.count_start {
                // From the load's start, as load_ms: under load_ms, the
                // counting began before the load ended (§6).
                trace.set_ms("count_start_ms", ms(t_load, at));
            }
            if req.overlap {
                let how = if p.followed {
                    "followed"
                } else if p.redone {
                    "redone"
                } else {
                    "waited"
                };
                trace.set("overlap", json::str(how));
            }
            trace.set("save_s", json::float(Some(saved.seconds)));
            trace.set("bytes", saved.bytes.to_string());
            trace.set("from_ram", saved.from_ram.to_string());
            let road = match p.road {
                Road::Memory => "memory",
                Road::Scratch => "scratch",
                Road::Parts => "parts",
                Road::AsItIs => "as it is",
                Road::Rich => "rich",
            };
            trace.set("road", json::str(road));
            trace.set("resampler", json::opt_str(saved.resampler));
            let said = words::saved(
                &name_of(&saved.path),
                saved.width,
                saved.height,
                saved.bytes,
                // (From the opening on. `saved.seconds` begins when the picture is
                // in memory, and that is when a save that follows its load is done.)
                t0.elapsed().as_secs_f64(),
                &saved.colour,
            );
            // (A picture that is read as it is written has no load to warn.)
            let one_of = || {
                let count = store.count_pages(Duration::from_secs(1));
                (count.pages > 1).then(|| words::one_page_of(count))
            };
            let warning = status.warning().or(h.note).or_else(|| if c.page.is_none() { one_of() } else { None });
            Done { saved: Some(saved), warning, ..Done::failed(EXIT_DONE, said) }
        }
        Err(Refusal::Load(e)) => Done::error(&e, Doing::Read, &read_name),
        Err(Refusal::Words(e)) => {
            let said = words::couldnt_save(&name_of(&output), &plain_words(&e, Doing::Save));
            Done { memory: short(&e), ..Done::failed(EXIT_FAILED, said) }
        }
        Err(Refusal::NotYet(n)) => Done::failed(EXIT_NOT_YET, not_yet_words(&n)),
        Err(Refusal::Cancelled) => Done::failed(EXIT_CANCELLED, words::CANCELLED_SAVE.into()),
    }
}
