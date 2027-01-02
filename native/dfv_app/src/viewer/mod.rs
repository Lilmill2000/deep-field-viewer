//! The viewer window (Phase 3 of docs/SPEED_PLAN.md; docs/PHASE3_DESIGN.md).
//!
//! P3-1: the window and the first frame, in the start-up order of §3.1:
//! DPI awareness, the decode thread, window.ini, the class, the window
//! (hidden, titled), DWM attributes, show, then the message loop. Before the
//! first frame `WM_PAINT` fills the toolbar strip, the canvas and the status
//! strip (at their final heights); the first frame is made when the whole
//! picture is in, or at 30 ms from `main_entered` with the bands in by then
//! (§3.3). After the first picture paint, a short thread waits for the next
//! composition (`DwmFlush`) and asks for one repaint (the spike's lost-paint
//! fix, §3.4).
//!
//! P3-2: with `DFV_TEST=1`, the test pipe (`testctl.rs`, §15.1) starts after
//! the first frame, message boxes are recorded instead of shown, and
//! `DFV_TEST_SIZE=WxH` gives a normal window of that client size at the work
//! area's top-left + 40 px. The empty viewer's canvas is its first frame.
//!
//! P3-3: the view (§6.1, §6.2 without Ctrl+O and drop): fit, zoom at a
//! point (wheel, double-click, the toolbar's keys), drag and arrow-key pans,
//! the clamp; the zoom levels built band by band after the first frame
//! (`bands.rs`, §5.2) and drawn from by `level_for`; a pan moves the back
//! buffer and resamples only the strips it uncovers (§4.3).
//!
//! P3-4: the toolbar and the status bar (`chrome.rs`, §6.5-6.7) drawn with
//! GDI text (`text.rs`, §8) into the back buffer once the first frame is up:
//! the warning, the message, the loading bar, the pixel and zoom labels, the
//! empty canvas's text; the toolbar's buttons (hover, press, the view's
//! four actions); tooltips made on the first hover (lazy comctl32). Every
//! string is `words.rs` (Appendix A).
//!
//! P3-5: opening and paging (§6.3, §6.4, §6.2's Ctrl+O and drop). Every
//! picture, the one named at start too, is opened by the opener thread
//! (`opener.rs`: only the newest asked for, each once the loads it replaces
//! have stopped, budgeted with the memory of the picture it replaces);
//! PgUp / PgDn, the toolbar's arrows and the arrows over the canvas
//! (`arrows.rs`, drawn in software over the canvas at paint time) step
//! through the folder (`folder.rs`, `neighbour` and `READ_EXTS`); Ctrl+O and
//! the toolbar's Open… show `IFileOpenDialog` and a drop opens the first
//! file (`input.rs`, lazy ole32 and shell32); a file that won't open leaves
//! the picture on screen with the `Can't open` box, a load that fails says
//! `Couldn't read` in the line and a box.
//!
//! P3-6: screen colour (`colour.rs`, §11: the resampled view converted to
//! sRGB row by row, the read-out's `in the file:`, the status note) and the
//! preview cache (`previews.rs` + `sha1.rs`, §6.9: read while a file is
//! opened, shown as the waiting preview (§6.6) and under rows not loaded
//! yet; written after the load; pruned). `DFV_TEST_DPI=n` (test mode): the
//! layout and fonts at `n` dpi.
//!
//! P3-7: full screen and the slide-down bar (`fullscreen.rs`, §6.8: F11,
//! the toolbar's `Full screen`, Esc and the bar's exit button; the watch of
//! the top edge every 80 ms; the 140 ms slide); the Remote Desktop rules
//! (`remote.rs`, §12a: no fades or slides, a pan moved on screen with
//! `ScrollDC` and only its strips presented, progressive repaints at most
//! every 33 ms; looked at again on display, DPI and activation changes;
//! `DFV_TEST_REMOTE=1`); `WM_DPICHANGED` (§10.3: the suggested rectangle, or
//! the monitor again in full screen; the layout, font and bar at the new DPI;
//! refit when fitted). The pipe's `foreground` and `dpi_changed`.
//!
//! P3-10: the next-picture cache (`cache.rs`, §9): after the first frame and
//! the load's end the neighbours are prefetched below normal priority on a
//! quarter of the workers (2 pictures, a tenth of the free memory at most),
//! each with its fitted view made ahead; a PgDn / PgUp / arrow to one is
//! shown in the key's own handler (`show_hit`: one copy, the window's
//! update), its texts after its paint (`Msg::Hit`). Anything else opened
//! drops the cache. `DFV_NO_PREFETCH=1` / `prefetch=off`. The pipe's `cache`
//! and `prefetch`. P4-11 (PHASE4_DESIGN §7): on a weak PC nothing until a
//! page key (`page_key`), then only the next picture in its direction; no
//! picture above 100 MP; the worker in background mode.
//!
//! P4-5 (PHASE4_DESIGN §3.5, §3.7): the first frame of the picture named at
//! start is drawn by a `dfv-first` thread while the show runs (`first.rs`)
//! and presented as soon as the show returns or the frame is ready; the
//! window is shown without activation and activated once its first frame
//! is up (variants by `DFV_SHOW` / `DFV_LOST_PAINT`, chosen by measurement).
//! Test mode: the screen at the composition after the first paint is
//! compared with that paint (the pipe's `first_on_screen`).
//!
//! P6-V1 (PHASE6_DESIGN §4.1): the window is behind `os::Win` and its messages
//! are `os::Msg`. What the window hears comes in through `app_events`, how the
//! viewer starts and ends is `app_start`; `win32.rs` has only what Windows is
//! asked in between. No Windows call or type in the `app_*.rs` files and here
//! (the test below looks).
//!
//! P6-V2: `input`, `startup` and `win32` are Windows' whole. Every other file has what it needs of Windows in blocks marked
//! `cfg(windows)`, with its counterpart beside them (the test looks for that
//! too).
//!
//! P6-L5: `folder`, `cache`, `steps`, `trace`, `remote` and `testctl` too, and
//! so the viewer compiles for Linux and macOS. There the window never waits for a disk;
//! the test pipe is a socket. P6-L1: and there the window is winit's (`os/winit.rs`).

