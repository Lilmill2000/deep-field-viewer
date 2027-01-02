//! AVIF (PHASE5_DESIGN 5.2, P5-11): libaom set as Python's libheif sets it,
//! and the file libheif writes round its frame ([`isobmff::still_av1`]).
//! Byte for byte Python's where the tiles are Python's (`tiles`).
//!
//! libaom has the threads of the pool for its workers ([`WORKERS`]), and what
//! it would do on one thread before they have work is done on all of them
//! (`third_party/shim/aom_shim.c`): the picture goes from RGB straight into
//! libaom's own buffer, in bands, as it is loaded ([`take`]).
//!
//! libaom has no way to be stopped, but it says so at once when there is no
//! memory, on any thread: a cancel makes every request for memory fail
//! ([`may_take`]), of which each 64 x 64 pixels make some.
//!
//! The rich road's 16 bits become 10, the most that every program reads, and
//! opacity a second frame without colours, encoded after the first.

use std::cell::Cell;
use std::ffi::{c_int, c_void, CStr};
use std::fs::File;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, Ordering};
use std::sync::{Mutex, Once};

use crate::clib::aom::*;
use crate::error::Error;
use crate::export::extra::Out;
use crate::export::follow::Source;
use crate::export::formats::{avif_settings, Setting};
use crate::export::geometry::View;
use crate::export::jpeg::{in_order_when, is_cancelled, refusal, Stop};
use crate::export::progress::Told;
use crate::export::webp::{exif, no_memory, Shared, Tags};
use crate::export::{target, Refusal};
use crate::isobmff::{still_av1, StillAv1};
use crate::meta::wrap;
use crate::{jxl, work};

/// libaom's `cq-level` for a quality of 0 to 100 (tune IQ), as Python's libheif
/// has it: libavif's table (src/codec_aom.c), under libavif's licence (BSD, two
/// clauses; third_party/notices/texts/libavif.txt).
const CQ_LEVEL: [u8; 101] = [
    63, 63, 63, 62, 62, 62, 61, 61, 60, 60, 59, 59, 58, 58, 57, 57, 56, 56, 55, 55, 54, 54, 53, 53, 52, 52, 51, 51, 50, 50, 49, 49, 48, 48,
    47, 46, 46, 45, 45, 44, 43, 43, 42, 42, 41, 40, 40, 39, 39, 38, 37, 37, 36, 36, 35, 34, 33, 33, 32, 31, 30, 30, 29, 28, 27, 27, 26, 25,
    24, 24, 23, 22, 21, 21, 20, 19, 18, 18, 17, 16, 15, 15, 14, 13, 12, 12, 11, 10, 9, 9, 8, 7, 6, 6, 5, 4, 3, 3, 2, 1, 0,
];

/// How a picture is encoded (`formats.avif_settings`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub lossless: bool,
    /// libaom's: 0 the best, 63 the worst.
    pub cq_level: c_int,
    /// 0 the slowest.
    pub speed: c_int,
}

impl Settings {
    pub fn new(quality: i64, lossless: bool) -> Settings {
        let (mut q, mut effort) = (0, 0);
        for (name, value) in avif_settings(quality.clamp(1, 100), lossless) {
            match (name, value) {
                ("Q", Setting::Int(v)) => q = v,
                ("effort", Setting::Int(v)) => effort = v,
                _ => {}
            }
        }
        let cq = if lossless { 0 } else { CQ_LEVEL[q.clamp(0, 100) as usize] };
        // (libvips: effort 0 to 9 is libaom's speed 9 to 0.)
        Settings { lossless, cq_level: cq.into(), speed: 9 - effort as c_int }
    }

    /// `new`, or with `own` of libheif's own quality.
    pub fn asked(quality: i64, own: bool, lossless: bool) -> Settings {
        let settings = Settings::new(quality, lossless);
        if own && !lossless { Settings { cq_level: CQ_LEVEL[quality.clamp(1, 100) as usize].into(), ..settings } } else { settings }
    }

    /// For the opacity of a picture that is encoded by these.
    fn of_opacity(self) -> Settings {
        Settings { lossless: true, cq_level: 0, ..self }
    }
}

/// Write `pixels` as an AVIF file to `part` (a long path). Nothing is left of
/// it after a failure or a cancel.
pub fn write(part: &Path, pixels: &View, settings: Settings, tags: Tags, threads: usize, cancel: &AtomicI32) -> Result<(), Refusal> {
    write_from(part, pixels, settings, tags, threads, cancel, &|_| ()).map_err(|stop| refusal(stop, cancel))
}

