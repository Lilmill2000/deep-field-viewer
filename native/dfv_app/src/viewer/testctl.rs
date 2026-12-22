//! The test pipe (PHASE3_DESIGN §15.1), only with `DFV_TEST=1`.
//!
//! Started from `Msg::AfterFirst` (after the first frame, never on the
//! start-up path), a thread named `dfv-test` serves `\\.\pipe\dfv-test-{pid}`
//! (local clients only, one at a time): one JSON request a line, one JSON
//! reply a line. Requests that need the window's state are sent to the
//! window's thread (`Win::send(Msg::Test)`) and answered there, so every
//! reply is one consistent snapshot. Without `DFV_TEST=1` none of this runs:
//! no thread, no pipe.
//!
//! P3-2 has the ops the start-up test needs: `state`, `dump`, `to_widget`,
//! `boxes` and `close`. P3-3 adds `sync` (every message posted to the window
//! before it has been handled: input the test posts is answered in order)
//! and `clear_pan_log`. P3-4 adds `words` (every string of `words.rs` with
//! sample values) and the strips' state. P3-5 adds `open` (a path opened as
//! Ctrl+O or a drop opens it), `neighbour` and `read_exts` (folder.rs, for
//! the cross-check with Python), `hold_open`, `linger`, `fail_load`,
//! `pointer`, and `dump` with `"overlay": true` (the arrows drawn over the
//! canvas, as the screen shows it). P3-7 adds `foreground` (make "is the
//! foreground window" true, for the full-screen watch) and `dpi_changed` (a
//! `WM_DPICHANGED` sent from this thread, so its RECT is this process's,
//! through the real window procedure). P3-9 adds `hold_raw` (a camera RAW's
//! real decode waits while on; `DFV_TEST_HOLD_RAW=1` turns it on at start).

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::mem::ManuallyDrop;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};

use super::os::{Msg, Win};

static SYNC_SENT: AtomicU64 = AtomicU64::new(0);
static SYNC_DONE: AtomicU64 = AtomicU64::new(0);

/// The window has handled `Msg::Sync` number `n`.
pub fn synced(n: u64) {
    SYNC_DONE.fetch_max(n, Ordering::AcqRel);
}