mod app_access;
mod app_bars;
mod app_events;
mod app_input;
mod app_open;
mod app_start;
mod app_test;
mod app_tools;
mod app_view;
mod arrows;
#[cfg(any(test, unix))]
mod asked;
mod bands;
mod cache;
mod chrome;
mod drawn;
mod first;
mod colour;
pub mod folder;
mod fullscreen;
#[cfg(windows)]
mod input;
mod lazy;
#[cfg(test)]
mod lost_tests;
#[cfg(test)]
mod memory_tests;
mod opener;
#[cfg(test)]
mod opening_times;
mod os;
mod placement;
mod taskbar;
mod previews;
#[cfg(test)]
mod raw_tests;
mod remote;
#[cfg(test)]
mod smooth_tests;
mod region;
mod render;
mod sha1;
#[cfg(windows)]
mod startup;
mod steps;
mod testctl;
#[cfg(unix)]
pub use testctl::gone as test_socket_gone;
mod text;
mod tools;
mod trace;
mod ui;
mod view;
#[cfg(windows)]
mod win32;
mod words;

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use dfv_engine::{Frame, Store};

use bands::Levels;
use opener::Trigger;
use os::Win;
use render::{BackBuffer, Layout, Rect};
use trace::{Clock, Tracer};
use view::View;

#[cfg(unix)]
pub use os::run;
#[cfg(windows)]
pub use win32::run;

/// Previews read and not taken yet: (token, preview).
static PREVIEWS_IN: std::sync::Mutex<Vec<(u64, Arc<previews::Preview>)>> = std::sync::Mutex::new(Vec::new());
/// Counts for the test pipe: previews read, written, and found there already (touched).
static PREVIEW_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PREVIEW_WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PREVIEW_TOUCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Loads whose preview was not written: they took less than `preview_min_ms` (P4-6).
static PREVIEW_SKIPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The shortest load (ms, from the open to loaded) whose preview is written
/// (P4-6, PHASE4_DESIGN 4.4, decision 3): 250, or `DFV_PREVIEW_MIN_MS` (the
/// native tests set 0 so that their small pictures exercise the writer).
fn preview_min_ms() -> f64 {
    static MS: OnceLock<f64> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("DFV_PREVIEW_MIN_MS").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(250.0)
    })
}
/// The preview writer's buffer now and at its largest (bytes; the pipe's `memory`, P4-1).
static PREVIEW_MEM_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PREVIEW_MEM_PEAK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The 30 ms rule (§3.3), one-shot.
const FIRST_TIMER: usize = 1;
/// While a picture is loading: new bands are drawn every 10 ms
/// (Python's tick while loading, deep_field_viewer.py:2068).
const BANDS_TIMER: usize = 2;
const FIRST_MS: f64 = 30.0;
const BANDS_MS: u32 = 10;