/// `write` from any source of rows, which are read once each.
pub(super) fn write_from(
    part: &Path,
    pixels: &dyn Source,
    settings: Settings,
    tags: Tags,
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
) -> Result<(), Stop> {
    if is_cancelled(cancel) {
        return Err(Stop::Cancelled);
    }
    let mut file = File::create(part).map_err(Stop::Io)?;
    let written = encode(&mut file, pixels, settings, tags, threads, cancel, told);
    // (The handle is closed before the file is removed.)
    drop(file);
    written.inspect_err(|_| target::remove(part))
}

/// Tiles across and down, as powers of two. libaom's own rule (`auto-tiles`)
/// for 32 threads, however many there are, so that the file doesn't depend on
/// them; but with no tile under 2^17 pixels, where it goes down to 2^14:
/// 32 tiles cost a picture of 1 MP 2.5% in size, and gain it nothing.
fn tiles(w: u32, h: u32) -> (c_int, c_int) {
    let area = u64::from(w) * u64::from(h);
    let log2 = area.div_ceil(1 << 17).min(32).ilog2() as c_int;
    let (more, fewer) = ((log2 + 1) / 2, log2 / 2);
    if w >= h {
        (more, fewer)
    } else {
        (fewer, more)
    }
}

/// What of the colours' time that of the opacity takes.
const OPACITY: f64 = 0.3;

/// `pixels` as an AVIF file into `out`, which is empty.
pub(super) fn encode(
    out: &mut dyn Out,
    pixels: &dyn Source,
    settings: Settings,
    tags: Tags,
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
) -> Result<(), Stop> {
    let (w, h) = (pixels.width(), pixels.height());
    let head = Head { width: w, height: h, settings, bits: if pixels.shape().bits > 8 { 10 } else { 8 }, tags };
    if pixels.shape().channels == 3 {
        return framed(pixels, settings, false, threads, cancel, told, |frame| file(out, frame, None, &head));
    }
    let part = 1.0 / (1.0 + OPACITY);
    let mut colours = Vec::new();
    framed(pixels, settings, false, threads, cancel, &|x| told(part * x), |frame| {
        colours.try_reserve_exact(frame.len()).map_err(|_| no_memory())?;
        colours.extend_from_slice(frame);
        Ok(())
    })?;
    framed(pixels, settings.of_opacity(), true, threads, cancel, &|x| told(part + (1.0 - part) * x), |frame| file(out, &colours, Some(frame), &head))
}

/// The frame of `pixels`, or of their `opacity`, for `then`.
fn framed(
    pixels: &dyn Source,
    settings: Settings,
    opacity: bool,
    threads: usize,
    cancel: &AtomicI32,
    told: Told,
    then: impl FnOnce(&[u8]) -> Result<(), Stop>,
) -> Result<(), Stop> {
    static HOOKS: Once = Once::new();
    // SAFETY: before libaom has any thread of its own: nothing but this uses it.
    HOOKS.call_once(|| unsafe {
        aom_set_worker_interface(&WORKERS);
        dfv_aom_hooks(spread, take, counted, row_done);
        dfv_aom_set_room(Some(may_take));
        dfv_aom_set_keeper(Some(keep));
    });
    // (Without a pool `take` would end in a panic, which can't pass libaom.)
    if !jxl::leaves_room(0) || dfv_core::api::pool_if(0).is_none() {
        return Err(no_memory());
    }
    let (w, h) = (pixels.width(), pixels.height());
    let kind = Kind { opacity, deep: pixels.shape().bits > 8 };
    let job = Job {
        pixels,
        opacity,
        lossless: settings.lossless,
        threads: threads.max(1),
        cancel,
        told,
        rows: Default::default(),
        stop: Mutex::new(None),
        over: AtomicBool::new(false),
        // SAFETY: the shim's own counter.
        short_of: unsafe { dfv_aom_short_of() },
        counts: Default::default(),
        launched: Mutex::new(Vec::with_capacity(MOST_WORKERS)),
        ending: AtomicBool::new(false),
        kept: None.into(),
    };
    let on = On::new(&job);
    let mut encoder = Encoder::default();
    let sent = encoder.open(w, h, settings, kind, job.threads).and_then(|()| encoder.encode(w, h, kind));
    let frame = sent.and_then(|()| encoder.frame());
    let written = match frame {
        _ if is_cancelled(cancel) => Err(Stop::Cancelled),
        Ok(frame) => then(frame),
        Err(why) => Err(job.why(why)),
    };
    let mut kept = Vec::new();
    if kept.try_reserve_exact(KEPT).is_ok() {
        *job.kept.lock().unwrap_or_else(|p| p.into_inner()) = Some(kept);
        job.ending.store(true, Ordering::Relaxed);
    }
    drop(encoder);
    drop(on);
    job.let_go();
    written
}

