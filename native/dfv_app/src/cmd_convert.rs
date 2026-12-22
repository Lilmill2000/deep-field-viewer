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
use dfv_engine::{plain_words, Budget, Doing, Frame, Store};

use crate::args::{Colour, Convert};
use crate::cmd_decode::{cancel_asked, failure, name_of};
use crate::trace::{ms, Trace};
use crate::{console, json, words, EXIT_CANCELLED, EXIT_DONE, EXIT_FAILED, EXIT_NOT_YET};

/// The engine's request for these arguments, on `threads` threads.
fn request(c: &Convert, fmt: &'static formats::SaveFormat, threads: usize) -> Request {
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

/// Convert one picture and say how it went. Gives the exit code. `budget`: the
/// memory and the threads to open it with, a share of the PC's for one of many
/// at once (`batch`); the export runs on as many threads. What the export takes
/// for free memory is `c.testing.ram`, else all that is free.
pub fn run(c: &Convert, budget: Budget, trace: &mut Trace) -> i32 {
    let input = PathBuf::from(&c.input);
    let output = PathBuf::from(&c.output);
    trace.set("in", json::str(&input.to_string_lossy()));
    trace.set("out", json::str(&output.to_string_lossy()));
    trace.set("fmt", json::str(c.format));
    if c.testing.no_overlap {
        trace.set("overlap", json::str("off"));
    }

    // 1. A format with no native writer: not yet, before anything is opened.
    let fmt = match formats::save(c.format) {
        Some(f) if export::WRITERS.contains(&f.key) => f,
        f => {
            crate::tell(&words::not_yet_format(f.map_or(c.format, |f| f.name())));
            return EXIT_NOT_YET;
        }
    };
    // The switches that E1 hands to the engine. (`--page 1`, `--depth 8` and
    // the two removals need nothing yet: every save is of the first page, has
    // 8 bits a channel and leaves the details out.)
    let later = if c.page.is_some_and(|page| page > 0) {
        Some("save a page after the first")
    } else if c.raw_preview {
        Some("save the camera's own JPEG of a RAW")
    } else {
        None
    };
    if let Some(what) = later {
        crate::tell(&words::not_yet(what));
        return EXIT_NOT_YET;
    }
    let req = request(c, fmt, budget.workers);
    trace.set("threads", req.threads.to_string());
    if cancel_asked() {
        crate::tell(words::CANCELLED_SAVE);
        return EXIT_CANCELLED;
    }

    // 2. Open.
    let t0 = Instant::now();
    let store = match Store::open(&input, budget) {
        Ok(s) => s,
        Err(e) => {
            trace.set_ms("open_ms", ms(t0, Instant::now()));
            let f = failure(&e, Doing::Open, &name_of(&input));
            crate::tell(&f.said);
            return f.exit;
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
        Err(e) => {
            let f = failure(&e, Doing::Read, &read_name);
            crate::tell(&f.said);
            return f.exit;
        }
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
            crate::say(&words::saved(
                &name_of(&saved.path),
                saved.width,
                saved.height,
                saved.bytes,
                saved.seconds,
                &saved.colour,
            ));
            if let Some(w) = status.warning() {
                crate::tell(&words::note(&w));
            }
            if h.bits > 8 {
                crate::tell(&words::note_bits(h.bits));
            }
            EXIT_DONE
        }
        Err(Refusal::Load(e)) => {
            let f = failure(&e, Doing::Read, &read_name);
            crate::tell(&f.said);
            f.exit
        }
        Err(Refusal::Words(e)) => {
            crate::tell(&words::couldnt_save(&name_of(&output), &plain_words(&e, Doing::Save)));
            EXIT_FAILED
        }
        Err(Refusal::NotYet(n)) => {
            crate::tell(&not_yet_words(&n));
            EXIT_NOT_YET
        }
        Err(Refusal::Cancelled) => {
            crate::tell(words::CANCELLED_SAVE);
            EXIT_CANCELLED
        }
    }
}
