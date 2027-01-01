//! Gate 1 timing binary (docs/PHASE1_DESIGN.md section 8): opens and decodes
//! picture files in-process, with no window and no Python inside the timed
//! code, and prints one JSON line per file.
//!
//! Each timed run: `Store::open(path, budget)`, then `store.frame()` (the
//! frame the viewer loads into: a new one, or for an uncompressed RGB TIFF
//! the file's mapping, PHASE4_DESIGN 6.1) and `store.load(&frame)`. No zoom levels are built (what Gate 1 measures).
//! The frame is dropped between runs, so every run pays its own page faults
//! as the viewer would.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use dfv_engine::jpeg::{segments, set_damage_check, whole};
use dfv_engine::mapped::Mapped;
use dfv_engine::paths::long_path;
use dfv_engine::{identify, Budget, Error, Frame, How, Kind, Store};

#[path = "engine_bench/jpeg_stages.rs"]
mod jpeg_stages;

/// As `dfv_app` has it.
#[global_allocator]
static ALLOC: dfv_engine::sys::alloc::Alloc = dfv_engine::sys::alloc::Alloc;

const USAGE: &str = "\
engine_bench: time dfv_engine's open and decode, in-process (Gate 1)

Usage:
  engine_bench [--runs N] [--warmup N] [--threads N] [--ram BYTES]
               [--dump OUT.raw] [--no-check] [--label NAME] [--folder DIR]
               [--shown WxH] [--page N] <file>...
  engine_bench --webp-stages [--runs N] [--warmup N] [--threads N] <file.webp>...
  engine_bench --raw-stages [--runs N] [--warmup N] [--threads N] <RAW file>...
  engine_bench --jpeg-stages [--runs N] [--warmup N] <file.jpg>...
  engine_bench --rich [--runs N] [--warmup N] [--threads N] [--ram BYTES] <file>...
  engine_bench --frames [--runs N] [--warmup N] [--threads N] [--ram BYTES]
               [--dump OUT.raw] <file>...

Options:
  --runs N       timed runs per file (default 10; 3 for files of 100 MB and more)
  --warmup N     uncounted runs before the timed ones (default 1)
  --threads N    worker threads (default: the engine's worker_count())
  --ram BYTES    RAM budget (default: the free RAM now)
  --dump OUT.raw write the final frame as raw RGB, with a sidecar OUT.json
  --no-check     skip the check of damaged data
  --label NAME   label for the JSON line (default: the file name)
  --folder DIR   every .jpg in DIR, one after another in one process
  --shown WxH    as the viewer opens a picture for a room of that size: a drawing
                 (SVG, a page of a PDF) is drawn as large as that
  --page N       that page of a file of several, counted from 1
  --webp-stages  a lossy WebP's two stages timed apart (P5-5 step 1,
                 PHASE5_DESIGN 4.5): stage one alone, stage two alone on
                 one thread (from rows parsed before, into a frame already
                 faulted in), and the two-stage decode on --threads
  --raw-stages   a RAW's stages, one after another on --threads (P6-R5z): the
                 header, unpacking the sensor's samples, developing them
                 (demosaic, lens, colour, tone), and the rest
  --jpeg-stages  a baseline JPEG's stages, each alone on one thread (P6-R5n):
                 Huffman decode, inverse transform, upsampling with colour;
                 then of those pixels the export's: counting symbols, coding
                 strips, both at once, counting and keeping, writing what was kept; and
                 resizes to a half, a third and 1/1.7
  --rich         the picture with its transparency and all its bits, as a
                 conversion reads it (PHASE6_DESIGN 6.3)
  --frames       a moving picture's frames (P6-F8), from the opening to the
                 last: what the file says of them; then --runs times (default
                 0) how long each takes. With --dump every frame's canvas,
                 RGBA, one after the other
  -h, --help     show this text

Prints one JSON line per file (and with --folder, one more for the folder).
";

/// Files of this size and more get 3 timed runs by default, others 10.
const BIG_FILE: u64 = 100 * 1000 * 1000;