/// What the file says of the picture.
struct Head<'a> {
    width: u32,
    height: u32,
    bits: u8,
    settings: Settings,
    tags: Tags<'a>,
}

/// The file round the frame, and round that of the `opacity`.
fn file(out: &mut dyn Out, frame: &[u8], opacity: Option<&[u8]>, head: &Head) -> Result<(), Stop> {
    let Head { width, height, bits, settings, tags } = *head;
    let own = exif(width, height, tags.ppi);
    let exif = tags.meta.exif.as_deref().unwrap_or(&own);
    let xmp = tags.meta.xmp.as_deref().unwrap_or_default();
    let head = still_av1(&StillAv1 {
        width,
        height,
        bits,
        frame,
        opacity,
        icc: tags.icc,
        // BT.709's primaries, sRGB's curve; the colours as they are, or JPEG's YUV.
        nclx: [1, 13, if settings.lossless { 0 } else { 6 }],
        exif: wrap::HEIF_EXIF.len() + exif.len(),
        xmp: xmp.len(),
    })
    .map_err(|_| Stop::Words(Error::memory(crate::messages::NO_MEMORY_SAVE)))?
    .ok_or_else(|| Stop::Words(Error::value(TOO_BIG)))?;
    for part in [&head, frame, wrap::HEIF_EXIF, exif, xmp, opacity.unwrap_or_default()] {
        out.write_all(part).map_err(Stop::Io)?;
    }
    Ok(())
}

const TOO_BIG: &str = "This picture is too big for one AVIF file. Save a smaller size, or use TIFF.";

// ---- the encoder ---------------------------------------------------------------------------

/// What a frame has.
#[derive(Clone, Copy)]
struct Kind {
    /// No colours, but how opaque they are.
    opacity: bool,
    /// 10 bits, not 8.
    deep: bool,
}

/// libaom's, let go with it. (On the heap: libaom keeps its address.)
struct Encoder(Box<Codec>);

impl Default for Encoder {
    fn default() -> Encoder {
        // SAFETY: a struct of numbers and pointers.
        Encoder(Box::new(unsafe { std::mem::zeroed() }))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if !self.0.iface.is_null() {
            // SAFETY: opened; nothing uses it any more.
            unsafe { aom_codec_destroy(&mut *self.0) };
        }
    }
}

/// libaom's error code, and what it said.
struct Failed(c_int, String);

impl Encoder {
    fn check(&self, code: c_int) -> Result<(), Failed> {
        if code == 0 {
            return Ok(());
        }
        // SAFETY: texts of libaom's own, or null.
        let said = unsafe {
            let detail = self.0.err_detail;
            let text = if detail.is_null() { aom_codec_err_to_string(code) } else { detail };
            if text.is_null() { String::new() } else { CStr::from_ptr(text).to_string_lossy().into_owned() }
        };
        Err(Failed(code, said))
    }

    /// Set to the values that libheif gives it for a still picture (read in its
    /// encoder_aom.cc: notices.toml says what is taken from where).
    fn open(&mut self, w: u32, h: u32, settings: Settings, kind: Kind, threads: usize) -> Result<(), Failed> {
        let Settings { lossless, cq_level, speed } = settings;
        // SAFETY: the calls in the order aom_encoder.h gives; every setting
        // used takes one int.
        unsafe {
            let iface = aom_codec_av1_cx();
            let mut cfg: EncoderConfig = std::mem::zeroed();
            self.check(aom_codec_enc_config_default(iface, &mut cfg, USAGE_ALL_INTRA))?;
            (cfg.g_w, cfg.g_h, cfg.g_limit, cfg.g_lag_in_frames) = (w, h, 1, 0);
            (cfg.kf_mode, cfg.kf_max_dist) = (0, 0);
            // Profile 1: 4:4:4; without colours it is 0.
            let bits = if kind.deep { 10 } else { 8 };
            (cfg.g_profile, cfg.g_bit_depth, cfg.g_input_bit_depth) = (!kind.opacity as u32, bits, bits);
            cfg.monochrome = kind.opacity as u32;
            (cfg.rc_end_usage, cfg.rc_min_quantizer, cfg.rc_max_quantizer) = (RC_Q, 0, if lossless { 0 } else { 63 });
            cfg.g_timebase = [1, 25];
            // At least 2: one worker alone writes other bytes than several.
            cfg.g_threads = threads.clamp(2, MOST_WORKERS) as u32;
            let code = aom_codec_enc_init_ver(&mut *self.0, iface, &cfg, if kind.deep { USE_HIGH_BIT_DEPTH } else { 0 }, ENCODER_ABI);
            self.check(code)?;
            let (across, down) = tiles(w, h);
            // (The opacity has no colours to speak of: 2 says nothing of them.)
            let [primaries, matrix, transfer, place] = match (kind.opacity, lossless) {
                (true, _) => [2, 2, 2, 0],
                (_, lossless) => [1, if lossless { 0 } else { 6 }, 13, 2],
            };
            let sets = [
                (SET_CPUUSED, speed),
                (SET_CQ_LEVEL, cq_level),
                (SET_ROW_MT, 1),
                (SET_TILE_COLUMNS, across),
                (SET_TILE_ROWS, down),
                (SET_COLOR_RANGE, 1),
                (SET_CHROMA_SAMPLE_POSITION, place),
                (SET_COLOR_PRIMARIES, primaries),
                (SET_MATRIX_COEFFICIENTS, matrix),
                (SET_TRANSFER_CHARACTERISTICS, transfer),
                (SET_TUNING, if lossless { TUNE_SSIM } else { TUNE_IQ }),
                (SET_LOSSLESS, lossless as c_int),
                (SET_SKIP_POSTPROC_FILTERING, 1),
                // (It would compare blocks with what libaom is built without: build_deps.py.)
                (SET_ENABLE_INTRABC, 0),
                // (There is nothing to look at: `take`.)
                (SET_VALIDATE_HBD_INPUT, 0),
            ];
            for (id, value) in sets {
                let code = aom_codec_control(&mut *self.0, id, value);
                self.check(code)?;
            }
        }
        Ok(())
    }