/// The loading bar's busy chunk moves every 30 ms (§6.5).
const BUSY_TIMER: usize = 3;
const BUSY_MS: u32 = 30;

/// The arrows: their rest (1.5 s after the last move) and their fade's steps.
const REST_TIMER: usize = 4;
const FADE_TIMER: usize = 5;
const FADE_MS: u32 = 15;

/// Full screen (§6.8): the watch of the top edge and the bar's slide.
const WATCH_TIMER: usize = 6;
const SLIDE_TIMER: usize = 7;
/// Remote Desktop (§12a): rows held back by the 33 ms rule are presented then.
const CAP_TIMER: usize = 8;
/// P4-5's variants: a window shown without activation is activated by then
/// at the latest; a cloaked one uncloaked (whatever its first frame does).
const ACTIVATE_TIMER: usize = 9;
const ACTIVATE_MS: u32 = 200;
const UNCLOAK_TIMER: usize = 10;
const UNCLOAK_MS: u32 = 500;
/// The tool that is due first (P6-V3, `Tool::due`); it runs only while one is.
const TOOL_TIMER: usize = 11;

// ------------------------------------------------------------------ opening

/// The load of the picture on screen has ended (its time).
#[derive(Clone, Copy)]
struct Loaded {
    decode_done: f64,
    decode_ms: f64,
}

/// One picture asked for (`open_path`): when, how, and for the trace.
#[derive(Clone)]
struct Request {
    token: u64,
    trigger: Trigger,
    /// The path as the trace gives it (as typed for the command line's).
    file: String,
    /// When it was asked for (Unix s; for the command line's, main_entered).
    at: f64,
}

/// The trace line of the picture (or failure) on screen (§3.6).
struct Shot {
    seq: u32,
    trigger: Trigger,
    file: String,
    key_pressed: Option<f64>,
    decode_started: f64,
    read_ms: f64,
    first_paint: Option<f64>,
    full_paint: Option<f64>,
    /// An open that failed: its words.
    error: Option<String>,
    sent: bool,
    /// Shown from the next-picture cache (§9).
    cache_hit: bool,
}

// ------------------------------------------------------------------ the window

struct Picture {
    store: Arc<Store>,
    frame: Arc<Frame>,
    /// The opener's token it was asked for with, and when its load returned.
    token: u64,
    times: Arc<OnceLock<(f64, f64)>>,
    /// The file as it was just before it was read (`cache::stamp`).
    stamp: Option<cache::Stamp>,
    /// When it was asked for (Unix s): `took` of the Loaded line counts from here.
    asked_at: f64,
    /// Levels 1 and down (§5.2), made after the first frame and built once
    /// wanted (P4-6, `want_levels`); None before, or for a picture without
    /// levels.
    levels: Option<Arc<Levels>>,
    builder: Option<bands::Builder>,
    /// The levels were asked for (they may still be None: no memory).
    levels_tried: bool,
    /// The view and canvas of the picture's first drawing: a drawing of
    /// another that needs a level wants the levels (P4-6).
    first_look: Option<(View, Rect)>,
    /// How its colours get to the screen (§11); None: as they are.
    colour: Option<Arc<colour::Screen>>,
    /// The cached preview shown under rows not loaded yet (§4.2, §6.9).
    preview: Option<Arc<previews::Preview>>,
    /// Its load was refused memory that has come free since: it is opened once more, and
    /// until then nothing is said of it.
    again: bool,
    /// Its preview has been asked to be written (once per picture).
    preview_asked: bool,
    /// A camera RAW's embedded preview, or its real decode (§12b).
    raw: opener::Raw,
    /// Of a preview: what the file has besides. (The real decode has its preview's.)
    sensor: opener::SensorCell,
    /// That has been asked for.
    look_asked: bool,
    /// The preview stays until something needs the real decode: all is said and
    /// done as for any picture whose load has ended.
    at_rest: bool,
    /// A preview's real decode is needed; and has been asked for.
    real_wanted: bool,
    real_asked: bool,
    /// Its real decode failed: the preview stays, nothing more is coming.
    real_failed: bool,
    /// Rows of it are gone with its file (`look_for_loss`); true: and the file has
    /// been opened anew for it.
    #[cfg(unix)]
    lost: Option<bool>,
}

