//! `dfv_app decode <in> --raw <out.raw>` (PHASE2_DESIGN §7.1): the picture's
//! pixels as the engine decodes them, for the tests to compare with Python's.
//!
//! `Store::open` + `load_frame` with `Budget::now()`, as `engine_bench --dump`
//! does, and the same files, so that `bench/engine_compare.py`'s reader
//! takes them unchanged:
//! - `<out.raw>`: width * height * 3 bytes, 8-bit RGB, upright, the
//!   picture's own numbers (levels[0]; not converted to sRGB);
//! - `<out>.json` (the extension replaced): one line of facts, or of the error;
//! - `<out>.icc` (the extension replaced): the profile, when there is one.
//!
//! Stale files of those names are removed first. Each is written as
//! `name.part` and then put in place, so a half-written dump never looks
//! complete; the `.json` comes last.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dfv_engine::{plain_words, Budget, Doing, Error, Frame, Header, Outcome, Store};

use crate::args::{base_name, Decode};
use crate::trace::{ms, Trace};
use crate::{console, files, json, words, EXIT_CANCELLED, EXIT_DONE, EXIT_FAILED, EXIT_NOT_YET, EXIT_USAGE};

/// The base name of a path as given (`os.path.basename`).
pub fn name_of(path: &Path) -> String {
    base_name(&path.to_string_lossy()).to_string()
}

/// What the app tells the user about an engine error, and the exit code.
pub struct Failure {
    /// The window's words (A.2): the frame and `plain_words`. Also for
    /// `needs_fallback`, so the tests can compare it with Python's.
    pub text: String,
    /// What goes to stderr: `text`, or A.3 row 2 when `needs_fallback`.
    pub said: String,
    pub exit: i32,
}

/// `Can't open {name}:` / `Couldn't read {name}:` + `plain_words`; exit 1,
/// or 3 ("not yet") when the engine leaves the picture to the fallback.
pub fn failure(e: &Error, doing: Doing, name: &str) -> Failure {
    let words = plain_words(e, doing);
    let text = match doing {
        Doing::Read => words::couldnt_read(name, &words),
        Doing::Save => words::couldnt_save(name, &words),
        Doing::Open | Doing::Start => words::cant_open(name, &words),
    };
    if e.needs_fallback {
        Failure { said: words::not_yet_read(name, &e.to_string()), text, exit: EXIT_NOT_YET }
    } else {
        Failure { said: text.clone(), text, exit: EXIT_FAILED }
    }
}

/// The error's fields of the JSON (§7.1), for `decode` and `info --json`.
pub fn put_error(o: &mut json::Obj, e: &Error, doing: Doing, f: &Failure) {
    o.put("error", json::str(&e.to_string()))
        .put("error_kind", json::str(e.kind.python_name()))
        .put("needs_fallback", e.needs_fallback.to_string())
        .put("doing", json::str(if doing == Doing::Read { "read" } else { "open" }))
        .put("text", json::str(&f.text));
}

/// Whether Ctrl+C has been pressed.
pub fn cancel_asked() -> bool {
    console::cancel_flag().load(Ordering::Acquire) != 0
}