    /// The picture of the encode under way (`take`).
    fn encode(&mut self, w: u32, h: u32, kind: Kind) -> Result<(), Failed> {
        // libaom looks at the planes' addresses, not at what is there.
        let nothing = [0u64; 8];
        let bytes = 1 + kind.deep as c_int;
        // SAFETY: a struct of numbers and pointers; of its planes only
        // `dfv_aom_take` would read, which asks `take` instead.
        unsafe {
            let mut img: Image = std::mem::zeroed();
            (img.fmt, img.range, img.csp, img.bit_depth, img.bps) = (FMT_I444, 1, 2, 8, 24 * bytes);
            (img.w, img.h, img.d_w, img.d_h) = (w, h, w, h);
            (img.planes, img.stride) = ([nothing.as_ptr().cast_mut().cast(); 3], [w as c_int * bytes; 3]);
            if kind.opacity {
                (img.fmt, img.csp, img.bps, img.monochrome) = (FMT_I420, 0, 12 * bytes, 1);
                (img.x_chroma_shift, img.y_chroma_shift) = (1, 1);
            }
            if kind.deep {
                (img.fmt, img.bit_depth) = (img.fmt | HIGH_BIT_DEPTH, 10);
            }
            let code = aom_codec_encode(&mut *self.0, &img, 0, 1, 0);
            self.check(code)
        }
    }

    /// The frame that `encode` made: libaom's own memory.
    fn frame(&mut self) -> Result<&[u8], Failed> {
        let mut at = null();
        // SAFETY: a packet is good until the next call, and `self` is borrowed.
        unsafe {
            while let Some(p) = aom_codec_get_cx_data(&mut *self.0, &mut at).as_ref() {
                if p.kind == PACKET_FRAME && !p.frame.buf.is_null() {
                    return Ok(std::slice::from_raw_parts(p.frame.buf as *const u8, p.frame.sz));
                }
            }
        }
        Err(Failed(ERROR, "no frame came out of the encoder".into()))
    }
}

// ---- what libaom calls ---------------------------------------------------------------------

/// The encode under way, as libaom's calls need it.
struct Job<'a> {
    pixels: &'a dyn Source,
    /// Theirs is encoded, not their colours.
    opacity: bool,
    lossless: bool,
    threads: usize,
    cancel: &'a AtomicI32,
    told: Told<'a>,
    /// Rows of the tiles that are encoded, and that are written (`row_done`).
    rows: [AtomicU32; 2],
    /// Why there is no picture after all.
    stop: Mutex<Option<Stop>>,
    /// Set with `stop`: nothing more is worth doing.
    over: AtomicBool,
    /// How often libaom was given no memory before.
    short_of: u32,
    /// `dfv_aom_count`'s.
    counts: [AtomicI64; 3],
    /// Workers waiting for `run`.
    launched: Mutex<Vec<*mut Worker>>,
    /// Set for the end: memory that libaom lets go of is `kept`.
    ending: AtomicBool,
    kept: Mutex<Option<Vec<*mut c_void>>>,
}

/// More than libaom's pieces of a megabyte at the end (some 40).
const KEPT: usize = 256;
// SAFETY: but for the workers, which only the thread that called libaom looks
// at, all of it may be shared.
unsafe impl Sync for Job<'_> {}