#[derive(Default)]
struct Args {
    runs: Option<usize>,
    warmup: usize,
    threads: Option<usize>,
    ram: Option<u64>,
    dump: Option<PathBuf>,
    check: bool,
    label: Option<String>,
    folder: Option<PathBuf>,
    webp_stages: bool,
    raw_stages: bool,
    jpeg_stages: bool,
    rich: bool,
    frames: bool,
    shown: Option<(f64, f64)>,
    page: u32,
    files: Vec<PathBuf>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args { warmup: 1, check: true, ..Args::default() };
    let mut it = args.iter();
    fn value<'a>(it: &mut std::slice::Iter<'a, String>, flag: &str) -> Result<&'a String, String> {
        it.next().ok_or_else(|| format!("{flag} needs a value"))
    }
    fn number<T: std::str::FromStr>(text: &str, flag: &str) -> Result<T, String> {
        text.parse().map_err(|_| format!("{flag}: not a number: {text}"))
    }
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--runs" => a.runs = Some(number(value(&mut it, arg)?, arg)?),
            "--warmup" => a.warmup = number(value(&mut it, arg)?, arg)?,
            "--threads" => {
                let n: usize = number(value(&mut it, arg)?, arg)?;
                if n == 0 {
                    return Err("--threads must be at least 1".into());
                }
                a.threads = Some(n);
            }
            "--ram" => a.ram = Some(number(value(&mut it, arg)?, arg)?),
            "--dump" => a.dump = Some(PathBuf::from(value(&mut it, arg)?)),
            "--no-check" => a.check = false,
            "--label" => a.label = Some(value(&mut it, arg)?.clone()),
            "--folder" => a.folder = Some(PathBuf::from(value(&mut it, arg)?)),
            "--webp-stages" => a.webp_stages = true,
            "--raw-stages" => a.raw_stages = true,
            "--jpeg-stages" => a.jpeg_stages = true,
            "--rich" => a.rich = true,
            "--frames" => a.frames = true,
            "--shown" => {
                let (w, h) = value(&mut it, arg)?.split_once('x').ok_or("--shown needs a size: 1600x900")?;
                a.shown = Some((number(w, arg)?, number(h, arg)?));
            }
            "--page" => a.page = number::<u32>(value(&mut it, arg)?, arg)?.saturating_sub(1),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s => a.files.push(PathBuf::from(s)),
        }
    }
    if a.runs == Some(0) && !a.frames {
        return Err("--runs must be at least 1".into());
    }
    if a.files.is_empty() && a.folder.is_none() {
        return Err("no file given".into());
    }
    if a.dump.is_some() && (a.files.len() != 1 || a.folder.is_some()) {
        return Err("--dump takes exactly one file".into());
    }
    if a.label.is_some() && (a.files.len() != 1 || a.folder.is_some()) {
        return Err("--label takes exactly one file".into());
    }
    Ok(a)
}

/// Every `.jpg` in `dir` (any case), sorted by name.
fn folder_jpegs(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg")))
        .collect();
    files.sort();
    Ok(files)
}

// -- Process counters ----------------------------------------------------------------

/// User + kernel CPU seconds this process has used.
#[cfg(unix)]
fn cpu_seconds() -> f64 {
    dfv_engine::sys::cpu().unwrap_or(f64::NAN)
}

/// The most memory this process has held, in bytes; what it has asked for,
/// Unix doesn't say.
#[cfg(unix)]
fn peak_memory() -> (f64, f64) {
    (dfv_engine::sys::peak().map_or(f64::NAN, |b| b as f64), f64::NAN)
}

/// User + kernel CPU seconds this process has used.
#[cfg(windows)]
fn cpu_seconds() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: four FILETIMEs to write into; the pseudo-handle needs no closing.
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }.is_err() {
        return f64::NAN;
    }
    let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 1e7;
    t(k) + t(u)
}

