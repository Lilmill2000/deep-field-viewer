//! `DFV_TRACE=<file>` (PHASE3_DESIGN §3.6): one JSON line per picture shown,
//! in the spike's format (native/spike/README.md, "Trace fields"), so that
//! `bench/open_bench.py`'s `read_trace` / `trace_fields` read it unchanged.
//!
//! Times are Unix seconds from `GetSystemTimePreciseAsFileTime`, except
//! `process_created` (`GetProcessTimes`); on Linux and macOS from their clock,
//! and what they know of the process (Linux: in steps of 10 ms). The file is
//! opened, and `DwmFlush` waited on, by a `trace` thread that starts at the first traced paint: the
//! window's thread never waits for DWM or the file, and an untraced run takes
//! the same way to the first picture as a traced one.

use std::fs::File;
use std::io::Write;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::json;

/// The fields of a line, in order (§3.6). `full_paint_done` (after the
/// first-frame fields) is when the last rows of the picture were painted:
/// the same as `first_paint_done` unless the first frame showed only the
/// bands that were in at 30 ms (§3.3).
#[cfg_attr(not(test), allow(dead_code))] // the tests check the line against it
pub const FIELDS: [&str; 29] = [
    "seq",
    "trigger",
    "file",
    "width",
    "height",
    "orientation",
    "error",
    "process_created",
    "main_entered",
    "key_pressed",
    "decode_started",
    "decode_done",
    "window_created",
    "window_shown",
    "first_paint_done",
    "dwm_flushed",
    "read_ms",
    "decode_ms",
    "scale_ms",
    "first_band",
    "preview",
    "cache_hit",
    "fade",
    "modules_at_first_frame",
    "workers",
    "full_paint_done",
    "steps",
    "show_messages",
    "modules_before_show",
];

pub use sys::{now, process_created};

#[cfg(windows)]
mod sys {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    fn filetime_to_unix(ft: FILETIME) -> f64 {
        let t = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
        // 100 ns ticks since 1601-01-01; the Unix epoch is 11644473600 s later.
        let ticks = t as i64 - 116_444_736_000_000_000;
        (ticks / 10_000_000) as f64 + (ticks % 10_000_000) as f64 / 1e7
    }

    /// Now, in Unix seconds.
    pub fn now() -> f64 {
        // SAFETY: no arguments.
        filetime_to_unix(unsafe { GetSystemTimePreciseAsFileTime() })
    }

    /// The process's creation time, in Unix seconds.
    pub fn process_created() -> f64 {
        let (mut c, mut e, mut k, mut u) = Default::default();
        // SAFETY: four FILETIMEs to write into; the pseudo-handle needs no closing.
        match unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) } {
            Ok(()) => filetime_to_unix(c),
            Err(_) => f64::NAN,
        }
    }
}

#[cfg(unix)]
mod sys {
    /// Now, in Unix seconds.
    pub fn now() -> f64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(f64::NAN, |t| t.as_secs_f64())
    }

    /// The process's creation time, in Unix seconds.
    pub fn process_created() -> f64 {
        created().unwrap_or(f64::NAN)
    }

    /// Linux counts it from the PC's own start, in clock ticks.
    #[cfg(target_os = "linux")]
    fn created() -> Option<f64> {
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        let ticks: f64 = stat[stat.rfind(')')? + 1..].split_whitespace().nth(19)?.parse().ok()?;
        let mut up = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: a number is asked for, and one timespec to write.
        let (hz, ok) = unsafe { (libc::sysconf(libc::_SC_CLK_TCK), libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut up)) };
        (ok == 0 && hz > 0).then(|| now() - (up.tv_sec as f64 + up.tv_nsec as f64 / 1e9) + ticks / hz as f64)
    }

    #[cfg(target_os = "macos")]
    fn created() -> Option<f64> {
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: numbers only; one of them to write, its size given.
        let i = unsafe {
            let mut i: libc::proc_bsdinfo = std::mem::zeroed();
            let to = (&mut i as *mut libc::proc_bsdinfo).cast();
            (libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTBSDINFO, 0, to, size) == size).then_some(i)?
        };
        Some(i.pbi_start_tvsec as f64 + i.pbi_start_tvusec as f64 / 1e6)
    }
}

/// Unix seconds of an `Instant`, through a pair read together at start-up.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    at: Instant,
    unix: f64,
}

impl Clock {
    pub fn new() -> Clock {
        Clock { at: Instant::now(), unix: now() }
    }

    pub fn unix(&self, t: Instant) -> f64 {
        if t >= self.at {
            self.unix + (t - self.at).as_secs_f64()
        } else {
            self.unix - (self.at - t).as_secs_f64()
        }
    }
}