impl Job<'_> {
    fn why(&self, Failed(code, said): Failed) -> Stop {
        if let Some(stop) = self.stop.lock().unwrap_or_else(|p| p.into_inner()).take() {
            return stop;
        }
        // (Where it is given none, libaom doesn't always say why it failed. An
        // encode beside this one may have had none: hardly anything else ends one.)
        // SAFETY: the shim's own counter.
        if code == ERROR_MEMORY || unsafe { dfv_aom_short_of() } != self.short_of {
            return no_memory();
        }
        Stop::Words(Error::internal(format!("unable to call heifsave\n  heifsave: {said}")))
    }

    /// Give all memory back to the system, which takes a tenth of a photo's
    /// time on one thread.
    fn let_go(&self) {
        let kept = self.kept.lock().unwrap_or_else(|p| p.into_inner()).take().unwrap_or_default();
        let pieces = Shared(kept.as_ptr().cast_mut());
        // SAFETY: each once, from libaom, which has forgotten them.
        // (More than a few get in each other's way.)
        work::spread(kept.len(), self.threads.min(8), |i| unsafe { dfv_aom_let_go(*pieces.at(i)) });
    }
}

thread_local! {
    /// The encode this thread works for, null for none.
    static JOB: Cell<*const Job<'static>> = const { Cell::new(null()) };
}

