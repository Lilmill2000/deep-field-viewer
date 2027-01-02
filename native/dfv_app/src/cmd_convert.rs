//! `dfv_app convert <in> <out> [options]` (PHASE2_DESIGN §3.4): what
//! `bench/tools/dfv_export.py` does in Python. The work is `dfv_jobs::convert`'s; here
//! is what is told of it: the success line on stdout, the notes on stderr.

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dfv_engine::export::Progress;
use dfv_engine::{Budget, Store};

use crate::args::Convert;
use crate::trace::Trace;
use crate::{console, words, EXIT_DONE};

pub use dfv_jobs::convert::{fitted, opening, refusal_of, refused, request, Done, OneOfMany};

/// `dfv_jobs`' `convert`; one that isn't `many`'s is given up by Ctrl+C.
pub fn convert(
    c: &Convert,
    budget: Budget,
    opened: Option<Store>,
    many: Option<OneOfMany>,
    progress: Option<Arc<Progress>>,
    trace: &mut Trace,
) -> Done {
    use dfv_jobs::convert::{convert, Who};
    let who = many.map_or(Who::Alone { stop: console::cancel_flag(), join: &console::join }, Who::OneOfMany);
    convert(c, budget, opened, who, progress, trace)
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