/// Everything on one line but `dwm_flushed`, which the trace thread adds.
#[derive(Clone, Debug, Default)]
pub struct Record {
    pub seq: u32,
    pub trigger: &'static str,
    pub file: String,
    pub width: u32,
    pub height: u32,
    pub orientation: u8,
    pub error: Option<String>,
    pub process_created: f64,
    pub main_entered: f64,
    pub key_pressed: Option<f64>,
    pub decode_started: f64,
    pub decode_done: Option<f64>,
    pub window_created: f64,
    pub window_shown: f64,
    pub first_paint_done: f64,
    pub read_ms: Option<f64>,
    pub decode_ms: Option<f64>,
    pub scale_ms: f64,
    pub first_band: Option<f64>,
    pub preview: bool,
    pub cache_hit: bool,
    pub fade: &'static str,
    /// Test mode only (DFV_TEST=1); None writes null.
    pub modules_at_first_frame: Option<Vec<String>>,
    pub workers: Option<usize>,
    pub full_paint_done: Option<f64>,
    /// P4-1 (PHASE4_DESIGN 3.1): the start-up steps so far, as JSON
    /// (`steps::json`), the messages of the show, and (test mode) the modules
    /// loaded before the show. None writes null.
    pub steps: Option<String>,
    pub show_messages: Option<String>,
    pub modules_before_show: Option<Vec<String>>,
}

fn num(v: f64, places: usize) -> String {
    if v.is_finite() {
        format!("{v:.places$}")
    } else {
        "null".into()
    }
}

fn opt(v: Option<f64>, places: usize) -> String {
    v.map_or("null".into(), |x| num(x, places))
}

fn modules(m: &Option<Vec<String>>) -> String {
    match m {
        Some(m) => format!("[{}]", m.iter().map(|s| json::str(s)).collect::<Vec<_>>().join(",")),
        None => "null".into(),
    }
}

/// The steps line (P4-1): written when the viewer exits (and by
/// `DFV_SIM_EXIT_AT`), after every picture's line, with every step stamped.
/// `trigger` is "steps" (bench/open_bench.py's `read_trace` users skip it).
pub fn steps_line(process_created: f64, main_entered: f64, exit_at: Option<&str>, steps: &str, show_messages: &str) -> String {
    format!(
        "{{\"seq\":0,\"trigger\":\"steps\",\"process_created\":{},\"main_entered\":{},\"exit_at\":{},\"tsc_hz\":{},\"steps\":{},\"show_messages\":{}}}\n",
        num(process_created, 6),
        num(main_entered, 6),
        exit_at.map_or("null".into(), json::str),
        super::steps::tsc_hz().map_or("null".into(), |h| num(h, 0)),
        steps,
        show_messages
    )
}

/// The JSON line (with its newline) for `r` and the `dwm_flushed` time.
pub fn line(r: &Record, dwm_flushed: Option<f64>) -> String {
    let mut o = String::with_capacity(1024);
    let mut field = |name: &str, value: String| {
        o.push(if o.is_empty() { '{' } else { ',' });
        o.push_str(&json::str(name));
        o.push(':');
        o.push_str(&value);
    };
    field("seq", r.seq.to_string());
    field("trigger", json::str(r.trigger));
    field("file", json::str(&r.file));
    field("width", r.width.to_string());
    field("height", r.height.to_string());
    field("orientation", r.orientation.to_string());
    field("error", r.error.as_deref().map_or("null".into(), json::str));
    field("process_created", num(r.process_created, 6));
    field("main_entered", num(r.main_entered, 6));
    field("key_pressed", opt(r.key_pressed, 6));
    field("decode_started", num(r.decode_started, 6));
    field("decode_done", opt(r.decode_done, 6));
    field("window_created", num(r.window_created, 6));
    field("window_shown", num(r.window_shown, 6));
    field("first_paint_done", num(r.first_paint_done, 6));
    field("dwm_flushed", opt(dwm_flushed, 6));
    field("read_ms", opt(r.read_ms, 3));
    field("decode_ms", opt(r.decode_ms, 3));
    field("scale_ms", num(r.scale_ms, 3));
    field("first_band", opt(r.first_band, 6));
    field("preview", r.preview.to_string());
    field("cache_hit", r.cache_hit.to_string());
    field("fade", json::str(r.fade));
    field("modules_at_first_frame", modules(&r.modules_at_first_frame));
    field("workers", r.workers.map_or("null".into(), |w| w.to_string()));
    field("full_paint_done", opt(r.full_paint_done, 6));
    field("steps", r.steps.clone().unwrap_or_else(|| "null".into()));
    field("show_messages", r.show_messages.clone().unwrap_or_else(|| "null".into()));
    field("modules_before_show", modules(&r.modules_before_show));
    o.push_str("}\n");
    o
}

enum Job {
    /// A picture's first frame was painted (and GDI flushed): wait for the
    /// next composition and keep its time for line `seq`.
    Painted(u32),
    /// Line `seq` is complete: write it.
    Line(Record),
    /// A line as it is (the steps line).
    Raw(String),
}