fn job<'a>() -> Option<&'a Job<'a>> {
    // SAFETY: set by an `On`, which goes before the job does.
    unsafe { (JOB.get() as *const Job<'a>).as_ref() }
}

/// While it is there, this thread works for a job.
struct On(*const Job<'static>);

impl On {
    fn new(job: &Job) -> On {
        On(JOB.replace(job as *const Job as *const Job<'static>))
    }
}

impl Drop for On {
    fn drop(&mut self) {
        JOB.set(self.0);
    }
}

/// Whether libaom may take `size` more bytes (`third_party/shim/mem.h`).
extern "C" fn may_take(size: usize) -> bool {
    let job = job();
    if job.is_some_and(|j| j.over.load(Ordering::Relaxed) || is_cancelled(j.cancel)) {
        return false;
    }
    size < 4096 || jxl::has_room(size)
}

/// Whether what libaom lets go of is let go of later (`Job::let_go`).
extern "C" fn keep(p: *mut c_void) -> bool {
    let Some(job) = job() else { return false };
    if !job.ending.load(Ordering::Relaxed) {
        return false;
    }
    match &mut *job.kept.lock().unwrap_or_else(|p| p.into_inner()) {
        Some(kept) if kept.len() < kept.capacity() => {
            kept.push(p);
            true
        }
        _ => false,
    }
}

/// More than libaom ever starts (its MAX_NUM_THREADS).
const MOST_WORKERS: usize = 64;

/// libaom's workers on the pool. It launches all but one of them, and then
/// executes the last on its own thread: only then do they all start. (Each
/// takes one row or tile after the other until there are none, so that any
/// number of them may run at a time, or none until others are done.)
static WORKERS: WorkerInterface =
    WorkerInterface { init: worker_init, reset: worker_reset, sync: worker_sync, launch: worker_launch, execute: worker_run, end: worker_end };

unsafe extern "C" fn worker_init(w: *mut Worker) {
    // SAFETY: libaom's own worker, as in all of these.
    unsafe { w.write(Worker { own: null_mut(), status: 0, name: null(), hook: None, data: [null_mut(); 2], error: 0 }) }
}

unsafe extern "C" fn worker_reset(w: *mut Worker) -> c_int {
    // SAFETY: as above.
    unsafe { ((*w).status, (*w).error) = (1, 0) };
    1
}

unsafe extern "C" fn worker_launch(w: *mut Worker) {
    match job() {
        Some(job) => job.launched.lock().unwrap_or_else(|p| p.into_inner()).push(w),
        // SAFETY: as above.
        None => unsafe { run(w) },
    }
}

unsafe extern "C" fn worker_run(w: *mut Worker) {
    // SAFETY: `w` comes from libaom, as those it launched.
    unsafe { run_all(w) }
}

unsafe extern "C" fn worker_sync(w: *mut Worker) -> c_int {
    // SAFETY: as above.
    unsafe {
        run_all(null_mut());
        ((*w).error == 0) as c_int
    }
}

unsafe extern "C" fn worker_end(w: *mut Worker) {
    // SAFETY: as above.
    unsafe { (*w).status = 0 }
}

/// # Safety
/// A worker of libaom's, not running.
unsafe fn run(w: *mut Worker) {
    // SAFETY: the caller's; libaom gives the hook the data it takes.
    unsafe {
        if let Some(hook) = (*w).hook {
            if hook((*w).data[0], (*w).data[1]) == 0 {
                (*w).error = 1;
            }
        }
    }
}

/// `own`, if there is one, and all workers launched before it.
///
/// # Safety
/// As `run`.
unsafe fn run_all(own: *mut Worker) {
    let Some(job) = job() else {
        if !own.is_null() {
            // SAFETY: the caller's.
            unsafe { run(own) }
        }
        return;
    };
    let mut all = [null_mut(); MOST_WORKERS + 1];
    let mut n = 0;
    let launched = &mut *job.launched.lock().unwrap_or_else(|p| p.into_inner());
    for w in (!own.is_null()).then_some(own).into_iter().chain(launched.drain(..).rev()).take(all.len()) {
        all[n] = w;
        n += 1;
    }
    let all = Shared(all.as_mut_ptr());
    let edges = n > 0 && between(job);
    work::spread(n, job.threads, |i| {
        let _on = On::new(job);
        // SAFETY: every worker once, by one thread.
        unsafe { run(*all.at(i)) }
    });
    if edges && between(job) {
        (job.told)(STAGES[2]);
    }
}

/// `f(arg, i)` for `i` in `0..n`.
unsafe extern "C" fn spread(f: unsafe extern "C" fn(*mut c_void, c_int), arg: *mut c_void, n: c_int) {
    if let Some(job) = job().filter(|j| between(j)) {
        (job.told)(STAGES[3]);
    }
    let arg = Shared(arg as *mut u8);
    let go = |i: usize| {
        // SAFETY: the shim's own function and what it takes; `i` differ.
        unsafe { f(arg.at(0).cast(), i as c_int) }
    };
    work::spread(n.max(0) as usize, job().map_or(1, |j| j.threads), go);
}

unsafe extern "C" fn counted(out: *mut i64) -> c_int {
    let Some(job) = job() else { return 0 };
    for (i, n) in job.counts.iter().enumerate() {
        // SAFETY: room for three.
        unsafe { out.add(i).write(n.load(Ordering::Relaxed)) }
    }
    1
}

/// How far the picture is when libaom has it, when every tile is encoded, when
/// what is left of the blocks' edges is looked at (with loss), and before and
/// after its bits are written: of an 18 MP photo's time, on 8 threads and on one,
/// but that no step is over a twentieth.
const STAGES: [f64; 5] = [0.02, 0.84, 0.87, 0.91, 0.98];

/// A row of a tile is encoded, or `written`; of `of`.
extern "C" fn row_done(written: c_int, of: c_int) {
    if let Some(job) = job() {
        let done = job.rows[(written != 0) as usize].fetch_add(1, Ordering::Relaxed) + 1;
        let (from, to) = match (written != 0, job.lossless) {
            (false, _) => (STAGES[0], STAGES[1]),
            (true, true) => (STAGES[1], STAGES[4]),
            (true, false) => (STAGES[3], STAGES[4]),
        };
        (job.told)(from + (to - from) * done as f64 / of.max(1) as f64);
    }
}

/// Whether the tiles are encoded, and nothing is written yet.
fn between(job: &Job) -> bool {
    job.rows[0].load(Ordering::Relaxed) > 0 && job.rows[1].load(Ordering::Relaxed) == 0
}

/// Rows a task takes: whole rows of the 16 x 16 blocks that are counted.
const ROWS: usize = 64;

/// The picture into libaom's planes, as `aom_shim.c`'s `take_fn` says.
unsafe extern "C" fn take(planes: *const *mut u8, strides: *const c_int, w: c_int, h: c_int, border: c_int, bytes: c_int) -> c_int {
    let Some(job) = job() else { return -1 };
    // SAFETY: three of each, and what they say.
    unsafe {
        match (bytes, job.pixels.shape().bits) {
            (1, 8) => take_as::<u8>(job, planes, strides, w, h, border),
            (2, 16) => take_as::<u16>(job, planes.cast(), strides, w, h, border),
            _ => -1,
        }
    }
}

/// `take` for planes of `T`.
///
/// # Safety
/// As `take`'s.
unsafe fn take_as<T: Level>(job: &Job, planes: *const *mut T, strides: *const c_int, w: c_int, h: c_int, border: c_int) -> c_int {
    let (w, h, border) = (w as usize, h as usize, border as usize);
    let (pixels, size) = (job.pixels, job.pixels.shape().size());
    if (w, h) != (pixels.width() as usize, pixels.height() as usize) {
        return -1;
    }
    // SAFETY: three of each.
    let planes = [0, 1, 2].map(|p| unsafe { (Shared(*planes.add(p)), *strides.add(p) as usize) });
    let rows = |k: usize| (k * ROWS, ((k + 1) * ROWS).min(h));
    pixels.pass(&mut (0..h.div_ceil(ROWS)).map(|k| (rows(k).0 as u32, rows(k).1 as u32)));
    let put = |k: usize| {
        let (y0, y1) = rows(k);
        pixels.need(y0 as u32, y1 as u32)?;
        let rows = pixels.rows(y0 as u32, y1 as u32);
        for y in y0..y1 {
            let from = &rows[(y - y0) * pixels.stride()..][..size * w];
            // SAFETY: row `y` of each plane with the border on its two sides,
            // which no other task has.
            let row = |(p, stride): (Shared<T>, usize)| unsafe { std::slice::from_raw_parts_mut(p.at(y * stride).sub(border), w + 2 * border) };
            let ends = |p: &mut [T]| {
                let (first, last) = (p[border], p[border + w - 1]);
                p[..border].fill(first);
                p[border + w..].fill(last);
            };
            let a = row(planes[0]);
            if job.opacity {
                a[border..][..w].iter_mut().zip(from.chunks_exact(size)).for_each(|(to, p)| *to = T::read(p, 3).level());
                ends(a);
                continue;
            }
            let (b, c) = (row(planes[1]), row(planes[2]));
            if size == T::PIXEL {
                split(job.lossless, from, &mut a[border..][..w], &mut b[border..][..w], &mut c[border..][..w]);
            } else {
                // Some at a time without their opacity.
                const SOME: usize = 256;
                let mut rgb = [0u8; 6 * SOME];
                for (at, px) in from.chunks(SOME * size).enumerate().map(|(k, px)| (border + k * SOME, px)) {
                    let n = px.len() / size;
                    rgb.chunks_exact_mut(T::PIXEL).zip(px.chunks_exact(size)).for_each(|(to, p)| to.copy_from_slice(&p[..T::PIXEL]));
                    split(job.lossless, &rgb, &mut a[at..][..n], &mut b[at..][..n], &mut c[at..][..n]);
                }
            }
            [a, b, c].into_iter().for_each(ends);
        }
        pixels.read(y0 as u32, y1 as u32);
        let mut n = [0i64; 3];
        for row in y0 / 16..y1 / 16 {
            let (luma, stride) = planes[0];
            // SAFETY: 16 rows of the luma, written above.
            unsafe { T::count(luma.at(row * 16 * stride), stride, w, row, job.lossless, &mut n) }
        }
        for (all, n) in job.counts.iter().zip(n) {
            all.fetch_add(n, Ordering::Relaxed);
        }
        Ok(())
    };
    let ready = |k: usize| pixels.ready(rows(k).0 as u32, rows(k).1 as u32);
    let done = in_order_when(h.div_ceil(ROWS), job.threads * 2, job.threads, job.cancel, &ready, &|| pixels.wait(), put, |k, ()| {
        (job.told)(STAGES[0] * ((k + 1) * ROWS).min(h) as f64 / h as f64);
        Ok(())
    });
    match done {
        Ok(()) => 1,
        Err(stop) => {
            *job.stop.lock().unwrap_or_else(|p| p.into_inner()) = Some(stop);
            job.over.store(true, Ordering::Relaxed);
            0
        }
    }
}

// ---- RGB to planes -------------------------------------------------------------------------

/// A sample of a plane: `u8`, or `u16` for 10 bits, which are made of 16.
trait Level: Copy + Default + Send + Sync {
    const MOST: i32;
    /// The bytes of red, green and blue.
    const PIXEL: usize = 3 * size_of::<Self>();
    /// The sample `c` of a pixel, as it lies there.
    fn read(p: &[u8], c: usize) -> Self;
    /// The level of such a sample, exact and rounded, and back from the nearest.
    fn wide(self) -> f32;
    fn level(self) -> Self;
    fn of(v: i32) -> Self;
    /// `dfv_aom_count` of 16 rows.
    ///
    /// # Safety
    /// They are there, `width` samples each.
    unsafe fn count(y: *const Self, stride: usize, width: usize, row: usize, lossless: bool, n: &mut [i64; 3]);
}

impl Level for u8 {
    const MOST: i32 = 255;
    #[inline(always)]
    fn read(p: &[u8], c: usize) -> u8 {
        p[c]
    }
    #[inline(always)]
    fn wide(self) -> f32 {
        self.into()
    }
    #[inline(always)]
    fn level(self) -> u8 {
        self
    }
    #[inline(always)]
    fn of(v: i32) -> u8 {
        v as u8
    }
    unsafe fn count(y: *const u8, stride: usize, width: usize, row: usize, lossless: bool, n: &mut [i64; 3]) {
        // SAFETY: the caller's.
        unsafe { dfv_aom_count(y, stride as isize, width as c_int, row as c_int, lossless as c_int, n.as_mut_ptr()) }
    }
}

impl Level for u16 {
    const MOST: i32 = 1023;
    #[inline(always)]
    fn read(p: &[u8], c: usize) -> u16 {
        u16::from_ne_bytes([p[2 * c], p[2 * c + 1]])
    }
    #[inline(always)]
    fn wide(self) -> f32 {
        self as f32 * (1023.0 / 65535.0)
    }
    #[inline(always)]
    fn level(self) -> u16 {
        ((self as u32 * 1023 + 32767) / 65535) as u16
    }
    #[inline(always)]
    fn of(v: i32) -> u16 {
        v as u16
    }
    /// (Of their upper 8 bits: whether it is a photo doesn't hang on the others.)
    unsafe fn count(y: *const u16, stride: usize, width: usize, row: usize, lossless: bool, n: &mut [i64; 3]) {
        let mut upper = [0u8; 16 * 256];
        for x in (0..width / 16 * 16).step_by(256) {
            let w = (width / 16 * 16 - x).min(256);
            for (r, to) in upper.chunks_exact_mut(256).enumerate() {
                // SAFETY: the caller's.
                let from = unsafe { std::slice::from_raw_parts(y.add(r * stride + x), w) };
                to.iter_mut().zip(from).for_each(|(to, v)| *to = (v >> 2) as u8);
            }
            // SAFETY: 16 rows of 256. (Which is an even number of blocks: every other one is counted.)
            unsafe { dfv_aom_count(upper.as_ptr(), 256, w as c_int, row as c_int, lossless as c_int, n.as_mut_ptr()) }
        }
    }
}

/// One row of RGB as Y, U and V, by libheif's formula; or, for no loss, as
/// green, blue and red.
fn split<T: Level>(lossless: bool, px: &[u8], y: &mut [T], u: &mut [T], v: &mut [T]) {
    #[cfg(target_arch = "x86_64")]
    if dfv_core::api::cpu_level() >= 3 {
        // SAFETY: the CPU has AVX2.
        return unsafe { split_avx2(lossless, px, y, u, v) };
    }
    split_plain(lossless, px, y, u, v);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn split_avx2<T: Level>(lossless: bool, px: &[u8], y: &mut [T], u: &mut [T], v: &mut [T]) {
    split_plain(lossless, px, y, u, v);
}

/// What each of R, G and B gives to Y, U and V: BT.601's, computed as libheif
/// does it. (Green's 0.58699995 is not the 0.587 of the books: with that one
/// of 2,000 colours would have a Y off by one.)
const TO_YUV: [[f32; 3]; 3] = {
    let (r, b) = (0.299f32, 0.114f32);
    let g = 1.0 - r - b;
    [[r, g, b], [-r / (1.0 - b) / 2.0, -g / (1.0 - b) / 2.0, 0.5], [0.5, -g / (1.0 - r) / 2.0, -b / (1.0 - r) / 2.0]]
};

/// (Written so that the compiler does many pixels at a time.)
#[inline(always)]
fn split_plain<T: Level>(lossless: bool, px: &[u8], y: &mut [T], u: &mut [T], v: &mut [T]) {
    const N: usize = 32;
    let middle = (T::MOST / 2 + 1) as f32;
    let w = y.len();
    let mut x = 0;
    while x < w {
        let n = N.min(w - x);
        let from = &px[T::PIXEL * x..][..T::PIXEL * n];
        let mut c = [[T::default(); N]; 3];
        for (i, px) in from.chunks_exact(T::PIXEL).enumerate().take(N) {
            (c[0][i], c[1][i], c[2][i]) = (T::read(px, 0), T::read(px, 1), T::read(px, 2));
        }
        let mut to = [[T::default(); N]; 3];
        if lossless {
            to = [c[1], c[2], c[0]].map(|c| c.map(T::level));
        } else {
            let mut wide = [[0f32; N]; 3];
            for (wide, c) in wide.iter_mut().zip(&c) {
                for i in 0..N {
                    wide[i] = c[i].wide();
                }
            }
            let [r, g, b] = wide;
            let round = |v: f32| (v + 0.5) as i32;
            let [y, u, v] = TO_YUV;
            for i in 0..N {
                let (r, g, b) = (r[i], g[i], b[i]);
                // (None of the three can leave 0 to 255.5; 255.5 is 256.)
                to[0][i] = T::of(round(r * y[0] + g * y[1] + b * y[2]).min(T::MOST));
                to[1][i] = T::of(round(r * u[0] + g * u[1] + b * u[2] + middle).min(T::MOST));
                to[2][i] = T::of(round(r * v[0] + g * v[1] + b * v[2] + middle).min(T::MOST));
            }
        }
        y[x..x + n].copy_from_slice(&to[0][..n]);
        u[x..x + n].copy_from_slice(&to[1][..n]);
        v[x..x + n].copy_from_slice(&to[2][..n]);
        x += n;
    }
}