/// (PeakWorkingSetSize, PeakPagefileUsage) in bytes.
#[cfg(windows)]
fn peak_memory() -> (f64, f64) {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut m = PROCESS_MEMORY_COUNTERS { cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: `m` is a PROCESS_MEMORY_COUNTERS of the size given.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, m.cb) };
    if ok.as_bool() {
        (m.PeakWorkingSetSize as f64, m.PeakPagefileUsage as f64)
    } else {
        (0.0, 0.0)
    }
}

// -- JSON (by hand, no serde) ---------------------------------------------------------

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_str(s: Option<&str>) -> String {
    s.map_or_else(|| "null".into(), json_str)
}

/// A number with 3 decimals, or null when there is none.
fn json_num(x: Option<f64>) -> String {
    match x {
        Some(x) if x.is_finite() => format!("{x:.3}"),
        _ => "null".into(),
    }
}

fn json_list(xs: &[f64]) -> String {
    let items: Vec<String> = xs.iter().map(|&x| json_num(Some(x))).collect();
    format!("[{}]", items.join(","))
}

/// Line by line: `"key":value` pairs in the order given.
struct Obj(Vec<(&'static str, String)>);

impl Obj {
    fn new() -> Obj {
        Obj(Vec::new())
    }
    fn put(&mut self, key: &'static str, value: String) -> &mut Obj {
        self.0.push((key, value));
        self
    }
    fn line(&self) -> String {
        let parts: Vec<String> = self.0.iter().map(|(k, v)| format!("{}:{v}", json_str(k))).collect();
        format!("{{{}}}", parts.join(","))
    }
}

/// The middle value, as the open bench takes it (`sorted(xs)[len // 2]`).
fn median(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut s = xs.to_vec();
    s.sort_by(f64::total_cmp);
    Some(s[s.len() / 2])
}

fn min(xs: &[f64]) -> Option<f64> {
    xs.iter().copied().min_by(f64::total_cmp)
}

fn ms(a: Instant, b: Instant) -> f64 {
    b.duration_since(a).as_secs_f64() * 1000.0
}

// -- One file -------------------------------------------------------------------------

/// What one timed run measured.
struct Run {
    open_ms: f64,
    decode_ms: f64,
    total_ms: f64,
    first_band_ms: Option<f64>,
    cpu_s: f64,
}

/// What the store and the load said (the last run's).
struct Facts {
    width: u32,
    height: u32,
    turn: u8,
    how: String,
    warning: Option<String>,
    icc: Option<Vec<u8>>,
    ppi: Option<f64>,
    bits: u8,
    grey: bool,
    threads: usize,
}

/// One run: open, then a frame and the load into it.
fn run_once(path: &Path, args: &Args) -> Result<(Run, Facts, Frame), Error> {
    let mut budget = Budget::now();
    if let Some(n) = args.threads {
        budget.workers = n;
    }
    if let Some(r) = args.ram {
        budget.ram = r;
    }
    let cpu0 = cpu_seconds();
    let t0 = Instant::now();
    let how = How { page: args.page, ..How::default() };
    let store = match args.shown {
        Some(room) => Store::open_shown(path, budget, how, std::sync::Arc::new(move || room))?,
        None => Store::open_how(path, budget, how)?,
    };
    let t_open = Instant::now();
    let h = store.header();
    let frame = store.frame()?;
    let outcome = store.load(&frame)?;
    let t_done = Instant::now();
    let cpu1 = cpu_seconds();
    let run = Run {
        open_ms: ms(t0, t_open),
        decode_ms: ms(t_open, t_done),
        total_ms: ms(t0, t_done),
        first_band_ms: store.status().first_band_at().map(|t| ms(t0, t)),
        cpu_s: cpu1 - cpu0,
    };
    let facts = Facts {
        width: h.width,
        height: h.height,
        turn: h.turn,
        how: outcome.how,
        warning: outcome.warning,
        icc: h.icc.clone(),
        ppi: h.ppi,
        bits: h.bits,
        grey: h.grey,
        threads: store.workers(),
    };
    Ok((run, facts, frame))
}

/// The JPEG facts the bench reports outside the timed code: whether the
/// file has restart markers, and its bytes for the check timing.
fn jpeg_data(file: &Path) -> Option<Mapped> {
    Mapped::open(file, dfv_engine::available_ram(), "JPEG").ok()
}

/// The check alone (`whole::damage_check_only`), timed `runs` times on this
/// thread: what the whole-file path runs beside zune on a pool thread.
fn check_times(data: &[u8], runs: usize) -> Vec<f64> {
    let mut times = Vec::new();
    for _ in 0..runs {
        let t0 = Instant::now();
        let found = whole::damage_check_only(data);
        let t1 = Instant::now();
        if found.is_none() {
            return Vec::new();
        }
        times.push(ms(t0, t1));
    }
    times
}

/// Medians of one file, for the folder line.
struct Summary {
    total: Option<f64>,
    open: Option<f64>,
    decode: Option<f64>,
    failed: bool,
}

fn bench_file(path: &Path, label: &str, args: &Args) -> Summary {
    let file = long_path(path);
    let size = std::fs::metadata(&file).map(|m| m.len()).ok();
    let runs = args.runs.unwrap_or(if size.unwrap_or(0) >= BIG_FILE { 3 } else { 10 });
    let kind = identify(&file).ok().flatten();
    let data = (kind == Some(Kind::Jpeg)).then(|| jpeg_data(&file)).flatten();
    let restart = data
        .as_ref()
        .and_then(|d| segments::read_header(d).ok())
        .is_some_and(|h| h.restart.is_some_and(|r| r > 0));

    let mut timed: Vec<Run> = Vec::new();
    let mut facts: Option<Facts> = None;
    let mut error: Option<Error> = None;
    let mut last: Option<Frame> = None;
    for i in 0..args.warmup + runs {
        last = None; // the frame of the run before is dropped first
        match run_once(path, args) {
            Ok((run, f, frame)) => {
                if i >= args.warmup {
                    timed.push(run);
                    last = Some(frame);
                }
                facts = Some(f);
            }
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    let (peak_ws, peak_private) = peak_memory();

    // The check alone, when the whole-file path read the file and the check is on.
    let whole_path = facts.as_ref().is_some_and(|f| f.how == whole::HOW);
    let check_ms = match (&data, whole_path && args.check && error.is_none()) {
        (Some(d), true) => median(&check_times(d, runs)),
        _ => None,
    };
    drop(data);

    if let Some(out) = &args.dump {
        if let Err(e) = dump(out, last.take(), facts.as_ref(), error.as_ref()) {
            eprintln!("engine_bench: --dump {}: {e}", out.display());
        }
    }
    drop(last);

    let col = |f: fn(&Run) -> f64| timed.iter().map(f).collect::<Vec<f64>>();
    let total = col(|r| r.total_ms);
    let open = col(|r| r.open_ms);
    let decode = col(|r| r.decode_ms);
    let cpu = col(|r| r.cpu_s);
    let first: Vec<f64> = timed.iter().filter_map(|r| r.first_band_ms).collect();
    let budget = Budget::now();

    let mut o = Obj::new();
    o.put("label", json_str(label))
        .put("path", json_str(&path.to_string_lossy()))
        .put("size", size.map_or("null".into(), |s| s.to_string()))
        .put("kind", json_opt_str(kind.map(|k| k.as_str())))
        .put("how", json_opt_str(facts.as_ref().map(|f| f.how.as_str())))
        .put("width", facts.as_ref().map_or("null".into(), |f| f.width.to_string()))
        .put("height", facts.as_ref().map_or("null".into(), |f| f.height.to_string()))
        .put("turn", facts.as_ref().map_or("null".into(), |f| f.turn.to_string()))
        .put("restart", restart.to_string())
        .put("warning", json_opt_str(facts.as_ref().and_then(|f| f.warning.as_deref())))
        .put("error", json_opt_str(error.as_ref().map(|e| e.to_string()).as_deref()))
        .put("error_kind", json_opt_str(error.as_ref().map(|e| e.kind.python_name())))
        .put("check", args.check.to_string())
        .put("runs", timed.len().to_string())
        .put("warmup", args.warmup.to_string())
        .put("total_ms", json_list(&total))
        .put("open_ms", json_list(&open))
        .put("decode_ms", json_list(&decode))
        .put("first_band_ms", json_list(&first))
        .put("cpu_s", json_list(&cpu))
        .put("median_total_ms", json_num(median(&total)))
        .put("min_total_ms", json_num(min(&total)))
        .put("median_open_ms", json_num(median(&open)))
        .put("median_decode_ms", json_num(median(&decode)))
        .put("median_first_band_ms", json_num(median(&first)))
        .put("median_cpu_s", json_num(median(&cpu)))
        .put("median_check_ms", json_num(check_ms))
        .put("peak_ws_mb", json_num(Some(peak_ws / 1048576.0)))
        .put("peak_private_mb", json_num(Some(peak_private / 1048576.0)))
        .put(
            "threads",
            facts.as_ref().map(|f| f.threads).or(args.threads).unwrap_or(budget.workers).to_string(),
        )
        .put("ram", args.ram.unwrap_or(budget.ram).to_string());
    println!("{}", o.line());
    Summary { total: median(&total), open: median(&open), decode: median(&decode), failed: error.is_some() }
}

/// `--dump OUT.raw`: the frame as raw RGB and `OUT.json` beside it (and the
/// ICC profile as `OUT.icc`, when there is one), for `engine_compare.py`.
fn dump(out: &Path, frame: Option<Frame>, facts: Option<&Facts>, error: Option<&Error>) -> std::io::Result<()> {
    let side = out.with_extension("json");
    let icc_path = out.with_extension("icc");
    let _ = std::fs::remove_file(&icc_path);
    let _ = std::fs::remove_file(out);
    let mut o = Obj::new();
    if let (Some(frame), Some(f)) = (frame, facts) {
        std::fs::write(out, frame.into_vec())?;
        if let Some(icc) = &f.icc {
            std::fs::write(&icc_path, icc)?;
        }
        o.put("width", f.width.to_string())
            .put("height", f.height.to_string())
            .put("how", json_str(&f.how))
            .put("warning", json_opt_str(f.warning.as_deref()))
            .put("icc", f.icc.as_ref().map_or("null".into(), |i| i.len().to_string()))
            .put("ppi", f.ppi.filter(|p| p.is_finite()).map_or("null".into(), |p| format!("{p:?}")))
            .put("bits", f.bits.to_string())
            .put("grey", f.grey.to_string())
            .put("turn", f.turn.to_string())
            .put("error", "null".into());
    } else {
        o.put("error", json_opt_str(error.map(|e| e.to_string()).as_deref()))
            .put("error_kind", json_opt_str(error.map(|e| e.kind.python_name())));
    }
    std::fs::write(side, o.line() + "\n")
}

/// `--webp-stages`: one JSON line for a lossy WebP (false: it is not one).
fn webp_stages(path: &Path, args: &Args) -> bool {
    use dfv_engine::small::webp;
    use std::sync::atomic::AtomicI32;
    let label = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let fail = |why: String| {
        let mut o = Obj::new();
        o.put("label", json_str(&label)).put("error", json_str(&why));
        println!("{}", o.line());
        false
    };
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) => return fail(e.to_string()),
    };
    let Some(d) = webp::demux(&data) else { return fail("not a WebP libwebp opens".into()) };
    if d.first.lossless || d.animated {
        return fail("not a lossy still".into());
    }
    let vp8 = &data[d.first.data.clone()];
    let (w, h) = (d.first.width as usize, d.first.height as usize);
    let workers = args.threads.unwrap_or_else(dfv_engine::worker_count);
    let runs = args.runs.unwrap_or(10);
    let (mut one, mut two, mut both) = (Vec::new(), Vec::new(), Vec::new());
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
    for i in 0..args.warmup + runs {
        let t = Instant::now();
        if let Err(e) = webp::stage_one_alone(vp8) {
            return fail(e.to_string());
        }
        let t1 = ms(t);
        let mut parsed = match webp::parse_all(vp8) {
            Ok(p) => p,
            Err(e) => return fail(e.to_string()),
        };
        let mut out = vec![1u8; w * h * 3];
        let t = Instant::now();
        webp::stage_two_alone(&mut parsed, &mut out);
        let t2 = ms(t);
        drop(parsed);
        drop(out);
        let mut out = vec![0u8; w * h * 3];
        let t = Instant::now();
        if let Err(e) = webp::decode_vp8(vp8, &mut out, None, &AtomicI32::new(0), workers, &|_| {}) {
            return fail(e.to_string());
        }
        let t3 = ms(t);
        if i >= args.warmup {
            one.push(t1);
            two.push(t2);
            both.push(t3);
        }
    }
    let min = |v: &[f64]| v.iter().cloned().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x))));
    let mut o = Obj::new();
    o.put("label", json_str(&label))
        .put("mode", json_str("webp-stages"))
        .put("width", w.to_string())
        .put("height", h.to_string())
        .put("runs", runs.to_string())
        .put("stage_one_ms", json_num(median(&one)))
        .put("stage_one_min_ms", json_num(min(&one)))
        .put("stage_two_one_thread_ms", json_num(median(&two)))
        .put("stage_two_one_thread_min_ms", json_num(min(&two)))
        .put("decode_ms", json_num(median(&both)))
        .put("decode_min_ms", json_num(min(&both)))
        .put("threads", workers.to_string());
    println!("{}", o.line());
    true
}