/// The trace thread (started on first use).
pub struct Tracer {
    path: std::ffi::OsString,
    tx: Option<mpsc::Sender<Job>>,
    handle: Option<std::thread::JoinHandle<()>>,
    failed: bool,
}

impl Tracer {
    pub fn new(path: std::ffi::OsString) -> Tracer {
        Tracer { path, tx: None, handle: None, failed: false }
    }

    fn send(&mut self, job: Job) {
        if self.failed {
            return;
        }
        if self.tx.is_none() {
            let (tx, rx) = mpsc::channel();
            let path = self.path.clone();
            match std::thread::Builder::new().name("trace".into()).spawn(move || run(path, rx)) {
                Ok(h) => {
                    super::steps::spawned();
                    self.tx = Some(tx);
                    self.handle = Some(h);
                }
                Err(_) => {
                    self.failed = true;
                    return;
                }
            }
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send(job);
        }
    }

    pub fn painted(&mut self, seq: u32) {
        self.send(Job::Painted(seq));
    }

    pub fn line(&mut self, r: Record) {
        self.send(Job::Line(r));
    }

    pub fn raw(&mut self, l: String) {
        self.send(Job::Raw(l));
    }

    /// Let the thread write what it holds (each line waits about one
    /// composition), at most `limit`, so the process can never hang on exit.
    pub fn finish(mut self, limit: Duration) {
        drop(self.tx.take());
        if let Some(h) = self.handle.take() {
            let until = Instant::now() + limit;
            while !h.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

fn run(path: std::ffi::OsString, rx: mpsc::Receiver<Job>) {
    let mut file: Option<File> = None;
    let mut open_failed = false;
    let mut flushed: Vec<(u32, f64)> = Vec::new();
    for job in rx {
        match job {
            Job::Painted(seq) => {
                // (Elsewhere the time it was handed over is the last there is.)
                #[cfg(windows)]
                let _ = super::startup::dwm_flush();
                flushed.push((seq, now()));
            }
            job => {
                let text = match job {
                    Job::Line(r) => {
                        let dwm = flushed.iter().find(|(s, _)| *s == r.seq).map(|(_, t)| *t);
                        flushed.retain(|(s, _)| *s != r.seq);
                        line(&r, dwm)
                    }
                    Job::Raw(l) => l,
                    Job::Painted(_) => continue,
                };
                if file.is_none() && !open_failed {
                    file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok();
                    open_failed = file.is_none();
                }
                if let Some(f) = file.as_mut() {
                    let _ = f.write_all(text.as_bytes());
                    let _ = f.flush();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_in_order() {
        let r = Record {
            seq: 1,
            trigger: "argv",
            file: r#"C:\a "b".jpg"#.into(),
            width: 5202,
            height: 3464,
            orientation: 1,
            fade: "windows",
            modules_at_first_frame: Some(vec!["ntdll.dll".into(), "user32.dll".into()]),
            workers: Some(32),
            ..Default::default()
        };
        let l = line(&r, Some(12.5));
        assert!(l.ends_with("}\n") && !l[..l.len() - 1].contains('\n'));
        let mut at = 0;
        for f in FIELDS {
            let key = format!("\"{f}\":");
            let i = l[at..].find(&key).unwrap_or_else(|| panic!("{f} missing or out of order in {l}"));
            at += i + key.len();
        }
        assert!(l.contains(r#""file":"C:\\a \"b\".jpg""#), "{l}");
        assert!(l.contains(r#""modules_at_first_frame":["ntdll.dll","user32.dll"]"#));
        assert!(l.contains(r#""dwm_flushed":12.500000"#));
        assert!(l.contains(r#""key_pressed":null"#) && l.contains(r#""error":null"#));
        assert!(l.contains(r#""fade":"windows""#) && l.contains(r#""preview":false"#));
    }

    #[test]
    fn steps_line_is_one_json_object() {
        let l = steps_line(10.5, 10.51, Some("main"), "[[\"main\",10.51,0,0,0,0,1,0,2,3,4,5,6]]", "[]");
        assert!(l.ends_with("}\n") && !l[..l.len() - 1].contains('\n'), "{l}");
        assert!(l.starts_with(r#"{"seq":0,"trigger":"steps","process_created":10.500000,"main_entered":10.510000,"exit_at":"main","tsc_hz":"#), "{l}");
        assert!(l.contains(r#""steps":[["main",10.51,"#) && l.contains(r#""show_messages":[]}"#), "{l}");
        assert!(steps_line(1.0, f64::NAN, None, "[]", "null").contains(r#""main_entered":null,"exit_at":null"#));
    }

    #[test]
    fn clock_converts_instants() {
        let c = Clock::new();
        let later = c.at + Duration::from_millis(250);
        assert!((c.unix(later) - c.unix - 0.25).abs() < 1e-9);
        assert!((now() - c.unix).abs() < 5.0);
        // (Of a program that has just been started, by whatever clock.)
        let age = now() - process_created();
        assert!((-0.02..86_400.0).contains(&age), "{age}");
    }
}
