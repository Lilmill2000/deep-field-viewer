//! `dfv_app convert <in> <out> [options]` (PHASE2_DESIGN §3.4): what
//! `bench/tools/dfv_export.py` does in Python. The picture is opened into
//! memory as the window opens it, then `dfv_engine::export::export` saves
//! it, as `imaging.export_image(store, out, ...)` does.
//!
//! 1. A format whose writer isn't built, or a switch whose work isn't, gives
//!    exit 3 before anything is opened (A.3 row 1).
//! 2. `Store::open`: an error is `Can't open {name}:` (exit 1), or "not yet"
//!    when the engine leaves the picture to a fallback (exit 3).
//! 3. The load starts on its own thread; the export follows it (JPEG, TIFF and
//!    JPEG XL on the shortest road, §6) or waits for it.
//! 4. A load error is `Couldn't read {name}:` (exit 1, or 3 likewise).
//! 5. Saved: the success line on stdout, the notes on stderr. A refusal is
//!    `Couldn't save {name}:` + `plain_words(e, Save)` (exit 1), "not yet"
//!    (exit 3), or cancelled (exit 4).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use dfv_engine::export::{self, formats, CoreWhat, NotYet, Refusal, Request};
use dfv_engine::{plain_words, Budget, Doing, Error, ErrorKind, Frame, Store};

use crate::args::{Colour, Convert};
use crate::cmd_decode::{cancel_asked, failure, name_of};
use crate::trace::{ms, Trace};
use crate::{console, json, words, EXIT_CANCELLED, EXIT_DONE, EXIT_FAILED, EXIT_NOT_YET};

/// The engine's request for these arguments, on `threads` threads.
fn request(c: &Convert, fmt: &'static formats::SaveFormat, threads: usize, many: Option<OneOfMany>) -> Request {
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
        folder_tried: many.as_ref().is_some_and(|m| m.folder_tried),
        part: many.map(|m| m.part),
    }
}

/// A.3's words for a "not yet".
fn not_yet_words(n: &NotYet) -> String {
    match n {
        NotYet::Format(name) => words::not_yet_format(name),
        NotYet::Memory => words::NOT_YET_MEMORY.to_string(),
        NotYet::Core { what, words: said } => {
            let what = match what {
                CoreWhat::Resampler => "resampler",
                CoreWhat::PngWriter => "PNG writer",
                CoreWhat::JpegEncoder => "JPEG encoder",
            };
            words::not_yet_core(what, said)
        }
        NotYet::Colour { profile } => words::not_yet_colour(profile.as_deref()),
    }
}

/// What `batch` says of a picture that is one of many.
pub struct OneOfMany {
    /// The file to write, which `batch` puts in its place.
    pub part: PathBuf,
    /// One was saved in the same folder before.
    pub folder_tried: bool,
}

/// How the conversion of one picture went.
pub struct Done {
    pub exit: i32,
    /// The line about it: saved, or why it isn't.
    pub said: String,
    pub saved: Option<export::Saved>,
    /// The load's warning.
    pub warning: Option<String>,
    /// The picture's bits a channel.
    pub bits: u8,
    /// It failed for want of memory: with more it may go.
    pub memory: bool,
}

impl Done {
    pub fn failed(exit: i32, said: String) -> Done {
        Done { exit, said, saved: None, warning: None, bits: 8, memory: false }
    }

    pub fn error(e: &Error, doing: Doing, name: &str) -> Done {
        let f = failure(e, doing, name);
        Done { memory: matches!(e.kind, ErrorKind::TooBig | ErrorKind::Memory), ..Done::failed(f.exit, f.said) }
    }
}

/// Convert one picture and say how it went. Gives the exit code.
pub fn run(c: &Convert, budget: Budget, trace: &mut Trace) -> i32 {
    let done = convert(c, budget, None, None, trace);
    if done.exit != EXIT_DONE {
        crate::tell(&done.said);
        return done.exit;
    }
    crate::say(&done.said);
    if let Some(w) = &done.warning {
        crate::tell(&words::note(w));
    }
    if done.bits > 8 {
        crate::tell(&words::note_bits(done.bits));
    }
    done.exit
}