/// `--raw-stages`: one JSON line for a RAW (false: an error).
fn raw_stages(path: &Path, args: &Args) -> bool {
    let label = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let workers = args.threads.unwrap_or_else(dfv_engine::worker_count);
    let runs = args.runs.unwrap_or(10);
    let mut o = Obj::new();
    o.put("label", json_str(&label));
    let mut times: Vec<(&'static str, Vec<f64>)> = Vec::new();
    for i in 0..args.warmup + runs {
        let read = std::fs::read(path).map_err(|e| e.to_string());
        match read.and_then(|data| dfv_engine::raw::stages(&data, workers).map_err(|e| e.to_string())) {
            Ok(_) if i < args.warmup => {}
            Ok(stages) => {
                for (name, ms) in stages {
                    match times.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, all)) => all.push(ms),
                        None => times.push((name, vec![ms])),
                    }
                }
            }
            Err(why) => {
                println!("{}", o.put("error", json_str(&why)).line());
                return false;
            }
        }
    }
    o.put("mode", json_str("raw-stages")).put("runs", runs.to_string());
    for (name, all) in &times {
        o.put(name, json_num(median(all)));
    }
    println!("{}", o.put("threads", workers.to_string()).line());
    true
}

/// `--jpeg-stages`: one JSON line for a baseline JPEG (false: an error).
fn jpeg_stage_times(path: &Path, args: &Args) -> bool {
    let mut o = Obj::new();
    o.put("label", json_str(&path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())));
    let read = std::fs::read(path).map_err(|e| e.to_string());
    let times = match read.and_then(|data| jpeg_stages::stages(&data, args.warmup, args.runs.unwrap_or(10))) {
        Ok(times) => times,
        Err(why) => {
            println!("{}", o.put("error", json_str(&why)).line());
            return false;
        }
    };
    o.put("mode", json_str("jpeg-stages")).put("threads", "1".into());
    for (name, all) in &times {
        o.put(name, json_num(median(all)));
    }
    println!("{}", o.line());
    true
}