/// Post a `Msg::Sync` behind everything posted so far and wait (up to
/// 10 s) until the window has handled it.
fn sync(win: Win) -> String {
    let n = SYNC_SENT.fetch_add(1, Ordering::AcqRel) + 1;
    if !win.post(Msg::Sync { n }) {
        return error("the window is gone");
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while SYNC_DONE.load(Ordering::Acquire) < n {
        if std::time::Instant::now() > end {
            return error("the window did not get to the sync");
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    "{\"ok\":true}".into()
}

/// The Job the pipe thread is asking about now (null otherwise). The window
/// answers `Msg::Test` only for this address, so one another program sent
/// (its number unknown) is ignored, never dereferenced.
static ASKING: AtomicPtr<Job> = AtomicPtr::new(std::ptr::null_mut());

/// The Job behind a `Msg::Test`'s address, if the pipe thread sent it.
fn job_for(at: isize) -> Option<*mut Job> {
    let p = ASKING.load(Ordering::Acquire);
    (!p.is_null() && p as isize == at).then_some(p)
}

/// `Msg::Test` on the window's thread: `answer` gives the reply to the pipe
/// thread's Job at the address `job`, if it is that.
pub fn answer_job(job: usize, answer: impl FnOnce(&Op) -> Option<String>) {
    if let Some(p) = job_for(job as isize) {
        // SAFETY: the pipe thread's Job, alive until `Win::send` returns.
        let job = unsafe { &mut *p };
        job.reply = answer(&job.op);
    }
}

/// `ERROR_PIPE_CONNECTED` as an HRESULT: the client came between create and connect.
const PIPE_CONNECTED: u32 = 0x8007_0217;

/// A value of a request (the requests are flat objects).
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Str(String),
    Num(f64),
    Bool(bool),
    Null,
}

/// What a request asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    State,
    /// `overlay`: with the arrows over the canvas, as presented.
    Dump { overlay: bool },
    /// Open `path` as `trigger` ("open": the dialog's, "drop") would.
    Open { path: String, trigger: String },
    Neighbour { path: String, step: i64 },
    ReadExts,
    HoldOpen { on: bool },
    /// A camera RAW's real decode waits while on (P3-9).
    HoldRaw { on: bool },
    Linger { ms: u64, open_delay_ms: u64 },
    FailLoad { text: String },
    /// Where the pointer is said to be (client px), or the real one again.
    Pointer { at: Option<(i32, i32)>, real: bool },
    ToWidget { x: f64, y: f64 },
    Boxes,
    ClearPanLog,
    /// Every viewer string with sample values (P3-4, `words::samples`).
    Words,
    /// P3-6: the preview cache's name for `path` (`preview_cache_path`) and its key.
    PreviewName { path: String },
    /// P3-6: the screen conversion: "auto" (the picture's), "none", or
    /// "identity" (a conversion that changes nothing, through the converting road).
    Colour { mode: String },
    /// P3-6: the view: fit, or `Canvas.set_zoom(zoom)` then `pan_by(dx, dy)` (device px).
    SetView { fit: bool, zoom: Option<f64>, pan: (f64, f64) },
    /// P3-6: time the picture's screen conversion on a `w` x `h` BGRX view,
    /// in rows on the pool as the canvas is drawn, `reps` times.
    ColourTime { w: u32, h: u32, reps: u32 },
    /// P3-7: "is the foreground window" true (or the real answer again).
    Foreground { on: bool },
    /// P3-10: the next-picture cache's state (§9).
    Cache,
    /// P3-11: the picture's section (§13.2) and the SHA-1 of its level 0.
    /// P4-6: asked for as a hand-off would ask (made then); `make: false`
    /// only says whether one exists.
    Section { make: bool },
    /// P3-11: Ctrl is said to be down for the keys the test posts (Ctrl+S).
    Modifiers { ctrl: bool },
    /// P3-10: the cache's test switches: a prefetch running when the cache is
    /// dropped runs to its end (`keep_running`); ms each prefetch waits
    /// before its load (`delay_ms`); the counts forgotten (`reset`).
    Prefetch { keep_running: Option<bool>, delay_ms: Option<u64>, reset: bool },
    /// P4-1: the bytes held now and at peak by each owner (PHASE4_DESIGN 3.1).
    Memory,
}

/// One request for the window's thread, and its reply.
pub struct Job {
    pub op: Op,
    pub reply: Option<String>,
}

/// The pipe's name for this process.
pub fn pipe_name() -> String {
    format!(r"\\.\pipe\dfv-test-{}", std::process::id())
}

/// Start the pipe thread. False when it could not be started.
pub fn start(win: Win) -> bool {
    let ok = std::thread::Builder::new().name("dfv-test".into()).spawn(move || serve(win)).is_ok();
    if ok {
        super::steps::spawned();
    }
    ok
}

fn serve(win: Win) {
    let name: Vec<u16> = pipe_name().encode_utf16().chain(Some(0)).collect();
    // SAFETY: a NUL-terminated name; the default security (the creator and
    // administrators can write; remote clients are refused).
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            1 << 16,
            1 << 16,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        return;
    }
    // The handle lives as long as the process (the thread never returns
    // while the window is up); std's File gives buffered reads and writes on it.
    // SAFETY: a pipe handle this thread owns.
    let file = ManuallyDrop::new(unsafe { File::from_raw_handle(handle.0) });
    loop {
        // SAFETY: our pipe handle, synchronous.
        if let Err(e) = unsafe { ConnectNamedPipe(handle, None) } {
            if e.code().0 as u32 != PIPE_CONNECTED {
                // E.g. ERROR_NO_DATA: a client came and went before the
                // connect. The instance must be disconnected before it can
                // listen again, else every later connect fails the same way.
                // SAFETY: our pipe handle.
                unsafe {
                    let _ = DisconnectNamedPipe(handle);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
        }
        let mut reader = BufReader::new(&*file);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if line.trim().is_empty() {
                continue;
            }
            let reply = answer(win, line.trim());
            let mut out = &*file;
            if out.write_all(reply.as_bytes()).and_then(|_| out.write_all(b"\n")).and_then(|_| out.flush()).is_err() {
                break;
            }
        }
        // SAFETY: our pipe handle.
        unsafe {
            let _ = DisconnectNamedPipe(HANDLE(file.as_raw_handle()));
        }
    }
}

fn error(text: &str) -> String {
    format!("{{\"error\":{}}}", crate::json::str(text))
}

/// The reply to one request line.
fn answer(win: Win, line: &str) -> String {
    let fields = match parse(line) {
        Ok(f) => f,
        Err(e) => return error(&format!("bad request: {e}")),
    };
    let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let num = |k: &str| match get(k) {
        Some(Value::Num(n)) => Ok(n),
        _ => Err(format!("\"{k}\" must be a number")),
    };
    let op = match get("op") {
        Some(Value::Str(s)) => s,
        _ => return error("no \"op\""),
    };
    let text = |k: &str| match get(k) {
        Some(Value::Str(s)) => Ok(s),
        _ => Err(format!("\"{k}\" must be a string")),
    };
    let flag = |k: &str, default: bool| match get(k) {
        Some(Value::Bool(b)) => b,
        _ => default,
    };
    let op = match op.as_str() {
        "state" => Op::State,
        "dump" => Op::Dump { overlay: flag("overlay", false) },
        "read_exts" => Op::ReadExts,
        "open" => match text("path") {
            Ok(path) => Op::Open { path, trigger: text("trigger").unwrap_or_else(|_| "open".into()) },
            Err(e) => return error(&e),
        },
        "neighbour" => match (text("path"), num("step")) {
            (Ok(path), Ok(step)) if step.fract() == 0.0 && step.abs() < 1e9 => Op::Neighbour { path, step: step as i64 },
            (Err(e), _) | (_, Err(e)) => return error(&e),
            _ => return error("\"step\" must be a whole number"),
        },
        "hold_open" => Op::HoldOpen { on: flag("on", true) },
        "hold_raw" => Op::HoldRaw { on: flag("on", true) },
        "linger" => {
            let ms = num("ms").unwrap_or(0.0);
            let delay = num("open_delay_ms").unwrap_or(0.0);
            if !(0.0..=60_000.0).contains(&ms) || !(0.0..=60_000.0).contains(&delay) {
                return error("\"ms\" and \"open_delay_ms\" must be 0 to 60000");
            }
            Op::Linger { ms: ms as u64, open_delay_ms: delay as u64 }
        }
        "fail_load" => match text("text") {
            Ok(t) => Op::FailLoad { text: t },
            Err(e) => return error(&e),
        },
        "pointer" => {
            if flag("real", false) {
                Op::Pointer { at: None, real: true }
            } else {
                match (num("x"), num("y")) {
                    (Ok(x), Ok(y)) => Op::Pointer { at: Some((x.round() as i32, y.round() as i32)), real: false },
                    // Neither: back to the moves the test posts.
                    _ if get("x").is_none() && get("y").is_none() => Op::Pointer { at: None, real: false },
                    (Err(e), _) | (_, Err(e)) => return error(&e),
                }
            }
        }
        "boxes" => Op::Boxes,
        "clear_pan_log" => Op::ClearPanLog,
        "words" => Op::Words,
        "preview_name" => match text("path") {
            Ok(path) => Op::PreviewName { path },
            Err(e) => return error(&e),
        },
        "colour" => match text("mode") {
            Ok(m) if ["auto", "none", "identity"].contains(&m.as_str()) => Op::Colour { mode: m },
            Ok(_) => return error("\"mode\" must be auto, none or identity"),
            Err(e) => return error(&e),
        },
        "view" => {
            let zoom = num("zoom").ok().filter(|z| z.is_finite() && *z > 0.0);
            let pan = (num("dx").unwrap_or(0.0), num("dy").unwrap_or(0.0));
            if !(pan.0.is_finite() && pan.1.is_finite()) {
                return error("\"dx\" and \"dy\" must be numbers");
            }
            Op::SetView { fit: flag("fit", false), zoom, pan }
        }
        "colour_time" => {
            let (w, h, reps) = (num("w").unwrap_or(3840.0), num("h").unwrap_or(2160.0), num("reps").unwrap_or(10.0));
            if !(1.0..=16384.0).contains(&w) || !(1.0..=16384.0).contains(&h) || !(1.0..=1000.0).contains(&reps) {
                return error("\"w\", \"h\" 1 to 16384, \"reps\" 1 to 1000");
            }
            Op::ColourTime { w: w as u32, h: h as u32, reps: reps as u32 }
        }
        "sync" => return sync(win),
        // P4-1: CPU by thread, answered on this thread (no window state needed).
        "cpu" => return super::steps::cpu_json(),
        "memory" => Op::Memory,
        "foreground" => Op::Foreground { on: flag("on", true) },
        "cache" => Op::Cache,
        "section" => Op::Section { make: flag("make", true) },
        "modifiers" => Op::Modifiers { ctrl: flag("ctrl", false) },
        "prefetch" => {
            let keep_running = match get("keep_running") {
                Some(Value::Bool(b)) => Some(b),
                _ => None,
            };
            let delay_ms = match num("delay_ms") {
                Ok(d) if d >= 0.0 && d.fract() == 0.0 => Some(d as u64),
                Ok(_) => return error("\"delay_ms\" must be a whole number of ms"),
                Err(_) => None,
            };
            Op::Prefetch { keep_running, delay_ms, reset: flag("reset", false) }
        }
        "dpi_changed" => {
            let dpi = match num("dpi") {
                Ok(d) if (48.0..=960.0).contains(&d) => d as u32,
                _ => return error("\"dpi\" must be 48 to 960"),
            };
            let given = [num("left"), num("top"), num("right"), num("bottom")];
            // Without all four, the window's own rectangle (the size it has).
            let to = match given {
                [Ok(l), Ok(t), Ok(r), Ok(b)] => Some([l as i32, t as i32, r as i32, b as i32]),
                _ => None,
            };
            win.say_dpi(dpi, to);
            return "{\"ok\":true}".into();
        }
        "to_widget" => match (num("x"), num("y")) {
            (Ok(x), Ok(y)) => Op::ToWidget { x, y },
            (Err(e), _) | (_, Err(e)) => return error(&e),
        },
        "close" => {
            win.close();
            return "{\"ok\":true}".into();
        }
        other => return error(&format!("unknown op {other:?}")),
    };
    let mut job = Job { op, reply: None };
    let job_ptr: *mut Job = &mut job;
    ASKING.store(job_ptr, Ordering::Release);
    let reply = ask(win, job_ptr);
    ASKING.store(std::ptr::null_mut(), Ordering::Release);
    reply
}

/// `job`: alive for the whole call, touched only through this pointer.
fn ask(win: Win, job: *mut Job) -> String {
    // The window is busy (a handler running) only for as long as that
    // handler: try again a few times.
    for _ in 0..200 {
        // (`job` outlives the call: the window's thread answers before it
        // returns; a gone window answers nothing.)
        win.send(Msg::Test { job: job as usize });
        // SAFETY: the window's thread is done with it (`send` returned).
        if let Some(r) = unsafe { (*job).reply.take() } {
            return r;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    error("the window did not answer")
}

/// A flat JSON object: `{"key": value, ...}` with string, number, true,
/// false or null values.
pub fn parse(text: &str) -> Result<Vec<(String, Value)>, String> {
    let mut p = Parser { s: text.as_bytes(), i: 0 };
    p.ws();
    p.eat(b'{')?;
    let mut out = Vec::new();
    p.ws();
    if p.peek() == Some(b'}') {
        p.i += 1;
    } else {
        loop {
            p.ws();
            let k = p.string()?;
            p.ws();
            p.eat(b':')?;
            p.ws();
            let v = p.value()?;
            out.push((k, v));
            p.ws();
            match p.peek() {
                Some(b',') => p.i += 1,
                Some(b'}') => {
                    p.i += 1;
                    break;
                }
                _ => return Err(format!("',' or '}}' expected at {}", p.i)),
            }
        }
    }
    p.ws();
    if p.i != p.s.len() {
        return Err(format!("text after the object at {}", p.i));
    }
    Ok(out)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Result<(), String> {
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(format!("'{}' expected at {}", c as char, self.i))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.eat(b'"')?;
        let mut out: Vec<u16> = Vec::new();
        let mut raw: Vec<u8> = Vec::new();
        let flush = |raw: &mut Vec<u8>, out: &mut Vec<u16>| {
            out.extend(String::from_utf8_lossy(raw).encode_utf16());
            raw.clear();
        };
        loop {
            let c = self.peek().ok_or("unterminated string")?;
            self.i += 1;
            match c {
                b'"' => break,
                b'\\' => {
                    flush(&mut raw, &mut out);
                    let e = self.peek().ok_or("unterminated escape")?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"' as u16),
                        b'\\' => out.push('\\' as u16),
                        b'/' => out.push('/' as u16),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'n' => out.push(10),
                        b'r' => out.push(13),
                        b't' => out.push(9),
                        b'u' => {
                            let hex = self.s.get(self.i..self.i + 4).ok_or("short \\u escape")?;
                            let hex = std::str::from_utf8(hex).map_err(|_| "bad \\u escape")?;
                            out.push(u16::from_str_radix(hex, 16).map_err(|_| "bad \\u escape")?);
                            self.i += 4;
                        }
                        _ => return Err(format!("bad escape at {}", self.i)),
                    }
                }
                c => raw.push(c),
            }
        }
        flush(&mut raw, &mut out);
        Ok(String::from_utf16_lossy(&out))
    }

    fn value(&mut self) -> Result<Value, String> {
        match self.peek() {
            Some(b'"') => Ok(Value::Str(self.string()?)),
            Some(b't') if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(Value::Bool(true))
            }
            Some(b'f') if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(Value::Bool(false))
            }
            Some(b'n') if self.s[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(Value::Null)
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.i;
                while matches!(self.peek(), Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')) {
                    self.i += 1;
                }
                let t = std::str::from_utf8(&self.s[start..self.i]).map_err(|_| "bad number")?;
                t.parse::<f64>().map(Value::Num).map_err(|_| format!("bad number {t:?}"))
            }
            _ => Err(format!("a value expected at {}", self.i)),
        }
    }
}