/// What isn't built of this conversion, in words, whatever the picture.
pub fn not_built(c: &Convert) -> Option<String> {
    match formats::save(c.format) {
        Some(f) if export::WRITERS.contains(&f.key) => {}
        f => return Some(words::not_yet_format(f.map_or(c.format, |f| f.name()))),
    }
    // The switches that E1 hands to the engine. (`--page 1`, `--depth 8` and
    // the two removals need nothing yet: every save is of the first page, has
    // 8 bits a channel and leaves the details out.)
    if c.page.is_some_and(|page| page > 0) {
        Some(words::not_yet("save a page after the first"))
    } else if c.raw_preview {
        Some(words::not_yet("save the camera's own JPEG of a RAW"))
    } else {
        None
    }
}

/// Convert one picture. `budget`: the memory and the threads to open it with, a
/// share of the PC's for one of many at once (`batch`); the export runs on as
/// many threads. What the export takes for free memory is `c.testing.ram`, else
/// all that is free. `opened`: the picture, if it is open already.
pub fn convert(c: &Convert, budget: Budget, opened: Option<Store>, many: Option<OneOfMany>, trace: &mut Trace) -> Done {
    let input = PathBuf::from(&c.input);
    let output = PathBuf::from(&c.output);
    trace.set("in", json::str(&input.to_string_lossy()));
    trace.set("out", json::str(&output.to_string_lossy()));
    trace.set("fmt", json::str(c.format));
    if c.testing.no_overlap {
        trace.set("overlap", json::str("off"));
    }

    // 1. A format with no native writer: not yet, before anything is opened.
    if let Some(said) = not_built(c) {
        return Done::failed(EXIT_NOT_YET, said);
    }
    let fmt = formats::save(c.format).expect("not_built looked it up");
    let req = request(c, fmt, budget.workers, many);
    trace.set("threads", req.threads.to_string());
    if cancel_asked() {
        return Done::failed(EXIT_CANCELLED, words::CANCELLED_SAVE.into());
    }

    // 2. Open.
    let t0 = Instant::now();
    let store = match opened.map_or_else(|| Store::open(&input, budget), Ok) {
        Ok(s) => s,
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

    // 3. The load, on its own thread, into a frame of the upright size.
    let frame = match Frame::new(h.width, h.height) {
        Ok(f) => Arc::new(f),
        Err(e) => return Done::error(&e, Doing::Read, &read_name),
    };
    let store = Arc::new(store);
    let t_load = Instant::now();
    let loading = Arc::clone(&store).start(Arc::clone(&frame));
    let result = export::export(&store, &frame, &req, &output, console::cancel_flag());
    let _ = loading.join();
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
            trace.set("resampler", json::opt_str(saved.resampler));
            let said = words::saved(
                &name_of(&saved.path),
                saved.width,
                saved.height,
                saved.bytes,
                saved.seconds,
                &saved.colour,
            );
            Done { saved: Some(saved), warning: status.warning(), bits: h.bits, ..Done::failed(EXIT_DONE, said) }
        }
        Err(Refusal::Load(e)) => Done::error(&e, Doing::Read, &read_name),
        Err(Refusal::Words(e)) => {
            let said = words::couldnt_save(&name_of(&output), &plain_words(&e, Doing::Save));
            Done { memory: e.kind == ErrorKind::Memory, ..Done::failed(EXIT_FAILED, said) }
        }
        Err(Refusal::NotYet(n)) => {
            Done { memory: matches!(n, NotYet::Memory), ..Done::failed(EXIT_NOT_YET, not_yet_words(&n)) }
        }
        Err(Refusal::Cancelled) => Done::failed(EXIT_CANCELLED, words::CANCELLED_SAVE.into()),
    }
}