/// `--rich`: one JSON line for a picture read by `rich::read` (false: an error).
fn rich_times(path: &Path, args: &Args) -> bool {
    use dfv_engine::{how::How, rich::read::read};
    let now = Budget::now();
    let budget = Budget { ram: args.ram.unwrap_or(now.ram), workers: args.threads.unwrap_or(now.workers) };
    let (mut total, mut cpu) = (Vec::new(), Vec::new());
    let mut o = Obj::new();
    o.put("label", json_str(&path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()))).put("mode", json_str("rich"));
    let mut got = Ok(None);
    for i in 0..args.warmup + args.runs.unwrap_or(10) {
        drop(std::mem::replace(&mut got, Ok(None))); // (the run before's picture first)
        let (t, c) = (Instant::now(), cpu_seconds());
        got = identify(&long_path(path))
            .and_then(|kind| kind.map_or(Ok(None), |kind| read(path, kind, How::default(), false, budget, &std::sync::atomic::AtomicI32::new(0))));
        if i >= args.warmup {
            total.push(ms(t, Instant::now()));
            cpu.push(cpu_seconds() - c);
        }
        if got.is_err() {
            break;
        }
    }
    let (peak_ws, peak_private) = peak_memory();
    if let Ok(Some(p)) = &got {
        o.put("width", p.width.to_string()).put("height", p.height.to_string()).put("alpha", p.alpha.to_string()).put("bits", p.bits().to_string());
    }
    o.put("error", json_opt_str(got.as_ref().err().map(|e| e.to_string()).as_deref()))
        .put("total_ms", json_list(&total))
        .put("median_total_ms", json_num(median(&total)))
        .put("min_total_ms", json_num(min(&total)))
        .put("median_cpu_s", json_num(median(&cpu)))
        .put("peak_ws_mb", json_num(Some(peak_ws as f64 / 1048576.0)))
        .put("peak_private_mb", json_num(Some(peak_private as f64 / 1048576.0)))
        .put("threads", budget.workers.to_string());
    println!("{}", o.line());
    got.is_ok()
}