impl Picture {
    /// Its load ended with rows missing or wrong.
    fn damaged(&self) -> bool {
        let st = self.store.status();
        st.warning().is_some() || st.error().is_some()
    }

    /// A RAW's preview, and the real decode is to take its place as far as is known.
    fn real_comes(&self) -> bool {
        self.raw == opener::Raw::Preview && !self.real_failed && (self.real_wanted || !self.at_rest)
    }
}

/// Start-up times, the same on every trace line.
#[derive(Clone, Copy, Default)]
struct Startup {
    process_created: f64,
    main_entered: f64,
    window_created: f64,
    window_shown: f64,
}

struct App {
    win: Win,
    /// Enlarged pictures are smooth unless the user has chosen otherwise: in the
    /// settings, or for this file alone (`smooth_here`).
    smooth: bool,
    smooth_here: Option<(PathBuf, bool)>,
    clock: Clock,
    startup: Startup,
    fade_off: bool,
    test_mode: bool,
    picture: Option<Picture>,
    open_error: Option<String>,
    opened: Option<(f64, f64)>,
    /// The load of the picture on screen has ended (and how long it took).
    loaded: Option<Loaded>,
    /// While a picture is opened, and whether that takes every CPU (`goes_first`).
    ahead: Option<(bool, tools::save::Ahead)>,
    opener: &'static opener::Opener,
    /// The picture being opened (`pending_path`) and the last asked for
    /// (`paging_from`): paging steps from them (`open_neighbour`).
    pending_path: Option<PathBuf>,
    paging_from: Option<PathBuf>,
    /// The page (from 0) of `paging_from` asked for last (`turn_page`).
    page_asked: u32,
    /// P4-11: the step of the last page key (PgDn / PgUp / arrow) since the
    /// last other open (None: none yet); the weak-PC prefetch rule follows it.
    page_key: Option<i64>,
    /// Page keys whose folder hasn't answered yet (P6-L5).
    looking: folder::Looking,
    /// The newest request, and the one the picture on screen came from.
    request: Option<Request>,
    /// What the line goes back to after a failed open (`loaded_note`).
    loaded_note: String,
    /// Test only (`fail_load`): the current load's error is this instead.
    fail_text: Option<String>,
    /// The trace line being made, and the next line's number.
    shot: Option<Shot>,
    next_seq: u32,
    /// The arrows over the canvas (§6.4), the one under the pointer and the one held down.
    arrows: [arrows::Arrow; 2],
    arrow_hot: Option<usize>,
    arrow_down: Option<usize>,
    rest_timer: bool,
    fade_timer: bool,
    /// The pointer was over the canvas at the last move (for the canvas's leave).
    in_canvas_last: bool,
    /// The last pointer position the window was told of (client px).
    last_pointer: Option<(i32, i32)>,
    /// Test only (`pointer`): where the pointer is said to be; or the real one.
    pointer_override: Option<(i32, i32)>,
    pointer_real: bool,
    /// The open dialog was asked for (shown by the window procedure, outside the handler).
    want_dialog: bool,
    /// Drag and drop is on (after the first frame).
    drop_on: bool,
    view: View,
    buf: Option<BackBuffer>,
    /// A second buffer of the same size, made at the first pan: a pan writes
    /// the moved canvas into it on every worker, then the two swap (§4.3).
    spare: Option<BackBuffer>,
    layout: Layout,
    /// The crop box, the panel and the others (P6-V3, `app_tools`).
    tools: tools::slot::Tools,
    /// Per canvas row: drawn from loaded rows (or outside the picture).
    drawn: Vec<AtomicBool>,
    resets_seen: u64,
    /// The back buffer holds a frame to present (picture or "can't open").
    frame_made: bool,
    /// Every row the load gave has been drawn, and the load has ended.
    complete: bool,
    bands_timer: bool,
    /// The 30 ms of §3.3 are over.
    first_due: bool,
    first_paint_done: Option<f64>,
    full_paint_done: Option<f64>,
    /// The last paint that presented the back buffer.
    last_paint: Option<f64>,
    repaint_asked: bool,
    /// The first frame drawn off this thread while the show ran (P4-5).
    first: Option<Arc<first::First>>,
    /// The first frame was the `dfv-first` thread's (the pipe's `first_by`).
    first_adopted: bool,
    /// Why the window drew the first frame itself (the pipe's `first_miss`).
    first_miss: &'static str,
    /// Show variant b: not activated yet (P4-5).
    activate_pending: bool,
    /// Lost-paint variant b: cloaked until the first frame is presented (P4-5).
    cloaked: bool,
    scale_ms: f64,
    modules: Option<Vec<String>>,
    /// Test mode: the modules loaded when the show began (P4-1).
    modules_before_show: Option<Vec<String>>,
    /// The largest bytes seen held by each owner (the pipe's `memory`, P4-1).
    mem_peak: Vec<(String, u64)>,
    tracer: Option<Tracer>,
    /// `DFV_TEST_SIZE` (test mode only): the client size asked for.
    test_size: Option<(i32, i32)>,
    /// Message boxes to show once the first frame is up (Python's `_take`).
    pending_boxes: Vec<String>,
    /// Test mode: every message box's text and when it was "shown".
    boxes: Vec<(String, f64)>,
    /// Test mode: the pipe thread is running.
    pipe: bool,
    /// The dumps written so far (their names are numbered).
    dumps: u32,
    /// A drag that pans: where the pointer was last, canvas device px
    /// (`Canvas.drag = ("pan", x, y)`).
    drag: Option<(f64, f64)>,
    /// The levels' `cleared` count drawn from.
    levels_cleared: u64,
    /// Canvas draws: whole (zoom, resize, new levels) and moved (pans).
    full_draws: u64,
    shifts: u64,
    /// Rows drawn from level 0 because the level wanted was not built there
    /// (a count, for the test pipe).
    fallback_rows: u64,
    /// Per canvas row: some of it was drawn from level 0 in place of the
    /// level wanted; drawn again once that level is built (`redo_fallback`).
    fallback: Vec<bool>,
    /// Time of the last view change's drawing (resample and move), ms.
    last_render_ms: f64,
    /// Test mode: each pan step's whole time (input to presented) and its
    /// drawing part, ms; at most 10 000 kept.
    pan_log: Vec<(f64, f64)>,
    /// The toolbar and the status bar (P3-4).
    chrome: chrome::Chrome,
    /// Fonts and text may be made: the first frame is up (§3.2, §3.5 step 1).
    text_ready: bool,
    /// The number of `style::wanted` that all of this was drawn for.
    styled: u32,
    /// The pointer's leaving is asked for (`Win::hear_leave`: the hover's end).
    tracking: bool,
    busy_timer: bool,
    /// Where the empty canvas's text was drawn (client px), for the test pipe.
    empty_text: Option<Rect>,
    /// Pixel-label updates (hover over the canvas), a count for the test pipe.
    hovers: u64,
    /// Level 0 read again for a picture held reduced (P4-13, region.rs).
    regions: region::Regions,
    /// The last whole drawing of a picture held reduced came from a region.
    region_drawn: bool,
    /// The steps after the first frame have run (§3.5).
    after_first_done: bool,
    /// Message boxes that came after them, to show outside the handler.
    late_boxes: Vec<String>,
    /// `DFV_TEST_DPI` (test mode only): the DPI the layout and fonts use.
    test_dpi: Option<u32>,
    /// The cached preview of the file being opened, once read
    /// (`pending_preview`), and the one shown in place of the canvas while it
    /// is opened (`Canvas.waiting`, §6.6).
    pending_preview: Option<Arc<previews::Preview>>,
    waiting: Option<Arc<previews::Preview>>,
    /// Per canvas row: drawn from the preview (not from the picture's rows),
    /// or from the load's coarse look when there is no preview.
    preview_rows: Vec<bool>,
    /// Per canvas row: the row whose pixels it holds by nearest-row fill
    /// (PHASE4_DESIGN 8.2, a spread load), or `render::NOT_FILLED`. Empty
    /// when the canvas was cleared (then every row is filled again).
    filled: Vec<u32>,
    /// Canvas rows the last `render` filled (for `draw_new_rows`'s update).
    fill_changed: Vec<usize>,
    /// The picture (its token) whose load's coarse look has been drawn
    /// (PHASE4_DESIGN 6.7; the pipe's `coarse_drawn`).
    coarse_for: Option<u64>,
    /// Test only (`colour`): the screen conversion in place of the picture's
    /// (Some(None): none; Some(Some): that one).
    colour_override: Option<Option<Arc<colour::Screen>>>,
    /// Full screen (P3-7, §6.8): in it or not, the bar, a toggle asked for
    /// (done outside the handler: it resizes the window), and the timers.
    full: bool,
    bar: fullscreen::Bar,
    want_full: bool,
    watch_timer: bool,
    slide_timer: bool,
    /// Test only (`foreground`): "is the foreground window" is true.
    foreground_override: bool,
    /// A message box or the open dialog is up (the bar stays while one is).
    modal: bool,
    /// The Remote Desktop rules (§12a).
    remote: remote::Remote,
    /// Pans moved on screen with ScrollDC (a count, for the test pipe).
    scrolls: u64,
    /// Under Remote Desktop: canvas rows drawn and not presented yet (the
    /// 33 ms rule), the last time rows were presented, and its timer.
    held_rows: Option<(i32, i32)>,
    rows_presented: Option<Instant>,
    cap_timer: bool,
    /// The last progressive step under Remote Desktop (the 33 ms rule).
    last_tick: Option<Instant>,
    /// Test mode: when rows were presented (Unix s), at most 10 000.
    row_presents: Vec<f64>,
    /// The DPI the last change of it gave (`app_events::dpi_changed`, §10.3).
    dpi_seen: Option<u32>,
    dpi_changes: u32,
    /// The taskbar identity step's outcome (§6.10), once done.
    taskbar: Option<taskbar::Outcome>,
    /// The window's big and small icons (loaded from icon.ico), 0 if none.
    icons: [isize; 2],
    /// The next-picture cache (§9; off with DFV_NO_PREFETCH=1 or prefetch=off).
    cache: &'static cache::Cache,
    /// A hit's steps after its paint (`Msg::Hit`): the picture it replaced
    /// (kept as the entry the other way if it may be), the path paged from,
    /// the step, and the hit's token.
    hit_after: Option<(Option<Picture>, Option<PathBuf>, i64, u64)>,
    /// Test only (`modifiers`): Ctrl is said to be down.
    ctrl_override: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Run `f` on the window's state; None when it is busy (a message sent
/// while a handler runs) or gone.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| match a.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    })
}