/// `{"x":..,"y":..,"w":..,"h":..}` of a rectangle.
pub fn rect_json(x: i32, y: i32, w: i32, h: i32) -> String {
    format!("{{\"x\":{x},\"y\":{y},\"w\":{w},\"h\":{h}}}")
}

/// A JSON list of strings.
pub fn str_list<'a>(items: impl IntoIterator<Item = &'a str>) -> String {
    let parts: Vec<String> = items.into_iter().map(crate::json::str).collect();
    format!("[{}]", parts.join(","))
}

/// A JSON number that is always valid (NaN and infinities are null).
pub fn num(x: f64) -> String {
    crate::json::float(Some(x))
}

#[cfg(test)]
mod tests {
    use super::super::app_start::Viewer;
    use super::*;

    #[test]
    fn parses_flat_objects() {
        let f = parse(r#" {"op":"to_widget", "x": 12.5, "y":-3e2, "real":true, "n":null, "f":false} "#).unwrap();
        assert_eq!(
            f,
            vec![
                ("op".into(), Value::Str("to_widget".into())),
                ("x".into(), Value::Num(12.5)),
                ("y".into(), Value::Num(-300.0)),
                ("real".into(), Value::Bool(true)),
                ("n".into(), Value::Null),
                ("f".into(), Value::Bool(false)),
            ]
        );
        assert_eq!(parse("{}").unwrap(), vec![]);
        let f = parse(r#"{"text":"a\"b\\c\nd\u00e9 \u2013 é"}"#).unwrap();
        assert_eq!(f[0].1, Value::Str("a\"b\\c\nd\u{e9} \u{2013} é".into()));
    }

    #[test]
    fn refuses_what_is_not_a_flat_object() {
        for bad in ["", "[]", "{", r#"{"op"}"#, r#"{"op":}"#, r#"{"op":"x",}"#, r#"{"op":"x"} x"#, r#"{"a":[1]}"#, r#"{"a":"x"#] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn answers_only_the_pipe_threads_job() {
        let mut job = Job { op: Op::Boxes, reply: None };
        let p: *mut Job = &mut job;
        assert_eq!(job_for(p as isize), None, "nothing asked yet");
        assert_eq!(job_for(0), None);
        ASKING.store(p, Ordering::Release);
        assert_eq!(job_for(p as isize), Some(p));
        assert_eq!(job_for(p as isize + 8), None, "another lParam is not ours");
        ASKING.store(std::ptr::null_mut(), Ordering::Release);
        assert_eq!(job_for(p as isize), None);

        // (In this test too, as `ASKING` is one for all.) The pipe's thread
        // is answered on the window's, by its message loop.
        let v = Viewer::open(None, (900, 641));
        let win = v.win;
        let pipe = std::thread::spawn(move || {
            [r#"{"op":"dpi_changed","dpi":192}"#, r#"{"op":"state"}"#, r#"{"op":"sync"}"#].map(|line| answer(win, line))
        });
        v.until("the replies", |_| pipe.is_finished());
        let [dpi, state, sync] = pipe.join().unwrap();
        assert_eq!((dpi.as_str(), sync.as_str()), (r#"{"ok":true}"#, r#"{"ok":true}"#));
        assert!(state.contains(r#""dpi":192,"#), "{state}");
        // Nobody waits for a window that goes, or that has gone.
        let pipe = std::thread::spawn(move || (0..2).for_each(|n| win.send(Msg::Sync { n })));
        while !win.seen(|s| s.waited_for()) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        win.gone();
        pipe.join().unwrap();
    }

    #[test]
    fn json_helpers() {
        assert_eq!(rect_json(0, 31, 900, 640), r#"{"x":0,"y":31,"w":900,"h":640}"#);
        assert_eq!(str_list(["a", "b\nc"]), r#"["a","b\nc"]"#);
        assert_eq!(num(f64::NAN), "null");
        assert_eq!(num(0.25), "0.25");
    }
}