/// `--frames`: one JSON line for a moving picture (false: it could not be opened as one).
fn frames(path: &Path, args: &Args) -> bool {
    use dfv_engine::anim;
    use std::io::Write as _;
    use std::sync::atomic::AtomicI32;
    let label = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let mut o = Obj::new();
    o.put("label", json_str(&label)).put("mode", json_str("frames"));
    let file = long_path(path);
    let budget = || {
        let mut b = Budget::now();
        b.workers = args.threads.unwrap_or(b.workers);
        b.ram = args.ram.unwrap_or(b.ram);
        b
    };
    let open = || match identify(&file)? {
        Some(kind) => anim::open(&file, kind, budget()),
        None => Ok(None),
    };
    let go = AtomicI32::new(0);
    let mut first = match open() {
        Ok(Some(f)) => f,
        other => {
            println!("{}", o.put("error", json_opt_str(other.err().map(|e| e.to_string()).as_deref())).put("moving", "false".into()).line());
            return false;
        }
    };
    // What they are.
    let mut out = match args.dump.as_ref().map(std::fs::File::create).transpose() {
        Ok(f) => f.map(std::io::BufWriter::new),
        Err(e) => {
            eprintln!("engine_bench: --dump {e}");
            return false;
        }
    };
    let (mut times, mut changed) = (Vec::new(), Vec::new());
    let error = loop {
        match first.next(&go) {
            Ok(Some(s)) => {
                times.push(s.ms.to_string());
                changed.push(format!("[{},{},{},{}]", s.changed.x, s.changed.y, s.changed.w, s.changed.h));
                if let Some(Err(e)) = out.as_mut().map(|f| f.write_all(first.canvas())) {
                    eprintln!("engine_bench: --dump {e}");
                    return false;
                }
            }
            Ok(None) => break None,
            Err(e) => break Some(e.to_string()),
        }
    };
    let info = first.info().clone();
    drop(first);
    // How long they take.
    let (mut opens, mut each, mut mean, mut cpu) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let runs = args.runs.unwrap_or(0);
    for run in 0..if runs == 0 { 0 } else { args.warmup + runs } {
        let t0 = Instant::now();
        let Ok(Some(mut f)) = open() else { return false };
        let opened = ms(t0, Instant::now());
        let (cpu0, start) = (cpu_seconds(), Instant::now());
        let mut took = Vec::new();
        let mut t = start;
        while let Ok(Some(_)) = f.next(&go) {
            let now = Instant::now();
            took.push(ms(t, now));
            t = now;
        }
        if run >= args.warmup && !took.is_empty() {
            opens.push(opened);
            mean.push(ms(start, t) / took.len() as f64);
            cpu.push((cpu_seconds() - cpu0) * 1000.0 / took.len() as f64);
            each.extend(took);
        }
    }
    let (ws, commit) = peak_memory();
    let most = each.iter().copied().max_by(f64::total_cmp);
    o.put("error", json_opt_str(error.as_deref()))
        .put("moving", "true".into())
        .put("width", info.width.to_string())
        .put("height", info.height.to_string())
        .put("frames", info.frames.map_or("null".into(), |n| n.to_string()))
        .put("loops", info.loops.to_string())
        .put("alpha", info.alpha.to_string())
        .put("turn", info.turn.to_string())
        .put("icc", info.icc.map_or("null".into(), |i| i.len().to_string()))
        .put("ms", format!("[{}]", times.join(",")))
        .put("changed", format!("[{}]", changed.join(",")))
        .put("open_ms", json_num(median(&opens)))
        .put("frame_mean_ms", json_num(median(&mean)))
        .put("frame_median_ms", json_num(median(&each)))
        .put("frame_most_ms", json_num(most))
        .put("frame_cpu_ms", json_num(median(&cpu)))
        .put("peak_ws", ws.to_string())
        .put("peak_commit", commit.to_string());
    println!("{}", o.line());
    true
}