/// `{name} – Deep Field Viewer` (deep_field_viewer.py:2061), or the app's name.
fn title(path: Option<&std::path::Path>) -> String {
    let name = path.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    words::title(name.as_deref())
}

/// A path's base name (`os.path.basename`).
fn base_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

fn env_is(name: &str, value: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == value)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// The lines of `text` without their comments, and (but for `literals`)
    /// without what stands in strings and characters: a brace there is none.
    fn code(text: &str, literals: bool) -> Vec<String> {
        let c: Vec<char> = text.chars().collect();
        let is = |i: usize, s: &str| s.chars().enumerate().all(|(k, x)| c.get(i + k) == Some(&x));
        let find = |from: usize, s: &str| (from..c.len()).find(|&i| is(i, s)).unwrap_or(c.len());
        let mut out = String::new();
        let mut i = 0;
        while i < c.len() {
            if is(i, "//") {
                i = find(i, "\n");
                continue;
            }
            // The quote that ends what begins here, if it is a literal.
            let end = if c[i] == '"' {
                let before = out.trim_end_matches('#');
                if before.ends_with('r') {
                    // (Raw: with as many `#` after it as before.)
                    find(i + 1, &format!("\"{}", &out[before.len()..]))
                } else {
                    let mut k = i + 1;
                    while k < c.len() && c[k] != '"' {
                        k += 1 + (c[k] == '\\') as usize;
                    }
                    k
                }
            } else if is(i, "'\\") {
                find(i + 3, "'")
            } else if c[i] == '\'' && is(i + 2, "'") {
                i + 2
            } else {
                i
            };
            out.push(c[i]);
            if end > i {
                out.extend(c.iter().take(end).skip(i + 1).filter(|x| literals || **x == '\n'));
                out.extend(c.get(end));
            }
            i = end + 1;
        }
        out.lines().map(String::from).collect()
    }

    /// The viewer's sources: (name within its folder, their `code`).
    fn sources(literals: bool) -> Vec<(String, Vec<String>)> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/viewer");
        let mut files = Vec::new();
        walk(&root, &mut files);
        files
            .iter()
            .map(|p| {
                let text = std::fs::read_to_string(p).unwrap();
                (p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"), code(&text, literals))
            })
            .collect()
    }

    fn found(sources: &[(String, Vec<String>)], files: impl Fn(&str) -> bool, words: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for (name, lines) in sources.iter().filter(|(n, _)| files(n)) {
            for (i, l) in lines.iter().enumerate() {
                out.extend(words.iter().filter(|w| l.contains(w.as_str())).map(|w| format!("{name}:{}: {w}", i + 1)));
            }
        }
        out
    }

    /// P6-V1's marks. (The words are put together here, so that this test
    /// doesn't find itself.)
    #[test]
    fn windows_stays_behind_the_seam() {
        let mut all = sources(true);
        all.retain(|(n, _)| !n.starts_with("os/"));
        assert!(all.len() > 30, "{} files", all.len());
        let w = |parts: &[(&str, &str)]| parts.iter().map(|(a, b)| format!("{a}{b}")).collect::<Vec<_>>();
        // Posting, timers and repainting: outside `os/` nowhere.
        let calls = w(&[("PostMess", "ageW"), ("SetTi", "mer"), ("KillTi", "mer"), ("Invalidate", "Rect"), ("Begin", "Paint")]);
        assert_eq!(found(&all, |_| true, &calls), [""; 0]);
        // Anything of Windows at all: not in the viewer's own state, its
        // handlers and its threads, not by way of another module either.
        let any = w(&[
            ("windows", "::"),
            ("HW", "ND"),
            ("hw", "nd"),
            ("WPA", "RAM"),
            ("VK", "_"),
            ("WM", "_"),
            ("os::w", "in::"),
            ("win3", "2::"),
            ("start", "up::"),
            ("fullscreen::", "Saved"),
            ("taskbar::", "identify"),
            ("Tips::", "create"),
        ]);
        let clean = |n: &str| {
            n.starts_with("app_") || ["bands.rs", "opener.rs", "region.rs", "previews.rs", "first.rs"].contains(&n)
        };
        assert_eq!(all.iter().filter(|(n, _)| clean(n)).count(), 15);
        assert_eq!(found(&all, clean, &any), [""; 0]);
        // (Here only the one line that names `win32::run`.)
        assert_eq!(found(&all, |n| n == "mod.rs", &w(&[("windows", "::"), ("HW", "ND"), ("os::w", "in::")])), [""; 0]);
    }

    /// Which lines only Windows compiles: those of an item, statement or field
    /// behind a `cfg` that asks for Windows.
    fn marked(lines: &[String]) -> Vec<bool> {
        let marks = ["#[cfg(windows)]", "#[cfg(all(windows,", "#[cfg(all(test, windows))]"];
        let mut out = vec![false; lines.len()];
        let mut i = 0;
        while i < lines.len() {
            if !marks.iter().any(|m| lines[i].trim_start().starts_with(m)) {
                i += 1;
                continue;
            }
            // To the end of what follows: the `}` or `;` that ends it, or a field's comma.
            let mut depth = 0;
            loop {
                out[i] = true;
                let code = lines[i].trim();
                i += 1;
                if code.starts_with("#[") {
                    continue;
                }
                let mut ended = false;
                for c in code.chars() {
                    match c {
                        '{' | '(' | '[' => depth += 1,
                        '}' | ')' | ']' => depth -= 1,
                        _ => {}
                    }
                    ended |= depth == 0 && (c == '}' || c == ';');
                }
                if ended || depth < 0 || depth == 0 && code.ends_with(',') || i == lines.len() {
                    break;
                }
            }
        }
        out
    }

    /// The names in a line, each with whether `::` follows.
    fn names(line: &str) -> impl Iterator<Item = (&str, bool)> {
        line.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|n| !n.is_empty()).map(move |n| {
            let end = n.as_ptr() as usize - line.as_ptr() as usize + n.len();
            (n, line[end..].starts_with("::"))
        })
    }

    /// P6-V2's mark: whatever is Windows' stands in a file or a block that only
    /// Windows compiles, so that the rest can compile without it.
    #[test]
    fn what_is_windows_is_marked() {
        let all = sources(false);
        // The files named behind a mark.
        let mut whole = Vec::new();
        for (name, lines) in all.iter().filter(|(n, _)| n.ends_with("mod.rs")) {
            let dir = name.strip_suffix("mod.rs").unwrap();
            for (l, m) in lines.iter().zip(marked(lines)) {
                if let (true, Some(n)) = (m, l.trim().trim_start_matches("pub ").strip_prefix("mod ").and_then(|l| l.strip_suffix(';'))) {
                    whole.push(format!("{dir}{n}.rs"));
                }
            }
        }
        whole.sort();
        assert_eq!(whole, ["input.rs", "os/access_win.rs", "os/reveal.rs", "os/wants.rs", "os/win.rs", "startup.rs", "win32.rs"]);
        // (A file's own folder with it.)
        let within = |n: &str| whole.iter().any(|w| n == w || n.strip_prefix(w.trim_end_matches(".rs")).is_some_and(|n| n.starts_with('/')));
        let mut out = Vec::new();
        for (name, lines) in all.iter().filter(|(n, _)| !within(n)) {
            let only_windows = marked(lines);
            // What the marked `use` lines bring in must not be used outside the marks.
            let mut theirs: Vec<&str> = Vec::new();
            let mut in_use = false;
            for l in lines {
                in_use |= l.trim_start().starts_with(concat!("use win", "dows::")) || l.contains(concat!("std::os::win", "dows"));
                if in_use {
                    theirs.extend(names(l).filter(|(_, path)| !path).map(|(n, _)| n).filter(|n| *n != "use"));
                }
                in_use &= !l.contains(';');
            }
            for (i, l) in lines.iter().enumerate().filter(|(i, _)| !only_windows[*i]) {
                for (n, path) in names(l) {
                    let module = l.contains(concat!("win", "dows as ")) || path && [concat!("win", "dows"), concat!("win", "32"), concat!("start", "up"), concat!("in", "put"), concat!("w", "in")].contains(&n);
                    if module || theirs.contains(&n) {
                        out.push(format!("{name}:{}: {n}", i + 1));
                    }
                }
            }
        }
        assert_eq!(out, [""; 0]);
    }

    #[test]
    fn the_marks_are_read_right() {
        let left = |text: &str| -> Vec<String> {
            let lines = code(text, false);
            lines.iter().zip(marked(&lines)).filter(|(_, m)| !m).map(|(l, _)| l.trim().to_string()).collect()
        };
        let text = "a;\n#[cfg(windows)]\nuse b::{\n    c,\n};\nd;\n#[cfg(windows)]\n#[test]\nfn e(f: G) -> H {\n    { i; }\n}\n\
                    j;\nstruct K {\n    #[cfg(windows)]\n    l: M,\n    n: O,\n}\n#[cfg(not(windows))]\np;";
        assert_eq!(left(text), ["a;", "d;", "j;", "struct K {", "n: O,", "}", "#[cfg(not(windows))]", "p;"]);
        // What stands in a character or a string is no brace and no comment.
        let text = r##"#[cfg(windows)]
            mod a {
                const B: [char; 4] = ['{', '\'', '"', '\\'];
                fn c<'d>(e: &'d str) -> bool { e == "http://{\"" || e == r#"{""# || e == "\\" } // {
            }
            f("//", '/'); // g"##;
        assert_eq!(left(text), [r#"f("", '');"#]);
        assert_eq!(code(text, true)[5].trim(), r#"f("//", '/');"#);
        assert_eq!(names("a::B(c_1)").collect::<Vec<_>>(), [("a", true), ("B", false), ("c_1", false)]);
    }
}