/// `store.load_frame()`, with Ctrl+C passed on to the load as a cancel.
fn load_cancellable(store: &Store) -> Result<(Frame, Outcome), Error> {
    /// (However the load ends, or the scope waits for ever.)
    struct Ended<'a>(&'a AtomicBool);
    impl Drop for Ended<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }
    let done = AtomicBool::new(false);
    std::thread::scope(|s| {
        let _ended = Ended(&done);
        s.spawn(|| {
            while !done.load(Ordering::Acquire) {
                if cancel_asked() {
                    store.status().cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        store.load_frame()
    })
}

/// The three files of the dump.
struct Names {
    raw: PathBuf,
    side: PathBuf,
    icc: PathBuf,
}

impl Names {
    fn new(raw: &Path) -> Names {
        Names { raw: raw.to_path_buf(), side: raw.with_extension("json"), icc: raw.with_extension("icc") }
    }

    fn all(&self) -> [&Path; 3] {
        [&self.raw, &self.side, &self.icc]
    }

    /// Whether `.raw` is itself named `.json` or `.icc` (any case): then the
    /// facts or the profile would be written over the pixels.
    fn raw_is_a_side_file(&self) -> bool {
        self.raw
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("icc"))
    }

    /// Remove every file of the dump (stale ones first, or a dump left
    /// half done by a failure). Missing files are fine.
    fn remove(&self) -> std::io::Result<()> {
        for p in self.all() {
            files::remove(p)?;
        }
        Ok(())
    }
}

/// The facts' line (the same keys and numbers as engine_bench's `dump`, then
/// `kind` and `load_ms`).
fn facts_line(h: &Header, outcome: &Outcome, load_ms: f64) -> String {
    let mut o = json::Obj::new();
    o.put("width", h.width.to_string())
        .put("height", h.height.to_string())
        .put("how", json::str(&outcome.how))
        .put("warning", json::opt_str(outcome.warning.as_deref()))
        .put("icc", h.icc.as_ref().map_or("null".into(), |i| i.len().to_string()))
        .put("ppi", json::float(h.ppi))
        .put("bits", h.bits.to_string())
        .put("grey", h.grey.to_string())
        .put("turn", h.turn.to_string())
        .put("error", "null".into())
        .put("kind", json::str(h.kind.as_str()))
        .put("load_ms", json::ms(Some(load_ms)));
    o.line()
}

/// Write the pixels, the profile and then the facts, each through its `.part`.
fn write_dump(names: &Names, frame: &mut Frame, h: &Header, line: &str) -> std::io::Result<()> {
    let rows = frame.rows();
    files::write_via_part(&names.raw, |f| f.write_all(rows))?;
    if let Some(icc) = &h.icc {
        files::write_via_part(&names.icc, |f| f.write_all(icc))?;
    }
    files::write_via_part(&names.side, |f| f.write_all(format!("{line}\n").as_bytes()))
}

/// The error's JSON, written to the `.json` (§7.1). A failure to write it
/// is told on stderr; the exit code stays the error's.
fn write_error(names: &Names, e: &Error, doing: Doing, f: &Failure, kind: Option<&str>, load_ms: Option<f64>) {
    let mut o = json::Obj::new();
    put_error(&mut o, e, doing, f);
    o.put("kind", json::opt_str(kind)).put("load_ms", json::ms(load_ms));
    let line = o.line();
    if let Err(err) = files::write_via_part(&names.side, |fh| fh.write_all(format!("{line}\n").as_bytes())) {
        crate::tell(&save_failed(&names.side, &err));
    }
}

/// `Couldn't save {name}:` + `plain_words(e, Save)` for a file of the dump.
fn save_failed(path: &Path, err: &std::io::Error) -> String {
    words::couldnt_save(&name_of(path), &plain_words(&files::save_error(err), Doing::Save))
}

pub fn run(d: &Decode, trace: &mut Trace) -> i32 {
    let input = PathBuf::from(&d.input);
    let names = Names::new(Path::new(&d.raw));
    trace.set("in", json::str(&input.to_string_lossy()));
    trace.set("out", json::str(&names.raw.to_string_lossy()));
    trace.set("fmt", json::str("raw"));

    // A test tool: it never writes over the picture (nor removes it as a
    // "stale" .json or .icc).
    if names.all().iter().any(|p| files::samefile(p, &input) || files::samefile(&files::part_name(p), &input)) {
        crate::tell(&words::usage(&words::decode_over_picture()));
        return EXIT_USAGE;
    }
    if names.raw_is_a_side_file() {
        crate::tell(&words::usage(&words::decode_raw_named_like_side()));
        return EXIT_USAGE;
    }
    if let Err(err) = names.remove() {
        crate::tell(&save_failed(&names.raw, &err));
        return EXIT_FAILED;
    }
    if cancel_asked() {
        crate::tell(words::CANCELLED);
        return EXIT_CANCELLED;
    }

    let t0 = Instant::now();
    let store = match Store::open(&input, Budget::now()) {
        Ok(s) => s,
        Err(e) => {
            trace.set_ms("open_ms", ms(t0, Instant::now()));
            let f = failure(&e, Doing::Open, &name_of(&input));
            write_error(&names, &e, Doing::Open, &f, None, None);
            crate::tell(&f.said);
            return f.exit;
        }
    };
    let t_open = Instant::now();
    trace.set_ms("open_ms", ms(t0, t_open));
    let h = store.header().clone();
    trace.set("how", json::str(&h.how));
    trace.set("threads", store.workers().to_string());

    let result = load_cancellable(&store);
    let t_done = Instant::now();
    let load_ms = ms(t_open, t_done);
    trace.set_ms("load_ms", load_ms);
    if let Some(at) = store.status().first_band_at() {
        trace.set_ms("first_band_ms", ms(t0, at));
    }
    if store.status().cancelled() || cancel_asked() {
        crate::tell(words::CANCELLED);
        return EXIT_CANCELLED;
    }
    let (mut frame, outcome) = match result {
        Ok(r) => r,
        Err(e) => {
            let f = failure(&e, Doing::Read, &name_of(&h.path));
            write_error(&names, &e, Doing::Read, &f, Some(h.kind.as_str()), Some(load_ms));
            crate::tell(&f.said);
            return f.exit;
        }
    };
    drop(store);
    trace.set("how", json::str(&outcome.how));

    let t_write = Instant::now();
    let line = facts_line(&h, &outcome, load_ms);
    if let Err(err) = write_dump(&names, &mut frame, &h, &line) {
        let _ = names.remove();
        crate::tell(&save_failed(&names.raw, &err));
        return EXIT_FAILED;
    }
    trace.set_ms("write_ms", ms(t_write, Instant::now()));
    trace.set("bytes", (h.width as u64 * h.height as u64 * 3).to_string());
    trace.set("from_ram", "true".into());
    if let Some(w) = &outcome.warning {
        crate::tell(&words::note(w));
    }
    EXIT_DONE
}

#[cfg(test)]
mod tests {
    use super::*;
    use dfv_engine::ErrorKind;

    #[test]
    fn names_of_the_dump() {
        let n = Names::new(Path::new(r"C:\t\frame.raw"));
        assert_eq!(n.side, PathBuf::from(r"C:\t\frame.json"));
        assert_eq!(n.icc, PathBuf::from(r"C:\t\frame.icc"));
        let n = Names::new(Path::new(r"C:\t\frame"));
        assert_eq!(n.side, PathBuf::from(r"C:\t\frame.json"));
    }

    #[test]
    fn failure_frames_and_codes() {
        let e = Error::value("This file is empty, so there is no picture in it.");
        let f = failure(&e, Doing::Open, "a.jpg");
        assert_eq!(f.text, "Can't open a.jpg:\nThis file is empty, so there is no picture in it.");
        assert_eq!((f.said.as_str(), f.exit), (f.text.as_str(), EXIT_FAILED));
        let f = failure(&e, Doing::Read, "a.jpg");
        assert!(f.text.starts_with("Couldn't read a.jpg:\n"));
        let e = Error::new(ErrorKind::Unreadable, "nothing applied").fallback();
        let f = failure(&e, Doing::Open, "b.webp");
        assert_eq!(f.exit, EXIT_NOT_YET);
        assert_eq!(f.said, "Not yet: this tool can't read b.webp yet.\n(nothing applied)");
        assert!(f.text.starts_with("Can't open b.webp:\n"));
    }
}