fn main() -> ExitCode {
    // Before the first thread (a file that shrinks while it is read).
    let _ = dfv_engine::sys::guard();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() || argv.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return if argv.is_empty() { ExitCode::from(2) } else { ExitCode::SUCCESS };
    }
    let args = match parse(&argv) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("engine_bench: {e}; see --help");
            return ExitCode::from(2);
        }
    };
    set_damage_check(args.check);
    if args.webp_stages || args.raw_stages || args.jpeg_stages || args.rich || args.frames {
        let one = if args.rich {
            rich_times
        } else if args.frames {
            frames
        } else if args.raw_stages {
            raw_stages
        } else if args.jpeg_stages {
            jpeg_stage_times
        } else {
            webp_stages
        };
        let mut ok = true;
        for path in &args.files {
            ok &= one(path, &args);
        }
        return if ok { ExitCode::SUCCESS } else { ExitCode::from(1) };
    }
    for path in &args.files {
        let label = args
            .label
            .clone()
            .unwrap_or_else(|| path.file_name().map_or_else(|| path.to_string_lossy().into(), |n| n.to_string_lossy().into()));
        bench_file(path, &label, &args);
    }
    if let Some(dir) = &args.folder {
        let files = match folder_jpegs(dir) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("engine_bench: --folder {e}");
                return ExitCode::from(2);
            }
        };
        let mut sums = Vec::new();
        for path in &files {
            let label = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into());
            sums.push(bench_file(path, &label, &args));
        }
        let pick = |f: fn(&Summary) -> Option<f64>| sums.iter().filter_map(f).collect::<Vec<f64>>();
        let name = dir.file_name().map_or_else(|| dir.to_string_lossy().into(), |n| n.to_string_lossy().into_owned());
        let mut o = Obj::new();
        o.put("label", json_str(&format!("folder:{name}")))
            .put("folder", json_str(&dir.to_string_lossy()))
            .put("files", files.len().to_string())
            .put("failed", sums.iter().filter(|s| s.failed).count().to_string())
            .put("check", args.check.to_string())
            .put("median_total_ms", json_num(median(&pick(|s| s.total))))
            .put("median_open_ms", json_num(median(&pick(|s| s.open))))
            .put("median_decode_ms", json_num(median(&pick(|s| s.decode))))
            .put("sum_median_total_ms", json_num(Some(pick(|s| s.total).iter().sum())));
        println!("{}", o.line());
    }
    ExitCode::SUCCESS
}
