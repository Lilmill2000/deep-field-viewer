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
//! update), its texts after its paint (`WM_APP_HIT`). Anything else opened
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

mod arrows;
mod bands;
mod cache;
mod chrome;
mod first;
mod colour;
mod folder;
mod fullscreen;
mod handoff;
mod input;
mod lazy;
mod opener;
mod placement;
mod taskbar;
mod previews;
mod remote;
mod region;
mod render;
mod section;
mod sha1;
mod startup;
mod steps;
mod testctl;
mod text;
mod trace;
mod view;
mod words;

use std::cell::RefCell;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use dfv_engine::{plain_words, Doing, Error, Frame, Store};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, EndPaint, ExcludeClipRect, FillRect, GdiFlush, InvalidateRect, RestoreDC, SaveDC,
    ScreenToClient, UpdateWindow, HBRUSH, PAINTSTRUCT,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F11,
    VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowPlacement, WINDOWPLACEMENT, GetWindowTextW, IsZoomed, KillTimer, MessageBoxW, PostMessageW,
    PostQuitMessage, SetCursor, SetTimer, SetWindowPos, SetWindowTextW, TranslateMessage, HTCLIENT, MB_ICONERROR, MB_OK,
    MINMAXINFO, MSG, SIZE_MINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN,
    WM_NOTIFY, WM_RBUTTONUP, WM_SETCURSOR, WM_SIZE, WM_TIMER, WM_DROPFILES, GetCursorPos, GetForegroundWindow,
    WM_ACTIVATEAPP, WM_DISPLAYCHANGE,
};

use bands::Levels;
use opener::Trigger;
use render::{colorref, BackBuffer, Layout, Rect, CANVAS, WINDOW};
use trace::{Clock, Record, Tracer};
use view::{level_for, Geom, View, ZOOM_STEP};

/// The decode thread has opened the file (header known) or failed to.
const WM_APP_OPENED: u32 = WM_APP + 1;
/// The load has ended.
const WM_APP_LOADED: u32 = WM_APP + 2;
/// One composition after the first picture paint (§3.4).
const WM_APP_REPAINT: u32 = WM_APP + 3;
/// Posted by the first picture paint: the steps of §3.5 (P3-2 on).
const WM_APP_AFTER_FIRST: u32 = WM_APP + 4;
/// The level builder has built more bands, or thrown them away (§5.2).
const WM_APP_BANDS: u32 = WM_APP + 5;
/// A cached preview has been read (§6.9).
const WM_APP_PREVIEW: u32 = WM_APP + 6;
/// After a next-picture cache hit's paint: its texts, and the cache's next steps (§9).
const WM_APP_HIT: u32 = WM_APP + 7;
/// A child started for the tools or the fallback is ready, or has exited
/// (wParam `seq << 2 | kind`, lParam its exit code; §13, §14).
const WM_APP_HANDOFF: u32 = WM_APP + 8;
/// The first frame drawn by the `dfv-first` thread is ready, or the thread
/// gave up (P4-5, first.rs).
const WM_APP_FIRST: u32 = WM_APP + 9;
/// Show variant b (P4-5): the first frame is up, activate the window now.
const WM_APP_ACTIVATE: u32 = WM_APP + 10;
/// A region of level 0 of a picture held reduced has been read (P4-13, region.rs).
const WM_APP_REGION: u32 = WM_APP + 11;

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

/// `DFV_TEST_SIZE` asked for a window that may be larger than the screen.
static TEST_SIZE_ANY: AtomicBool = AtomicBool::new(false);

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

use words::APP_NAME;

// ------------------------------------------------------------------ opening

/// The load of the picture on screen has ended (its time).
#[derive(Clone, Copy)]
struct Loaded {
    decode_done: f64,
    decode_ms: f64,
}

fn post(hwnd: isize, msg: u32) {
    // SAFETY: posting to a window handle; a stale one is refused by Windows.
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0));
    }
}

fn the_opener() -> &'static opener::Opener {
    opener::get(WM_APP_OPENED, WM_APP_LOADED)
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
    /// The named section handed to the Python tools (P4-6: made at a
    /// hand-off, `handoff_section`; let go when the tools are done).
    section: Option<Arc<section::Section>>,
    /// How its colours get to the screen (§11); None: as they are.
    colour: Option<Arc<colour::Screen>>,
    /// The cached preview shown under rows not loaded yet (§4.2, §6.9).
    preview: Option<Arc<previews::Preview>>,
    /// Its preview has been asked to be written (once per picture).
    preview_asked: bool,
    /// A camera RAW's embedded preview, or its real decode (§12b).
    raw: opener::Raw,
    /// A preview's real decode has been asked for.
    real_asked: bool,
    /// Its real decode failed: the preview stays, nothing more is coming.
    real_failed: bool,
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
    hwnd: HWND,
    clock: Clock,
    startup: Startup,
    fade_off: bool,
    test_mode: bool,
    window_brush: HBRUSH,
    canvas_brush: HBRUSH,
    picture: Option<Picture>,
    open_error: Option<String>,
    opened: Option<(f64, f64)>,
    /// The load of the picture on screen has ended (and how long it took).
    loaded: Option<Loaded>,
    opener: &'static opener::Opener,
    /// The picture being opened (`pending_path`) and the last asked for
    /// (`paging_from`): paging steps from them (`open_neighbour`).
    pending_path: Option<PathBuf>,
    paging_from: Option<PathBuf>,
    /// P4-11: the step of the last page key (PgDn / PgUp / arrow) since the
    /// last other open (None: none yet); the weak-PC prefetch rule follows it.
    page_key: Option<i64>,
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
    closed_hand: Option<windows::Win32::UI::WindowsAndMessaging::HCURSOR>,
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
    /// `TrackMouseEvent(TME_LEAVE)` is asked for (the hover's end).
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
    /// Full screen (P3-7, §6.8): what it came from (None: not in full screen),
    /// the bar, a toggle asked for (done outside the handler: it resizes the
    /// window), and the timers.
    full: Option<fullscreen::Saved>,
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
    /// The DPI the last `WM_DPICHANGED` gave (§10.3).
    dpi_seen: Option<u32>,
    dpi_changes: u32,
    /// The taskbar identity step's outcome (§6.10), once done.
    taskbar: Option<taskbar::Outcome>,
    /// The window's big and small icons (loaded from icon.ico), 0 if none.
    icons: [isize; 2],
    /// C or Ctrl+S pressed while a RAW preview is shown: done once the RAW
    /// data is in (§12b), and how many were done so (for the test pipe).
    raw_wait: Option<words::Act>,
    raw_waits_done: u32,
    /// The next-picture cache (§9; off with DFV_NO_PREFETCH=1 or prefetch=off).
    cache: &'static cache::Cache,
    /// A hit's steps after its paint (`WM_APP_HIT`): the picture it replaced
    /// (kept as the entry the other way if it may be), the path paged from,
    /// the step, and the hit's token.
    hit_after: Option<(Option<Picture>, Option<PathBuf>, i64, u64)>,
    /// The hand-off to the Python tools or the fallback (§13, §14): the
    /// child running, the last one's number, a tool waiting for the
    /// picture's load (and levels), the window's move asked for (done by
    /// `after`), and counts for the test pipe.
    handoff: Option<handoff::Child>,
    handoff_seq: u64,
    tool_wait: Option<words::Act>,
    want_move: Option<handoff::Move>,
    handoffs_started: u32,
    handoffs_returned: u32,
    last_child_exit: Option<u32>,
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

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `{name} – Deep Field Viewer` (deep_field_viewer.py:2061), or the app's name.
fn title(path: Option<&std::path::Path>) -> Vec<u16> {
    let name = path.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
    wide(&words::title(name.as_deref()))
}

/// A path's base name (`os.path.basename`).
fn base_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

fn env_is(name: &str, value: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v == value)
}

/// The base names of every module loaded in this process now, lower case.
fn loaded_modules() -> Vec<String> {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::ProcessStatus::{K32EnumProcessModules, K32GetModuleBaseNameW};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut mods = vec![HMODULE::default(); 1024];
    let mut needed = 0u32;
    // SAFETY: a buffer of HMODULEs of the size given; the pseudo-handle.
    let ok = unsafe {
        K32EnumProcessModules(GetCurrentProcess(), mods.as_mut_ptr(), (mods.len() * std::mem::size_of::<HMODULE>()) as u32, &mut needed)
    };
    if !ok.as_bool() {
        return Vec::new();
    }
    let n = (needed as usize / std::mem::size_of::<HMODULE>()).min(mods.len());
    let mut names: Vec<String> = mods[..n]
        .iter()
        .filter_map(|&m| {
            let mut buf = [0u16; 260];
            // SAFETY: a module of this process and a buffer to write into.
            let len = unsafe { K32GetModuleBaseNameW(GetCurrentProcess(), Some(m), &mut buf) } as usize;
            (len > 0).then(|| String::from_utf16_lossy(&buf[..len]).to_lowercase())
        })
        .collect();
    names.sort();
    names
}

impl App {
    fn dpi(&self) -> u32 {
        if let Some(d) = self.test_dpi {
            return d;
        }
        if let Some(d) = self.dpi_seen {
            // WM_DPICHANGED's new DPI (the window's, from then on).
            return d;
        }
        // SAFETY: our own window.
        let d = unsafe { GetDpiForWindow(self.hwnd) };
        if d == 0 {
            96
        } else {
            d
        }
    }

    fn invalidate(&self, r: Option<RECT>) {
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), r.as_ref().map(|r| r as *const RECT), false);
        }
    }

    /// A back buffer for the client area as it is now, with the strips and
    /// the canvas in their colours, and no canvas row drawn.
    /// The strips and the canvas for a `w` x `h` client area now: full
    /// screen has no strips (§6.8).
    fn layout_for(&self, w: i32, h: i32) -> Layout {
        if self.full.is_some() {
            Layout::full(w, h)
        } else {
            Layout::new(w, h, self.dpi())
        }
    }

    fn new_buffer(&mut self) -> bool {
        let (w, h) = render::client_size(self.hwnd);
        self.layout = self.layout_for(w, h);
        self.buf = BackBuffer::new(w, h);
        self.spare = None;
        let Some(buf) = self.buf.as_mut() else { return false };
        buf.fill(self.layout.toolbar, WINDOW);
        buf.fill(self.layout.status, WINDOW);
        buf.fill(self.layout.canvas, CANVAS);
        self.drawn = (0..self.layout.canvas.h.max(0)).map(|_| AtomicBool::new(false)).collect();
        self.fallback = vec![false; self.drawn.len()];
        self.preview_rows = vec![false; self.drawn.len()];
        self.filled.clear();
        if let Some(g) = self.geom() {
            // `Canvas.resizeEvent`: refit when fitted (the first frame is), else clamp.
            self.view.resized(&g);
        }
        self.empty_text = None;
        self.draw_empty_canvas();
        self.refresh_chrome(true);
        self.fit_bar();
        true
    }

    // -------------------------------------------------------------- the strips (P3-4)

    /// The empty canvas's text (`Canvas.paintEvent` 594-598), once text may
    /// be drawn: no picture (none named, or it could not be opened).
    fn draw_empty_canvas(&mut self) {
        if !self.text_ready || self.picture.is_some() || !self.frame_made {
            return;
        }
        let c = self.layout.canvas;
        let dpi = self.dpi();
        if !self.chrome.ensure_font(dpi) {
            return;
        }
        let (Some(buf), Some(font)) = (self.buf.as_ref(), self.chrome.font.as_ref()) else { return };
        if let Some(mut p) = text::Painter::new(buf, font) {
            p.text(c, words::EMPTY_CANVAS, chrome::EMPTY_TEXT, text::Align::Centre);
        }
        let (w, h) = (font.width(words::EMPTY_CANVAS).min(c.w), font.height().min(c.h));
        self.empty_text = Some(Rect { x: c.x + (c.w - w) / 2, y: c.y + (c.h - h) / 2, w, h });
    }

    /// The warning (`show_warning` 1707-1716), the zoom label
    /// (`update_zoom_label` 1799-1800) and the loading bar's value (`tick`
    /// 2079) from the picture as it is now; then lay out and draw the strips
    /// that changed and invalidate them. `force`: both strips drawn anew.
    fn refresh_chrome(&mut self, force: bool) {
        let t = &mut self.chrome.texts;
        match &self.picture {
            Some(p) => {
                let st = p.store.status();
                // A RAW preview's chip takes the warning's slot (§12b).
                t.chip = p.raw == opener::Raw::Preview;
                t.warn = if t.chip {
                    words::RAW_CHIP.to_string()
                } else {
                    st.warning().map_or_else(String::new, |w| words::warning(&base_name(&p.store.header().path), &w))
                };
                t.zoom = words::zoom_label(Some(self.view.zoom));
                if t.bar.visible && !t.bar.busy {
                    t.bar.value = (st.progress() * 100.0).clamp(0.0, 100.0) as u32;
                }
            }
            None => {
                t.chip = false;
                t.warn.clear();
                t.zoom.clear();
            }
        }
        // Under Remote Desktop the busy bar stands still (§12a): no timer.
        t.bar.still = self.remote.on;
        let busy = t.bar.visible && t.bar.busy && !self.remote.on;
        if busy != self.busy_timer {
            self.busy_timer = busy;
            // SAFETY: our own window.
            unsafe {
                if busy {
                    SetTimer(Some(self.hwnd), BUSY_TIMER, BUSY_MS, None);
                } else {
                    let _ = KillTimer(Some(self.hwnd), BUSY_TIMER);
                }
            }
        }
        if !self.text_ready || !self.frame_made {
            return;
        }
        let dpi = self.dpi();
        if !self.chrome.ensure_font(dpi) {
            return;
        }
        // SAFETY: our own window.
        self.chrome.maximised = unsafe { IsZoomed(self.hwnd) }.as_bool();
        self.chrome.hidden = self.full.is_some();
        let (tb, sb) = (self.layout.toolbar, self.layout.status);
        let Some(buf) = self.buf.as_mut() else { return };
        let changed = self.chrome.update(buf, tb, sb, force);
        let r = |r: Rect| RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h };
        if changed.toolbar {
            self.invalidate(Some(r(tb)));
        }
        if changed.status {
            self.invalidate(Some(r(sb)));
        }
    }

    /// The message (`say`).
    fn say(&mut self, text: String) {
        self.chrome.texts.msg = text;
    }

    /// `on_hover` (1802-1821): the pixel label for client (x, y).
    fn hover(&mut self, x: i32, y: i32) {
        let c = self.layout.canvas;
        let text = match &self.picture {
            Some(p) => {
                let h = p.store.header();
                let (ix, iy) = self.view.to_image((x - c.x) as f64, (y - c.y) as f64, c.w as f64, c.h as f64);
                if (0.0..h.width as f64).contains(&ix) && (0.0..h.height as f64).contains(&iy) {
                    let (xi, yi) = (ix as u32, iy as u32);
                    let rgb = if h.top > 0 {
                        // Held reduced (P4-13): level 0's pixel where a region
                        // of it is read, else none (as Python, whose `full` is None).
                        self.regions.have.as_ref().filter(|_| self.regions.token() == p.token).and_then(|r| r.pixel(xi, yi))
                    } else {
                        p.frame.ready_rows(p.store.status(), yi, yi + 1).map(|row| {
                            let i = xi as usize * 3;
                            [row[i], row[i + 1], row[i + 2]]
                        })
                    };
                    // With screen conversion: the colour as it is on the
                    // screen (and in a save to sRGB), then the file's own.
                    let shown = match (rgb, self.screen()) {
                        (Some(c), Some(s)) => Some(s.pixel(c)),
                        _ => None,
                    };
                    words::pixel_label(Some((xi as u64, yi as u64)), rgb, shown)
                } else {
                    String::new()
                }
            }
            None => String::new(),
        };
        self.hovers += 1;
        self.chrome.texts.pixel = text;
    }

    /// The pointer moved to client (x, y) with no drag: the toolbar's hover,
    /// the tooltips (made now, the first time), the pixel label.
    fn on_pointer(&mut self, x: i32, y: i32, buttons: bool) {
        self.last_pointer = Some((x, y));
        // In test mode the pointer is the test's (posted moves): Windows would
        // end the hover at once, the real pointer being elsewhere, so the
        // test posts WM_MOUSELEAVE itself.
        if !self.tracking && !self.test_mode {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: a filled-in TRACKMOUSEEVENT for our own window.
            self.tracking = unsafe { TrackMouseEvent(&mut tme) }.is_ok();
        }
        if self.text_ready && self.chrome.tips.is_none() && self.chrome.has_tip_at(x, y) {
            self.chrome.tips = chrome::Tips::create(self.hwnd, &self.chrome);
        }
        self.chrome.texts.hot = self.chrome.button_at(x, y);
        let bar_hot = self.bar.at(x, y);
        if bar_hot != self.bar.hot {
            self.bar.hot = bar_hot;
            self.redraw_bar();
        }
        if self.text_ready && self.chrome.tips.is_none() && bar_hot.is_some() {
            self.chrome.tips = chrome::Tips::create(self.hwnd, &self.chrome);
        }
        // The bar is over the canvas: the canvas gets no moves under it.
        let in_canvas = self.in_canvas(x, y) && self.bar.rect().is_none_or(|r| !arrows::inside(r, x, y));
        // The canvas's `mouseMoveEvent` with no button down shows the
        // arrows; its `leaveEvent` hides them unless the pointer is on one.
        if in_canvas && !buttons {
            self.show_arrows();
        }
        let hot = self.arrow_at(x, y);
        if hot != self.arrow_hot {
            self.arrow_hot = hot;
            self.invalidate_arrows();
        }
        if !in_canvas && self.in_canvas_last && hot.is_none() {
            self.hide_arrows();
        }
        self.in_canvas_last = in_canvas;
        // Over an arrow the canvas gets no moves (the arrow is a widget of its own).
        if in_canvas && hot.is_none() {
            self.hover(x, y);
        }
        self.refresh_chrome(false);
    }

    /// The pointer left the window.
    fn on_leave(&mut self) {
        self.tracking = false;
        self.chrome.texts.hot = None;
        if self.bar.hot.take().is_some() {
            self.redraw_bar();
        }
        if self.arrow_hot.take().is_some() {
            self.invalidate_arrows();
        }
        if self.in_canvas_last {
            self.in_canvas_last = false;
            self.hide_arrows();
        }
        self.refresh_chrome(false);
    }

    /// A left press on a shown arrow: held down until the release. True
    /// when the mouse should be captured.
    fn on_arrow_press(&mut self, x: i32, y: i32) -> bool {
        let Some(i) = self.arrow_at(x, y) else { return false };
        self.arrow_down = Some(i);
        self.invalidate_arrows();
        true
    }

    /// The release of a held arrow: a click when over it still (pages -1 / +1).
    fn on_arrow_release(&mut self, x: i32, y: i32) -> Option<bool> {
        let i = self.arrow_down.take()?;
        self.invalidate_arrows();
        if self.arrow_at(x, y) == Some(i) {
            let step = self.arrows[i].step as i64;
            self.open_neighbour(step, Trigger::Arrow);
        }
        Some(true)
    }

    /// A press on a toolbar button: held down until the release. True when
    /// the mouse should be captured.
    fn on_button_press(&mut self, x: i32, y: i32) -> bool {
        let Some(i) = self.chrome.button_at(x, y) else { return false };
        self.chrome.texts.down = Some(i);
        self.refresh_chrome(false);
        true
    }

    /// The release of a held toolbar button: its action when over it still.
    /// Gives whether a button was held, and whether to update now.
    fn on_button_release(&mut self, x: i32, y: i32) -> Option<bool> {
        let i = self.chrome.texts.down.take()?;
        let over = self.chrome.button_at(x, y) == Some(i);
        let mut now = false;
        if over {
            now = words::TOOLBAR[i].act.is_some_and(|a| self.act(a));
        }
        self.refresh_chrome(false);
        Some(now)
    }

    /// A toolbar action (1393-1408), from the toolbar or the full-screen
    /// bar. True when the window should be updated now. Save as and Crop /
    /// export hand the picture to the Python tools (§13, `handoff.rs`).
    fn act(&mut self, act: words::Act) -> bool {
        match act {
            words::Act::Fit => self.change_view(|v, g| *v = View::fitted(g)),
            words::Act::OneToOne => self.change_view(|v, g| v.set_zoom(1.0, None, g)),
            words::Act::ZoomOut => self.change_view(|v, g| v.set_zoom(v.zoom / ZOOM_STEP, None, g)),
            words::Act::ZoomIn => self.change_view(|v, g| v.set_zoom(v.zoom * ZOOM_STEP, None, g)),
            words::Act::Open => {
                self.want_dialog = true;
                false
            }
            words::Act::Previous => {
                self.open_neighbour(-1, Trigger::Arrow);
                true
            }
            words::Act::Next => {
                self.open_neighbour(1, Trigger::Arrow);
                true
            }
            words::Act::FullScreen => {
                self.want_full = true;
                false
            }
            words::Act::SaveAs | words::Act::Crop => {
                // Exports and the crop tool use the real decode only (§12b).
                if self.picture.as_ref().is_some_and(|p| p.raw == opener::Raw::Preview) {
                    self.raw_wait = Some(act);
                    self.say(if act == words::Act::Crop { words::CROP_WAITS_FOR_RAW } else { words::SAVE_AS_WAITS_FOR_RAW }.into());
                    self.refresh_chrome(false);
                    return true;
                }
                self.request_tool(act)
            }
        }
    }

    /// A press on an entry of the full-screen bar: held down until the
    /// release. True when the mouse should be captured.
    fn on_bar_press(&mut self, x: i32, y: i32) -> bool {
        let Some(i) = self.bar.at(x, y) else {
            // On the bar but not on an entry: nothing (not a pan of the canvas under it).
            return self.bar.rect().is_some_and(|r| arrows::inside(r, x, y));
        };
        self.bar.down = Some(i);
        self.redraw_bar();
        true
    }

    /// The release of a held bar entry: its action when over it still (the
    /// exit button leaves full screen).
    fn on_bar_release(&mut self, x: i32, y: i32) -> Option<bool> {
        let i = self.bar.down.take()?;
        self.redraw_bar();
        if self.bar.at(x, y) != Some(i) {
            return Some(false);
        }
        Some(match fullscreen::entry_act(i) {
            Some(a) => self.act(a),
            None if i == fullscreen::EXIT => {
                self.want_full = true;
                false
            }
            None => false,
        })
    }

    /// The picture and canvas sizes for the view maths; None without a picture.
    fn geom(&self) -> Option<Geom> {
        let h = self.picture.as_ref()?.store.header();
        let c = self.layout.canvas;
        Some(Geom { w: h.width, h: h.height, cw: c.w.max(0) as f64, ch: c.h.max(0) as f64, s: self.dpi() as f64 / 96.0 })
    }

    /// The level the view draws from (`level_for`): the stored level where
    /// it is built, else the same level made from level 0 as it is drawn
    /// (P4-6, `render::Source::halved`).
    fn level(&self) -> u32 {
        let Some(p) = &self.picture else { return 0 };
        level_for(self.view.zoom, p.store.header().deepest as u32)
    }

    /// P4-6 (PHASE4_DESIGN 4.3): the levels are built once a drawing other
    /// than the picture's first look needs one (`k > 0`: a zoom, a pan, a
    /// resize), so that redrawing at that zoom again reads the stored level;
    /// an open-and-look builds none. (Above 100 MP they are built from the
    /// first frame on: `start_levels`.)
    fn want_levels_for(&mut self, k: u32) {
        let look = (self.view, self.layout.canvas);
        let Some(p) = self.picture.as_mut() else { return };
        let first = *p.first_look.get_or_insert(look);
        // (A picture held reduced has levels below `top` only: P4-13.)
        if k <= p.store.header().top as u32 || first == look || p.levels.as_ref().is_none_or(|l| l.wanted()) {
            return;
        }
        self.want_levels();
    }

    /// Want the picture's levels now (made by `start_levels`): their memory,
    /// and the builder that follows the load. False when there are none to
    /// want or no memory for them.
    fn want_levels(&mut self) -> bool {
        let hwnd = self.hwnd;
        let Some(p) = self.picture.as_mut() else { return false };
        let Some(l) = p.levels.clone() else { return false };
        if l.wanted() {
            return true;
        }
        if !l.want() {
            return false;
        }
        self.levels_cleared = l.cleared.load(Ordering::Acquire);
        p.builder = bands::start(hwnd, WM_APP_BANDS, p.store.clone(), p.frame.clone(), l);
        self.opener.set_held(self.held_bytes());
        true
    }

    /// Resample canvas rows `y` with `todo[y]`, columns `cols`, into the back
    /// buffer: from the level `level_for` gives, and (with `fallback_ok`) from
    /// level 0 where that level's rows are not built yet (§5.2); `drawn[y]`
    /// set for each row drawn. Rows whose level-0 rows are not loaded are left
    /// alone. `whole`: `cols` is the whole width (the row's `fallback` flag is
    /// then set anew, else only added to).
    fn render(&mut self, todo: &[AtomicBool], cols: (usize, usize), drawn: &[AtomicBool], whole: bool) {
        let k = self.level();
        self.want_levels_for(k);
        // A picture held reduced (P4-13): levels finer than `top` come from
        // level 0 read again (a region), else the held level stands in.
        let top = self.picture.as_ref().map_or(0, |p| p.store.header().top as u32);
        if top > 0 && whole {
            self.region_drawn = false;
        }
        if top > 0 && k < top && self.render_region(todo, cols, drawn, k) {
            if whole {
                self.region_drawn = true;
                for (y, (t, d)) in todo.iter().zip(drawn).enumerate() {
                    if t.load(Ordering::Relaxed) && d.load(Ordering::Relaxed) {
                        if let Some(f) = self.fallback.get_mut(y) {
                            *f = false;
                        }
                    }
                }
            }
            return;
        }
        // From here on, the level drawn from is one held: `top` and down
        // (the held frame is level `top`, its levels the ones below).
        let k = k.max(top);
        let screen = self.screen();
        let screen = screen.as_deref();
        let (Some(p), Some(buf)) = (&self.picture, self.buf.as_mut()) else { return };
        let header = p.store.header();
        let status = p.store.status();
        // Workers by the work: the rows and columns to draw, below 1:1 the
        // source pixels they read (PHASE4_DESIGN 3.6).
        let (canvas, stride) = (self.layout.canvas, buf.stride());
        let cols_c = cols.1.saturating_sub(cols.0);
        let rows_c = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        let t = Instant::now();
        let mut todo_0: Option<Vec<AtomicBool>> = None;
        if let Some(l) = p.levels.as_ref().filter(|l| k > top && l.wanted() && l.built() > 0) {
            let (lw, lh) = l.size(k - top);
            let rows = move |y0: u32, y1: u32| l.rows(k - top, y0, y1);
            let src = render::Source::new(lw, lh, lw as usize * 3, &rows);
            let v = self.view.at_level(k);
            let workers = dfv_engine::work::draw_workers(rows_c, cols_c, v.zoom);
            render::draw_canvas_with(&src, &v, buf.pixels(), stride, canvas, cols, todo, drawn, workers, screen);
            let rest: Vec<AtomicBool> = todo
                .iter()
                .zip(drawn)
                .map(|(t, d)| AtomicBool::new(t.load(Ordering::Relaxed) && !d.load(Ordering::Relaxed)))
                .collect();
            todo_0 = Some(rest);
        }
        let todo_0: &[AtomicBool] = todo_0.as_deref().unwrap_or(todo);
        let left = todo_0.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        if whole {
            for (y, (t, d)) in todo.iter().zip(drawn).enumerate() {
                if t.load(Ordering::Relaxed) && d.load(Ordering::Relaxed) {
                    if let Some(f) = self.fallback.get_mut(y) {
                        *f = false;
                    }
                }
            }
        }
        if left > 0 {
            // Level k where it is not stored (yet): made from level 0 as it
            // is drawn, the stored level's pixels exactly (P4-6), so no row
            // is drawn from a stand-in level.
            // A picture shown from its file's mapping lets go of the rows
            // drawn (PHASE4_DESIGN 6.1, `render::draw_from_level0`).
            let frame: &Frame = &p.frame;
            let v = self.view.at_level(k);
            let workers = dfv_engine::work::draw_workers(left, cols_c, self.view.zoom);
            render::draw_from_level0(frame, status, k - top, &v, buf.pixels(), stride, canvas, cols, todo_0, drawn, workers, screen);
        }
        // Rows whose picture rows are not in yet: the preview underneath
        // (`_paint_image` 613-616), until the load ends. It holds sRGB
        // already, so it is never converted. Whole rows only, once each.
        if let (Some(pv), true, true) = (p.preview.as_deref(), whole, self.loaded.is_none()) {
            let wanted: Vec<AtomicBool> = (0..todo.len())
                .map(|y| {
                    AtomicBool::new(
                        todo[y].load(Ordering::Relaxed)
                            && !drawn[y].load(Ordering::Relaxed)
                            && !self.preview_rows.get(y).copied().unwrap_or(true),
                    )
                })
                .collect();
            if wanted.iter().any(|w| w.load(Ordering::Relaxed)) {
                let pstride = pv.w as usize * 3;
                let rgb = &pv.rgb;
                let rows = move |y0: u32, y1: u32| rgb.get(y0 as usize * pstride..y1 as usize * pstride);
                let src = render::Source::new(pv.w, pv.h, pstride, &rows);
                // The preview has the picture's shape: laid where the picture is.
                let (sx, sy) = (pv.w as f64 / header.width.max(1) as f64, pv.h as f64 / header.height.max(1) as f64);
                let v = View { zoom: self.view.zoom / sx, cx: self.view.cx * sx, cy: self.view.cy * sy, fitted: false };
                let done: Vec<AtomicBool> = wanted.iter().map(|_| AtomicBool::new(false)).collect();
                let rows_p = wanted.iter().filter(|w| w.load(Ordering::Relaxed)).count();
                let workers = dfv_engine::work::draw_workers(rows_p, cols_c, v.zoom);
                render::draw_canvas(&src, &v, buf.pixels(), stride, canvas, cols, &wanted, &done, workers);
                for (y, d) in done.iter().enumerate() {
                    if d.load(Ordering::Relaxed) {
                        if let Some(r) = self.preview_rows.get_mut(y) {
                            *r = true;
                        }
                    }
                }
            }
        }
        // No preview: the load's own coarse look underneath instead
        // (PHASE4_DESIGN 6.7, a progressive JPEG's DC look), converted for
        // the screen as the picture is. Kept apart as the preview's rows are.
        let look = if p.preview.is_none() && whole && self.loaded.is_none() { status.coarse() } else { None };
        if let Some(look) = look {
            let wanted: Vec<AtomicBool> = (0..todo.len())
                .map(|y| {
                    AtomicBool::new(
                        todo[y].load(Ordering::Relaxed)
                            && !drawn[y].load(Ordering::Relaxed)
                            && !self.preview_rows.get(y).copied().unwrap_or(true),
                    )
                })
                .collect();
            if wanted.iter().any(|w| w.load(Ordering::Relaxed)) {
                let done: Vec<AtomicBool> = wanted.iter().map(|_| AtomicBool::new(false)).collect();
                render::draw_coarse(&look, &self.view, buf.pixels(), stride, canvas, &wanted, &done, screen);
                for (y, d) in done.iter().enumerate() {
                    if d.load(Ordering::Relaxed) {
                        if let Some(r) = self.preview_rows.get_mut(y) {
                            *r = true;
                        }
                    }
                }
                self.coarse_for = Some(p.token);
            }
        }
        // A spread load (PHASE4_DESIGN 8.2): the rows still not drawn get
        // the nearest drawn row's pixels (nearest-row fill), until their own
        // band comes; counted as fallback rows.
        if whole && self.loaded.is_none() && status.spread() {
            let rows = todo.len();
            if self.filled.len() != rows {
                self.filled = vec![render::NOT_FILLED; rows];
            }
            let drawn_now: Vec<bool> = drawn.iter().map(|d| d.load(Ordering::Relaxed)).collect();
            let copied = render::fill_rows(
                buf.pixels(),
                stride,
                canvas,
                &self.view,
                header.height,
                &drawn_now,
                &self.preview_rows,
                &mut self.filled,
            );
            self.fallback_rows += copied.len() as u64;
            self.fill_changed.extend(copied);
        }
        let ms = t.elapsed().as_secs_f64() * 1e3;
        self.scale_ms += ms;
        self.last_render_ms += ms;
    }

    /// P4-13: draw canvas rows `todo` of a picture held reduced, at a level
    /// `k` finer than the one held, from the region of level 0 the view
    /// needs (halved on the fly to level `k`): true when it was there and
    /// was drawn. Else the region is asked for (`WM_APP_REGION` says when it
    /// is in; the canvas is then drawn again) and false is given: the held
    /// level stands in meanwhile.
    fn render_region(&mut self, todo: &[AtomicBool], cols: (usize, usize), drawn: &[AtomicBool], k: u32) -> bool {
        let screen = self.screen();
        let screen = screen.as_deref();
        let hwnd = self.hwnd;
        let (Some(p), Some(buf)) = (&self.picture, self.buf.as_mut()) else { return false };
        let h = p.store.header();
        let canvas = self.layout.canvas;
        let Some((need, ask)) = region::wanted(&self.view, canvas, h.width, h.height, h.top as u32) else { return false };
        let token = p.token;
        let Some(have) = self.regions.covering(token, &need) else {
            self.regions.ask(token, &p.store, ask, hwnd, WM_APP_REGION);
            return false;
        };
        let t = Instant::now();
        let span = have.span;
        let (rw, rh) = (span.x1 - span.x0, span.y1 - span.y0);
        let rstride = rw as usize * 3;
        let data: &[u8] = &have.rgb;
        let rows = move |y0: u32, y1: u32| data.get(y0 as usize * rstride..y1 as usize * rstride);
        let src = if k == 0 {
            render::Source::new(rw, rh, rstride, &rows)
        } else {
            render::Source::halved(rw, rh, rstride, &rows, k)
        };
        let f = (1u64 << k) as f64;
        let v = View { zoom: self.view.zoom * f, cx: (self.view.cx - span.x0 as f64) / f, cy: (self.view.cy - span.y0 as f64) / f, fitted: false };
        let stride = buf.stride();
        let rows_c = todo.iter().filter(|t| t.load(Ordering::Relaxed)).count();
        let workers = dfv_engine::work::draw_workers(rows_c, cols.1.saturating_sub(cols.0), v.zoom);
        render::draw_canvas_with(&src, &v, buf.pixels(), stride, canvas, cols, todo, drawn, workers, screen);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        self.scale_ms += ms;
        self.last_render_ms += ms;
        true
    }

    /// A region asked for is in (P4-13): the canvas is drawn again from it.
    fn on_region(&mut self) -> bool {
        if !self.regions.take_done() || !self.frame_made || self.picture.is_none() {
            return false;
        }
        self.redraw();
        true
    }

    /// The screen conversion of the picture on screen (or the test's).
    fn screen(&self) -> Option<Arc<colour::Screen>> {
        match &self.colour_override {
            Some(o) => o.clone(),
            None => self.picture.as_ref().and_then(|p| p.colour.clone()),
        }
    }

    /// The waiting preview (`_paint_waiting` 573-585): only it, on the
    /// canvas colour, fitted with pad 10 (at most 100% for a picture smaller
    /// than PREVIEW_MAX, which is its own preview); the picture it replaces
    /// is no longer drawn.
    fn draw_waiting(&mut self) {
        let Some(pv) = self.waiting.clone() else { return };
        let c = self.layout.canvas;
        let pad = 10.0 * self.dpi() as f64 / 96.0;
        let Some(buf) = self.buf.as_mut() else { return };
        buf.fill(c, CANVAS);
        for d in &self.drawn {
            d.store(false, Ordering::Relaxed);
        }
        self.fallback.fill(false);
        self.preview_rows.fill(false);
        self.filled.clear();
        let mut z = ((c.w as f64 - 2.0 * pad) / pv.w as f64).min((c.h as f64 - 2.0 * pad) / pv.h as f64);
        if pv.w.max(pv.h) < previews::PREVIEW_MAX {
            z = z.min(1.0);
        }
        if z > 0.0 && c.w > 0 && c.h > 0 {
            let pstride = pv.w as usize * 3;
            let rgb = &pv.rgb;
            let rows = move |y0: u32, y1: u32| rgb.get(y0 as usize * pstride..y1 as usize * pstride);
            let src = render::Source::new(pv.w, pv.h, pstride, &rows);
            let v = View { zoom: z, cx: pv.w as f64 / 2.0, cy: pv.h as f64 / 2.0, fitted: false };
            let todo: Vec<AtomicBool> = (0..c.h).map(|_| AtomicBool::new(true)).collect();
            let done: Vec<AtomicBool> = (0..c.h).map(|_| AtomicBool::new(false)).collect();
            let stride = buf.stride();
            let workers = dfv_engine::work::draw_workers(c.h.max(0) as usize, c.w.max(0) as usize, v.zoom);
            render::draw_canvas(&src, &v, buf.pixels(), stride, c, (0, c.w as usize), &todo, &done, workers);
        }
        self.invalidate(Some(self.canvas_rect()));
    }

    /// Draw the canvas rows not drawn yet whose source rows are in. Gives the
    /// range of client rows that changed.
    fn draw_new_rows(&mut self) -> Option<(i32, i32)> {
        if self.waiting.is_some() {
            // Only the waiting preview is shown (§6.6).
            return None;
        }
        let p = self.picture.as_ref()?;
        self.buf.as_ref()?;
        let resets = p.store.status().resets();
        let cleared = p.levels.as_ref().map_or(0, |l| l.cleared.load(Ordering::Acquire));
        if resets != self.resets_seen || cleared != self.levels_cleared {
            // A road gave up and draws its rows again: start the canvas again.
            self.resets_seen = resets;
            self.levels_cleared = cleared;
            let c = self.layout.canvas;
            if let Some(buf) = self.buf.as_mut() {
                buf.fill(c, CANVAS);
            }
            for d in &self.drawn {
                d.store(false, Ordering::Relaxed);
            }
            self.fallback.fill(false);
            self.preview_rows.fill(false);
            self.filled.clear();
        }
        let before: Vec<bool> = self.drawn.iter().map(|d| d.load(Ordering::Relaxed)).collect();
        if before.iter().all(|d| *d) {
            return None;
        }
        let under = self.preview_rows.clone();
        let todo: Vec<AtomicBool> = before.iter().map(|d| AtomicBool::new(!d)).collect();
        let drawn = std::mem::take(&mut self.drawn);
        self.fill_changed.clear();
        self.render(&todo, (0, self.layout.canvas.w.max(0) as usize), &drawn, true);
        self.drawn = drawn;
        let filled = std::mem::take(&mut self.fill_changed);
        let changed: Vec<usize> = (0..before.len())
            .filter(|&y| {
                (!before[y] && self.drawn[y].load(Ordering::Relaxed))
                    || (self.preview_rows.get(y) == Some(&true) && under.get(y) != Some(&true))
                    || filled.binary_search(&y).is_ok()
            })
            .collect();
        let (first, last) = (*changed.first()?, *changed.last()?);
        let y0 = self.layout.canvas.y;
        Some((y0 + first as i32, y0 + last as i32 + 1))
    }

    /// The canvas's rectangle in client px.
    fn canvas_rect(&self) -> RECT {
        let c = self.layout.canvas;
        RECT { left: c.x, top: c.y, right: c.x + c.w, bottom: c.y + c.h }
    }

    /// Draw the whole canvas again (a new zoom, new levels).
    fn redraw(&mut self) {
        if self.waiting.is_some() {
            self.draw_waiting();
            return;
        }
        let c = self.layout.canvas;
        let Some(buf) = self.buf.as_mut() else { return };
        buf.fill(c, CANVAS);
        for d in &self.drawn {
            d.store(false, Ordering::Relaxed);
        }
        self.fallback.fill(false);
        self.preview_rows.fill(false);
        self.filled.clear();
        self.full_draws += 1;
        self.draw_new_rows();
        self.invalidate(Some(self.canvas_rect()));
    }

    /// Show the view `new`: a pan by whole device px moves the back buffer
    /// and draws the strips it uncovers; anything else draws the canvas
    /// again. True when the window should be updated now.
    fn apply_view(&mut self, new: View) -> bool {
        let old = self.view;
        self.view = new;
        self.last_render_ms = 0.0;
        if (new.zoom, new.cx, new.cy) != (old.zoom, old.cx, old.cy) {
            self.refresh_chrome(false);
        }
        if !self.frame_made || self.buf.is_none() || self.picture.is_none() || self.waiting.is_some() {
            // (While the waiting preview is shown the view changes unseen, as Python's.)
            return false;
        }
        if (new.zoom, new.cx, new.cy) == (old.zoom, old.cx, old.cy) {
            return false;
        }
        if new.zoom == old.zoom {
            // What was at device x is now at x + (old.cx - new.cx) * zoom.
            let (sx, sy) = ((old.cx - new.cx) * new.zoom, (old.cy - new.cy) * new.zoom);
            let (rx, ry) = (sx.round(), sy.round());
            if (sx - rx).abs() < 1e-6 && (sy - ry).abs() < 1e-6 && rx.abs() < 1e9 && ry.abs() < 1e9 {
                self.pan_buffer(rx as i32, ry as i32);
                return true;
            }
        }
        self.redraw();
        true
    }

    /// Move the canvas by (`sx`, `sy`) device px in the back buffer (§4.3),
    /// then draw what that uncovered.
    fn pan_buffer(&mut self, sx: i32, sy: i32) {
        let c = self.layout.canvas;
        let t = Instant::now();
        let Some(buf) = self.buf.as_mut() else { return };
        let (w, h, stride) = (buf.w, buf.h, buf.stride());
        if self.spare.as_ref().is_none_or(|s| (s.w, s.h) != (w, h)) {
            self.spare = BackBuffer::new(w, h);
        }
        match self.spare.as_mut() {
            Some(spare) => {
                // SAFETY of the aliasing: two different DIB sections.
                let src: &[u8] = buf.pixels();
                let src: &[u8] = unsafe { std::slice::from_raw_parts(src.as_ptr(), src.len()) };
                let workers = dfv_engine::work::workers_for(c.h.max(0) as usize, dfv_engine::work::DRAW_ROWS);
                render::shift_into(src, spare.pixels(), stride, c, sx, sy, workers);
                std::mem::swap(buf, spare);
            }
            // No memory for a second buffer: the move in place, on one thread.
            None => render::shift(buf.pixels(), stride, c, sx, sy),
        }
        let ch = c.h.max(0);
        let old: Vec<bool> = self.drawn.iter().map(|d| d.load(Ordering::Relaxed)).collect();
        // Row y now shows what row y - sy showed; the uncovered rows are blank.
        let moved: Vec<bool> = (0..ch).map(|y| (0..ch).contains(&(y - sy)) && old[(y - sy) as usize]).collect();
        let old_fallback = std::mem::take(&mut self.fallback);
        self.fallback = (0..ch).map(|y| (0..ch).contains(&(y - sy)) && old_fallback[(y - sy) as usize]).collect();
        // Rows showing the preview are not drawn: drawn whole again below.
        self.preview_rows = vec![false; ch as usize];
        self.filled.clear();
        if sx != 0 && sx.abs() < c.w {
            // The uncovered columns of the rows that were drawn.
            let cols = if sx > 0 { (0, sx as usize) } else { ((c.w + sx) as usize, c.w as usize) };
            let todo: Vec<AtomicBool> = moved.iter().map(|&m| AtomicBool::new(m)).collect();
            let done: Vec<AtomicBool> = moved.iter().map(|_| AtomicBool::new(false)).collect();
            self.last_render_ms += t.elapsed().as_secs_f64() * 1e3;
            self.render(&todo, cols, &done, false);
            for (d, (m, ok)) in self.drawn.iter().zip(moved.iter().zip(&done)) {
                // A row whose strip could not be drawn is drawn whole later.
                d.store(*m && ok.load(Ordering::Relaxed), Ordering::Relaxed);
            }
        } else {
            for (d, m) in self.drawn.iter().zip(&moved) {
                d.store(*m && sx == 0, Ordering::Relaxed);
            }
            self.last_render_ms += t.elapsed().as_secs_f64() * 1e3;
        }
        self.shifts += 1;
        // The uncovered rows (and any row whose bands came in meanwhile).
        let rows = self.draw_new_rows();
        let area = self.canvas_rect();
        if self.remote.on && remote::scroll(self.hwnd, area, sx, sy) {
            // Under Remote Desktop (§12a): the screen moved itself (a
            // screen-to-screen copy); present the strips it uncovered, the
            // rows drawn anew, and the overlays (moved with the canvas by the
            // scroll: where they were and where the scroll put them).
            self.scrolls += 1;
            for r in remote::uncovered(area, sx, sy) {
                self.invalidate(Some(r));
            }
            if let Some((y0, y1)) = rows {
                self.invalidate(Some(RECT { left: area.left, top: y0, right: area.right, bottom: y1 }));
            }
            let mut over: Vec<Rect> = self.arrow_rects().to_vec();
            if self.bar.visible {
                over.push(self.bar.band());
            }
            for r in over {
                for (dx, dy) in [(0, 0), (sx, sy)] {
                    self.invalidate(Some(RECT { left: r.x + dx, top: r.y + dy, right: r.x + r.w + dx, bottom: r.y + r.h + dy }));
                }
            }
        } else {
            self.invalidate(Some(area));
        }
    }

    // -------------------------------------------------------------- input (§6.1, §6.2)

    /// Client px to canvas device px.
    fn to_canvas(&self, x: i32, y: i32) -> (f64, f64) {
        let c = self.layout.canvas;
        ((x - c.x) as f64, (y - c.y) as f64)
    }

    fn in_canvas(&self, x: i32, y: i32) -> bool {
        let c = self.layout.canvas;
        x >= c.x && x < c.x + c.w && y >= c.y && y < c.y + c.h
    }

    /// A view change through `f`, when there is a picture. True when the
    /// window should be updated now.
    fn change_view(&mut self, f: impl FnOnce(&mut View, &Geom)) -> bool {
        let Some(g) = self.geom() else { return false };
        let mut v = self.view;
        f(&mut v, &g);
        self.apply_view(v)
    }

    /// A button pressed on the canvas starts a pan (`Canvas.press` without
    /// the crop box: every button pans). True when the mouse should be captured.
    fn on_press(&mut self, x: i32, y: i32) -> bool {
        if self.picture.is_none() || !self.in_canvas(x, y) || self.bar.rect().is_some_and(|r| arrows::inside(r, x, y)) {
            return false;
        }
        self.drag = Some(self.to_canvas(x, y));
        self.set_closed_hand();
        true
    }

    /// `Canvas.move`: while panning, pan by the pointer's step.
    fn on_move(&mut self, x: i32, y: i32) -> bool {
        let Some((px, py)) = self.drag else { return false };
        self.last_pointer = Some((x, y));
        // Qt's canvas has the mouse while a button is held: `hovered` also
        // outside it (an empty label there).
        self.hover(x, y);
        let (x, y) = self.to_canvas(x, y);
        self.drag = Some((x, y));
        let now = self.change_view(|v, g| v.pan_by(px - x, py - y, g));
        self.refresh_chrome(false);
        now
    }

    /// `Canvas.release`.
    fn on_release(&mut self) -> bool {
        let was = self.drag.take().is_some();
        if was {
            // SAFETY: the class's arrow.
            unsafe {
                let arrow = windows::Win32::UI::WindowsAndMessaging::LoadCursorW(None, windows::Win32::UI::WindowsAndMessaging::IDC_ARROW).ok();
                SetCursor(arrow);
            }
        }
        was
    }

    fn set_closed_hand(&mut self) {
        if self.closed_hand.is_none() {
            self.closed_hand = startup::closed_hand();
        }
        // SAFETY: a cursor of ours (or None: no cursor change).
        unsafe {
            if let Some(c) = self.closed_hand {
                SetCursor(Some(c));
            }
        }
    }

    /// `Canvas.double_click` (a left double-click on the canvas).
    fn on_double_click(&mut self, x: i32, y: i32) -> bool {
        if !self.in_canvas(x, y) {
            return false;
        }
        let at = self.to_canvas(x, y);
        self.change_view(|v, g| v.double_click(at, g))
    }

    /// `Canvas.wheelEvent`: `delta` in 1/120 notches at client (x, y), when
    /// the pointer is over the canvas.
    fn on_wheel(&mut self, x: i32, y: i32, delta: i32) -> bool {
        // Not over the full-screen bar (a toolbar over the canvas, not part of it).
        if delta == 0 || !self.in_canvas(x, y) || self.bar.rect().is_some_and(|r| arrows::inside(r, x, y)) {
            return false;
        }
        let at = self.to_canvas(x, y);
        self.change_view(|v, g| v.wheel(delta as f64, at, g))
    }

    /// `Canvas.keyPressEvent`'s arrows: pan 10% of the canvas's width (50%
    /// with Shift), along either axis. True when handled.
    fn on_arrow(&mut self, vk: u16, shift: bool) -> Option<bool> {
        let (dx, dy) = match vk {
            v if v == VK_LEFT.0 => (-1.0, 0.0),
            v if v == VK_RIGHT.0 => (1.0, 0.0),
            v if v == VK_UP.0 => (0.0, -1.0),
            v if v == VK_DOWN.0 => (0.0, 1.0),
            _ => return None,
        };
        Some(self.change_view(|v, g| {
            let step = g.cw * if shift { 0.5 } else { 0.1 };
            v.pan_by(dx * step, dy * step, g);
        }))
    }

    /// The toolbar's keys, as characters (§6.2): F and 0 fit, 1 100%, -
    /// zoom out, + and = zoom in. None when the character is not one of them.
    fn on_char(&mut self, ch: char) -> Option<bool> {
        Some(match ch {
            'f' | 'F' | '0' => self.change_view(|v, g| *v = View::fitted(g)),
            '1' => self.change_view(|v, g| v.set_zoom(1.0, None, g)),
            '-' => self.change_view(|v, g| v.set_zoom(v.zoom / ZOOM_STEP, None, g)),
            '+' | '=' => self.change_view(|v, g| v.set_zoom(v.zoom * ZOOM_STEP, None, g)),
            'c' | 'C' => self.act(words::Act::Crop),
            _ => return None,
        })
    }

    /// New levels built (or thrown away): draw what can be drawn.
    fn on_bands(&mut self) -> bool {
        if !self.frame_made {
            return false;
        }
        let new = self.draw_new_rows();
        let redone = self.redo_fallback();
        let changed = match (new, redone) {
            (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
            (a, b) => a.or(b),
        };
        self.present_rows(changed);
        if self.tool_wait.is_some() {
            // The levels the tools get may be all in now (§13.1 step 2).
            self.tool_wait_check();
        }
        changed.is_some()
    }

    /// Draw again, from the level wanted, the rows that were drawn from level
    /// 0 because it was not built there yet. Gives the client rows changed.
    fn redo_fallback(&mut self) -> Option<(i32, i32)> {
        if self.waiting.is_some() || !self.fallback.iter().any(|f| *f) {
            return None;
        }
        if self.level() == 0 {
            // Level 0 is the level wanted now: nothing to draw again.
            self.fallback.fill(false);
            return None;
        }
        let todo: Vec<AtomicBool> = self.fallback.iter().map(|&f| AtomicBool::new(f)).collect();
        let done: Vec<AtomicBool> = todo.iter().map(|_| AtomicBool::new(false)).collect();
        self.render(&todo, (0, self.layout.canvas.w.max(0) as usize), &done, true);
        let rows: Vec<usize> = (0..done.len()).filter(|&y| done[y].load(Ordering::Relaxed)).collect();
        let (first, last) = (*rows.first()?, *rows.last()?);
        let y0 = self.layout.canvas.y;
        Some((y0 + first as i32, y0 + last as i32 + 1))
    }

    /// Make the picture's levels, once (§3.5 step 2): no memory until they
    /// are wanted (P4-6), except above 100 MP, where the builder starts now.
    fn start_levels(&mut self) {
        let Some(p) = self.picture.as_mut() else { return };
        if p.levels_tried {
            return;
        }
        p.levels_tried = true;
        let h = p.store.header();
        let st = p.store.status();
        // (A picture held reduced: the levels below the held one, P4-13.)
        p.levels = Levels::for_frame(&p.frame, (h.deepest - h.top) as u32, st.band_h(), st.bands()).map(Arc::new);
        if let Some(l) = &p.levels {
            self.levels_cleared = l.cleared.load(Ordering::Acquire);
        }
        if bands::eager(h.width, h.height) {
            self.want_levels();
        }
        self.opener.set_held(self.held_bytes());
    }

    /// Canvas rows showing a nearest-row fill now (PHASE4_DESIGN 8.2; the
    /// pipe's `filled_rows`).
    fn filled_rows(&self) -> usize {
        self.filled
            .iter()
            .zip(&self.drawn)
            .filter(|(f, d)| **f != render::NOT_FILLED && !d.load(Ordering::Relaxed))
            .count()
    }

    /// Something of the picture can be drawn: a band, or the load's coarse
    /// look (PHASE4_DESIGN 6.7), which the first frame's rule takes as a band.
    fn any_look_in(&self) -> bool {
        // A spread load (PHASE4_DESIGN 8.1) waits for its first pass, or
        // `SPREAD_WAIT` (`Status::look_in`).
        self.picture.as_ref().is_some_and(|p| p.store.status().look_in())
    }

    /// The first frame (§3.3): fit, draw what is in, present at once.
    /// True when the window should be updated now.
    fn first_frame(&mut self) -> bool {
        if self.frame_made {
            return false;
        }
        if let Some(f) = self.first.clone() {
            match f.claim(self.opener) {
                first::Claim::Pending => return false, // WM_APP_FIRST comes
                first::Claim::Ready(d) => {
                    self.first = None;
                    if self.adopt(*d) {
                        return true;
                    }
                }
                first::Claim::Mine => {
                    self.first = None;
                    self.first_miss = match f.why() {
                        "" => "claimed before the hand-over",
                        why => why,
                    };
                }
            }
        }
        if !self.new_buffer() {
            return false;
        }
        self.frame_made = true;
        if self.picture.is_some() {
            self.draw_new_rows();
            self.check_complete();
        } else {
            self.complete = true;
        }
        steps::stamp(steps::Step::FirstFrameDrawn);
        self.invalidate(None);
        true
    }

    /// The first frame the `dfv-first` thread drew (P4-5): taken as the back
    /// buffer when it was drawn for this picture, this client area, this DPI
    /// and the store's resets as they are; the rows that came in since are
    /// drawn here. False: the window draws the first frame itself.
    fn adopt(&mut self, d: first::Drawn) -> bool {
        let Some(p) = &self.picture else {
            self.first_miss = "no picture";
            return false;
        };
        let (w, h) = render::client_size(self.hwnd);
        let miss = if p.token != d.token {
            "token"
        } else if self.waiting.is_some() || self.full.is_some() {
            "waiting"
        } else if (w, h) != (d.target.w, d.target.h) || (d.buf.w, d.buf.h) != (w, h) {
            "size"
        } else if self.dpi() != d.target.dpi {
            "dpi"
        } else if self.layout_for(w, h) != d.layout {
            "layout"
        } else if p.store.status().resets() != d.resets {
            "resets"
        } else {
            ""
        };
        if !miss.is_empty() {
            self.first_miss = miss;
            return false;
        }
        self.layout = d.layout;
        self.buf = Some(d.buf);
        self.spare = None;
        self.drawn = d.drawn.iter().map(|&x| AtomicBool::new(x)).collect();
        self.fallback_rows += d.fallback.iter().filter(|&&f| f).count() as u64;
        self.fallback = d.fallback;
        if d.under.iter().any(|&u| u) {
            self.coarse_for = Some(p.token);
        }
        self.preview_rows = d.under;
        self.preview_rows.resize(self.drawn.len(), false);
        self.fallback_rows += d.filled.iter().filter(|&&f| f != render::NOT_FILLED).count() as u64;
        self.filled = d.filled;
        self.view = d.view;
        self.empty_text = None;
        self.scale_ms += d.ms;
        self.refresh_chrome(true);
        self.fit_bar();
        self.frame_made = true;
        self.first_adopted = true;
        self.draw_new_rows();
        self.check_complete();
        steps::stamp(steps::Step::FirstFrameDrawn);
        self.invalidate(None);
        true
    }

    /// `WM_APP_FIRST`: the thread's frame is ready: the picture taken from
    /// the opener (if it is not yet) and the frame presented.
    fn on_first(&mut self) -> bool {
        let Some(f) = self.first.clone() else { return false };
        if self.frame_made {
            return false;
        }
        let made = if f.ready() {
            self.on_opened();
            if self.picture.is_none() {
                return false;
            }
            self.first_frame()
        } else if f.over() {
            // The thread gave up: the window draws the first frame itself
            // once its rule is met (else its timers or the load's end do).
            self.first = None;
            self.first_miss = f.why();
            let due = self.loaded.is_some() || (self.first_due && self.any_look_in());
            self.picture.is_some() && due && self.first_frame()
        } else {
            false
        };
        if made && !self.complete {
            self.start_bands_timer();
        }
        made
    }

    fn check_complete(&mut self) {
        if !self.complete && self.loaded.is_some() {
            // The load has ended: whatever could be drawn is drawn.
            self.complete = true;
        }
    }

    fn start_bands_timer(&mut self) {
        if !self.bands_timer {
            self.bands_timer = true;
            // SAFETY: our own window.
            unsafe { SetTimer(Some(self.hwnd), BANDS_TIMER, BANDS_MS, None) };
        }
    }

    fn stop_bands_timer(&mut self) {
        if self.bands_timer {
            self.bands_timer = false;
            // SAFETY: our own window.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), BANDS_TIMER);
            }
        }
    }

    // -------------------------------------------------------------- opening (§6.3)

    /// `open_path`: ask the opener for `path` (made absolute); the line says
    /// `Opening {name}…` and the loading bar is busy until it is in.
    fn open_path(&mut self, path: PathBuf, trigger: Trigger) {
        let at = trace::now();
        let path = std::path::absolute(&path).unwrap_or(path);
        // Anything opened that is not a cache entry drops the cache (§9),
        // before the opener budgets the picture with the memory there is.
        self.cache.drop_all();
        // Not a page key (`open_neighbour` sets it again after this).
        self.page_key = None;
        let token = self.opener.want(path.clone());
        self.request = Some(Request { token, trigger, file: path.to_string_lossy().into_owned(), at });
        self.say(words::opening(&base_name(&path)));
        self.pending_path = Some(path.clone());
        self.paging_from = Some(path.clone());
        self.pending_preview = None;
        self.chrome.texts.bar = chrome::LoadBar { visible: true, busy: true, value: 0, phase: 0, still: false };
        self.refresh_chrome(false);
        if self.after_first_done {
            self.read_preview(token, path);
        }
    }

    /// `read_preview` (1871-1883): the cached preview of a picture seen
    /// before, read and decoded on a thread of its own, handed to the window
    /// (`WM_APP_PREVIEW`) only while it is still the newest asked for.
    fn read_preview(&self, token: u64, path: PathBuf) {
        let hwnd = self.hwnd.0 as isize;
        let opener = self.opener;
        let spawned = std::thread::Builder::new().name("dfv-preview-read".into()).spawn(move || {
            let Ok(cache) = previews::cache_path(&path) else { return };
            if token != opener.token() || !dfv_engine::paths::long_path(&cache).exists() {
                return; // (another picture has been asked for since)
            }
            let Some(p) = previews::read(&dfv_engine::paths::long_path(&cache)) else { return };
            if token != opener.token() {
                return;
            }
            PREVIEW_READS.fetch_add(1, Ordering::Relaxed);
            PREVIEWS_IN.lock().unwrap_or_else(|p| p.into_inner()).push((token, Arc::new(p)));
            post(hwnd, WM_APP_PREVIEW);
        });
        if spawned.is_ok() {
            steps::spawned();
        }
    }

    /// `_preview_read` (1997-2004): while the file is being opened, the
    /// waiting preview; once it is open with rows still to come, the
    /// preview under them.
    fn on_preview(&mut self) -> bool {
        let got: Vec<(u64, Arc<previews::Preview>)> = std::mem::take(&mut *PREVIEWS_IN.lock().unwrap_or_else(|p| p.into_inner()));
        let mut now = false;
        for (token, pv) in got {
            if token != self.opener.token() {
                continue;
            }
            if self.pending_path.is_some() {
                self.pending_preview = Some(pv.clone());
                self.waiting = Some(pv);
                if self.frame_made {
                    self.draw_waiting();
                    now = true;
                }
            } else if self.loaded.is_none() {
                let Some(p) = self.picture.as_mut() else { continue };
                if p.token != token || p.preview.is_some() {
                    continue;
                }
                p.preview = Some(pv);
                if self.frame_made && self.draw_new_rows().is_some() {
                    self.invalidate(Some(self.canvas_rect()));
                    now = true;
                }
            }
        }
        now
    }

    /// `im.save_preview(s)` after a load (2104-2107), on a thread below
    /// normal priority: touched when it is there, else the sharpest level
    /// still at least PREVIEW_MAX on its longer side (once the levels are
    /// built), shrunk to it, in sRGB, written; then the cache pruned.
    fn write_preview(&mut self) {
        let Some(p) = self.picture.as_mut() else { return };
        if p.preview_asked || self.fail_text.is_some() || p.raw == opener::Raw::Preview {
            // (A RAW's embedded preview is not the picture: the real one's is written.)
            return;
        }
        let st = p.store.status();
        if st.error().is_some() || st.cancelled() || !st.done() {
            return;
        }
        p.preview_asked = true;
        // P4-6 (PHASE4_DESIGN 4.4): written only when it pays: the load took
        // 250 ms or more from the open to loaded (or its decode alone did, for
        // a picture the cache loaded), or it is a RAW's real decode (whose
        // preview is the embedded JPEG otherwise). Below that the picture
        // opens about as fast as its preview could be read and drawn. An
        // existing preview is still touched.
        let took_ms = p.times.get().map_or(0.0, |&(at, ms)| ((at - p.asked_at) * 1e3).max(ms));
        let pays = p.raw == opener::Raw::Real || took_ms >= preview_min_ms();
        let (store, frame, levels, colour) = (p.store.clone(), p.frame.clone(), p.levels.clone(), p.colour.clone());
        let spawned = std::thread::Builder::new().name("dfv-preview-write".into()).spawn(move || {
            use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
            // SAFETY: this thread's own pseudo-handle.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let h = store.header();
            let Ok(cache) = previews::cache_path(&h.path) else { return };
            if !previews::touch_or_needed(&cache) {
                PREVIEW_TOUCHES.fetch_add(1, Ordering::Relaxed);
                steps::stamp(steps::Step::PreviewWritten);
                return;
            }
            if !pays {
                PREVIEW_SKIPS.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let st = store.status();
            // Levels wanted are built band by band: wait for them while the
            // picture is still the one on screen (not wanted: level 0).
            let end = Instant::now() + Duration::from_secs(60);
            let built = levels.as_ref().filter(|l| l.wanted()).filter(|l| {
                while !l.all_in() && !st.cancelled() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(20));
                }
                l.all_in()
            });
            if st.cancelled() || st.error().is_some() {
                return;
            }
            let mut k = 0;
            if let Some(l) = built {
                for level in (1..=l.deepest).rev() {
                    let (w, hh) = l.size(level);
                    if w.max(hh) >= previews::PREVIEW_MAX {
                        k = level;
                        break;
                    }
                }
            }
            let (w, hh, rows) = match (k, built) {
                (0, _) | (_, None) => (frame.width(), frame.height(), frame.ready_rows(st, 0, frame.height())),
                (k, Some(l)) => {
                    let (w, hh) = l.size(k);
                    (w, hh, l.rows(k, 0, hh))
                }
            };
            let Some(rows) = rows else { return };
            let Ok((mut rgb, ow, oh)) = previews::shrink(rows, w as usize * 3, w, hh) else { return };
            PREVIEW_MEM_NOW.store(rgb.len() as u64, Ordering::Relaxed);
            PREVIEW_MEM_PEAK.fetch_max(rgb.len() as u64, Ordering::Relaxed);
            if let Some(c) = &colour {
                c.rgb_frame(&mut rgb, ow as usize);
            }
            if previews::store(&cache, &rgb, ow, oh).is_ok() {
                PREVIEW_WRITES.fetch_add(1, Ordering::Relaxed);
            }
            drop(rgb);
            PREVIEW_MEM_NOW.store(0, Ordering::Relaxed);
            steps::stamp(steps::Step::PreviewWritten);
        });
        if spawned.is_ok() {
            steps::spawned();
        }
    }

    /// `open_neighbour`: from the last picture asked for, even when it could
    /// not be opened, so the next press moves on past a file that won't open.
    /// A picture in the next-picture cache is put on screen here, in the
    /// key's own handler (§9): true then (update the window now).
    fn open_neighbour(&mut self, step: i64, trigger: Trigger) -> bool {
        let at = trace::now();
        let here = self
            .pending_path
            .clone()
            .or_else(|| self.paging_from.clone())
            .or_else(|| self.picture.as_ref().map(|p| p.store.header().path.clone()));
        let Some(here) = here else { return false };
        let from = here.to_string_lossy().into_owned();
        if self.pending_path.is_none() && self.waiting.is_none() && self.after_first_done && self.buf.is_some() {
            if let Some(hit) = self.cache.take(&from, step) {
                self.page_key = Some(step);
                return self.show_hit(hit.entry, at, trigger, here, step);
            }
        }
        if let Some(target) = folder::neighbour(&from, step, &folder::READ_EXTS) {
            self.open_path(PathBuf::from(target), trigger);
            self.page_key = Some(step);
        }
        false
    }

    /// A picture the cache holds may be kept there (the one replaced by a
    /// hit): its load ended whole, its levels are built, it is no RAW
    /// preview, nothing was made to fail it.
    fn cacheable(&self, p: &Picture) -> bool {
        let st = p.store.status();
        st.done()
            && !st.cancelled()
            && st.error().is_none()
            && st.warning().is_none()
            && p.raw == opener::Raw::No
            && self.fail_text.is_none()
            && p.times.get().is_some()
            && match &p.levels {
                Some(l) => l.built() == l.units(),
                None => p.store.header().deepest == 0,
            }
    }

    /// The canvas the cache's views are made for.
    fn cache_canvas(&self) -> cache::Canvas {
        let c = self.layout.canvas;
        cache::Canvas { w: c.w, h: c.h, dpi: self.dpi() }
    }

    /// A cache hit (§9): the cached picture replaces the one on screen with
    /// no opener round trip; its pre-made view goes into the back buffer
    /// (one copy; the window's update presents it); its texts and the
    /// cache's next steps follow its paint (`WM_APP_HIT`).
    fn show_hit(&mut self, e: cache::Entry, at: f64, trigger: Trigger, here: PathBuf, step: i64) -> bool {
        if let Some((Some(o), ..)) = self.hit_after.take() {
            self.retire_picture(o);
        }
        let token = self.opener.bump();
        let old = self.picture.take();
        let keep = old.as_ref().is_some_and(|p| self.cacheable(p));
        let old = match old {
            Some(o) if keep => {
                if let Some(b) = &o.builder {
                    b.stop();
                }
                Some(o)
            }
            Some(o) => {
                self.retire_picture(o);
                None
            }
            None => None,
        };
        let path = PathBuf::from(&e.path);
        self.request = Some(Request { token, trigger, file: e.path.clone(), at });
        self.pending_path = None;
        self.paging_from = Some(path);
        self.pending_preview = None;
        self.waiting = None;
        let seq = self.take_seq();
        self.shot = Some(Shot {
            seq,
            trigger,
            file: e.path.clone(),
            key_pressed: Some(at),
            // Nothing was read or decoded for this open: it was done ahead.
            decode_started: at,
            read_ms: 0.0,
            first_paint: None,
            full_paint: None,
            error: None,
            sent: false,
            cache_hit: true,
        });
        self.resets_seen = e.store.status().resets();
        self.levels_cleared = e.levels.as_ref().map_or(0, |l| l.cleared.load(Ordering::Acquire));
        self.loaded = Some(Loaded { decode_done: at, decode_ms: 0.0 });
        self.open_error = None;
        self.fail_text = None;
        self.scale_ms = 0.0;
        self.empty_text = None;
        self.tool_wait = None;
        self.picture = Some(Picture {
            store: e.store,
            frame: e.frame,
            token,
            times: e.times,
            asked_at: at,
            levels: e.levels,
            builder: None,
            levels_tried: true,
            first_look: None,
            section: None,
            colour: e.colour,
            preview: None,
            preview_asked: false,
            raw: opener::Raw::No,
            real_asked: false,
            real_failed: false,
        });
        let canvas = self.cache_canvas();
        let c = self.layout.canvas;
        match (e.premade, self.geom()) {
            (Some(pm), Some(_)) if pm.canvas == canvas && self.colour_override.is_none() && pm.px.len() == c.w as usize * c.h as usize * 4 => {
                self.view = pm.view;
                // Its first look is the cache's view (P4-6: another wants the levels).
                if let Some(p) = self.picture.as_mut() {
                    p.first_look = Some((pm.view, c));
                }
                let t = Instant::now();
                if let Some(buf) = self.buf.as_mut() {
                    let stride = buf.stride();
                    let all = buf.pixels();
                    let n = c.w as usize * 4;
                    for y in 0..c.h as usize {
                        let o = (c.y as usize + y) * stride + c.x as usize * 4;
                        all[o..o + n].copy_from_slice(&pm.px[y * n..(y + 1) * n]);
                    }
                }
                for d in &self.drawn {
                    d.store(true, Ordering::Relaxed);
                }
                self.fallback.fill(false);
                self.preview_rows.fill(false);
                self.filled.clear();
                self.full_draws += 1;
                self.scale_ms = t.elapsed().as_secs_f64() * 1e3;
                self.invalidate(Some(self.canvas_rect()));
            }
            (_, g) => {
                // A view made for another canvas: drawn now (still no decode).
                if let Some(g) = g {
                    self.view = View::fitted(&g);
                }
                self.redraw();
            }
        }
        self.complete = true;
        self.hit_after = Some((old, Some(here), step, token));
        post(self.hwnd.0 as isize, WM_APP_HIT);
        true
    }

    /// After a hit's paint (§9): the title, the Loaded line, the bar; the
    /// picture replaced kept as the entry the other way (if it may be and
    /// fits); the preview for next time; then the new neighbours prefetched.
    fn after_hit(&mut self) {
        let Some((old, old_path, step, token)) = self.hit_after.take() else { return };
        if self.pending_path.is_some() || self.picture.as_ref().is_none_or(|p| p.token != token) {
            // Something else was asked for before these steps came: the
            // picture replaced is let go, and nothing is prefetched for this one.
            if let Some(o) = old {
                self.retire_picture(o);
            }
            return;
        }
        self.opener.set_held(self.held_bytes());
        if let Some(p) = &self.picture {
            let h = p.store.header();
            let t = title(Some(&h.path));
            // SAFETY: our own window; a NUL-terminated title.
            unsafe {
                let _ = SetWindowTextW(self.hwnd, PCWSTR(t.as_ptr()));
            }
            let note = words::reduced_note(h.top) + &p.colour.as_ref().map_or_else(String::new, |c| words::converted_note(&c.name));
            self.loaded_note = words::loaded(h.width as u64, h.height as u64, 0.0, &h.how, &note);
            self.say(self.loaded_note.clone());
        }
        self.chrome.texts.bar = chrome::LoadBar::default();
        self.refresh_chrome(false);
        let from = self.paging_from.as_ref().map(|p| p.to_string_lossy().into_owned());
        if let (Some(o), Some(op), Some(from)) = (old.filter(|o| o.store.header().top == 0), old_path, from.clone()) {
            let bytes = cache::picture_bytes(o.store.header().width, o.store.header().height, o.levels.as_ref().map_or(0, |l| if l.wanted() { l.deepest } else { 0 }));
            let entry = cache::Entry {
                path: op.to_string_lossy().into_owned(),
                store: o.store.clone(),
                frame: o.frame.clone(),
                levels: o.levels.clone(),
                colour: o.colour.clone(),
                times: o.times.clone(),
                // Its view is made by the worker (below normal priority).
                premade: None,
                bytes,
                // (As the file is now: it was read a moment ago.)
                stamp: cache::stamp(&op.to_string_lossy()),
            };
            if self.cache.keep_old(&from, -step, entry).is_some() {
                self.opener.retire(&o.store);
            }
        }
        self.write_preview();
        self.start_prefetch();
    }

    /// Prefetch the neighbours of the picture on screen (§9), once its first
    /// frame is up and its load has ended.
    fn start_prefetch(&mut self) {
        if !self.cache.on() || !self.after_first_done || self.loaded.is_none() || self.pending_path.is_some() {
            return;
        }
        let Some(p) = &self.picture else { return };
        let st = p.store.status();
        if p.raw == opener::Raw::Preview || st.error().is_some() || st.cancelled() || self.fail_text.is_some() {
            return;
        }
        let Some(from) = self.paging_from.as_ref().map(|p| p.to_string_lossy().into_owned()) else { return };
        let canvas = self.cache_canvas();
        self.cache.set_current(from, canvas, self.page_key);
    }

    /// Where the open dialog starts (`choose_image`): the folder of the
    /// picture being opened or shown, else Documents.
    fn dialog_folder(&self) -> String {
        let here = self.pending_path.clone().or_else(|| self.picture.as_ref().map(|p| p.store.header().path.clone()));
        match here {
            Some(h) => folder::split(&h.to_string_lossy()).0,
            None => {
                let home = std::env::var("USERPROFILE").unwrap_or_default();
                folder::join(&home, "Documents")
            }
        }
    }

    /// What the opener has handed over (`_take` / `_opened`).
    fn on_opened(&mut self) -> bool {
        let mut now = false;
        for o in self.opener.take() {
            let ok = o.result.is_ok();
            now |= self.show_opened(o);
            if ok {
                // The opener may go on to the next picture asked for.
                self.opener.taken();
            }
        }
        now
    }

    /// `_show_opened` (2023-2071).
    fn show_opened(&mut self, o: opener::Opened) -> bool {
        if o.token != self.opener.token() {
            // Another picture was asked for meanwhile.
            if let Ok(l) = &o.result {
                self.opener.retire(&l.store);
            }
            return false;
        }
        self.pending_path = None;
        self.opened = Some((o.decode_started, o.read_ms));
        let req = self.request.clone().filter(|r| r.token == o.token);
        let name = base_name(&o.path);
        match o.result {
            Err(e) => {
                let mut req = req;
                if o.raw == opener::Raw::Real {
                    // The preview stays (with its chip); what waited for the RAW data won't come.
                    self.raw_wait = None;
                    if let Some(p) = self.picture.as_mut().filter(|p| p.token == o.token) {
                        p.real_failed = true;
                    }
                    // The real decode's line: trigger `raw`, as when it succeeds.
                    req = req.map(|r| Request { trigger: Trigger::Raw, ..r });
                }
                self.open_failed(&name, &e, req, o.decode_started, o.read_ms, Some(&o.path))
            }
            Ok(l) => self.show_store(l, o.token, req, o.decode_started, o.read_ms, o.raw),
        }
    }

    /// A picture that could not be opened: the one on screen stays (or the
    /// "can't open" state when there is none), the line goes back, and the
    /// box `Can't open {name}:` (2033-2047).
    fn open_failed(&mut self, name: &str, e: &Error, req: Option<Request>, decode_started: f64, read_ms: f64, path: Option<&std::path::Path>) -> bool {
        // A file the engine leaves to the Python app (§14): it opens there,
        // and this window closes once that is up; no box (unless it fails).
        let fell = handoff::goes_to_python(e) && path.is_some_and(|p| self.start_fallback(p, name, e));
        let said = plain_words(e, Doing::Open);
        // `show_waiting(None)`: the picture on screen (or the empty canvas) again.
        self.pending_preview = None;
        if self.waiting.take().is_some() && self.frame_made {
            self.redraw();
            self.empty_text = None;
            self.draw_empty_canvas();
        }
        let text = words::open_failed_box(name, &said);
        let seq = self.take_seq();
        let req = req.unwrap_or(Request { token: 0, trigger: Trigger::Open, file: name.into(), at: trace::now() });
        // A RAW's real decode asked for at the start (argv) has no key either.
        let keyed = match req.trigger {
            Trigger::Raw => self.request.as_ref().is_some_and(|r| r.trigger != Trigger::Argv),
            t => t != Trigger::Argv,
        };
        self.shot = Some(Shot {
            seq,
            trigger: req.trigger,
            file: req.file,
            key_pressed: keyed.then_some(req.at),
            decode_started,
            read_ms,
            first_paint: None,
            full_paint: None,
            error: Some(said.clone()),
            sent: false,
            cache_hit: false,
        });
        if self.picture.is_some() {
            if self.loaded.is_some() {
                self.chrome.texts.bar = chrome::LoadBar::default();
            } else {
                self.chrome.texts.bar.busy = false;
            }
            let note = self.loaded_note.clone();
            self.say(if fell {
                words::fallback(name)
            } else if note.is_empty() {
                words::VIEW_HINT.into()
            } else {
                note
            });
            if !fell {
                self.queue_box(text);
            }
            self.refresh_chrome(false);
            let t = trace::now();
            if let Some(s) = self.shot.as_mut() {
                s.first_paint = Some(t);
                s.full_paint = Some(t);
            }
            self.maybe_send_trace();
            return false;
        }
        // No picture: the "can't open" state (§6.6); the window's name goes
        // back, and before the first frame that state is the first frame.
        self.open_error = Some(said);
        self.chrome.texts.bar = chrome::LoadBar::default();
        self.say(if fell { words::fallback(name) } else { words::VIEW_HINT.into() });
        let t = title(None);
        // SAFETY: our own window; a NUL-terminated title.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(t.as_ptr()));
        }
        self.loaded = Some(Loaded { decode_done: trace::now(), decode_ms: 0.0 });
        if self.frame_made {
            if !fell {
                self.queue_box(text);
            }
            self.refresh_chrome(false);
            let t = trace::now();
            if let Some(s) = self.shot.as_mut() {
                s.first_paint = Some(t);
                s.full_paint = Some(t);
            }
            self.maybe_send_trace();
            return false;
        }
        // `Can't open {name}:\n` + plain_words, shown once the first frame is up.
        if !fell {
            self.pending_boxes.push(text);
        }
        self.first_frame()
    }

    fn take_seq(&mut self) -> u32 {
        self.next_seq += 1;
        self.next_seq
    }

    /// Bytes the picture on screen holds: its frame and its levels.
    fn held_bytes(&self) -> u64 {
        let Some(p) = &self.picture else { return 0 };
        let h = p.store.header();
        let mut n = h.width as u64 * h.height as u64 * 3;
        if let Some(l) = &p.levels {
            // Only what they hold: nothing until wanted (P4-6).
            n += l.bytes();
        }
        n
    }

    /// A picture no longer shown: its load is told to stop (the opener
    /// waits for it before the next open), its level builder too.
    fn retire_picture(&mut self, old: Picture) {
        if let Some(b) = &old.builder {
            b.stop();
        }
        self.opener.retire(&old.store);
    }

    /// Put an opened store on screen (the rest of `_show_opened`): title,
    /// `Loading {name}…`, the bar at 0, the warning, the zoom label, fitted.
    fn show_store(
        &mut self,
        l: opener::Loading,
        token: u64,
        req: Option<Request>,
        decode_started: f64,
        read_ms: f64,
        raw: opener::Raw,
    ) -> bool {
        // A RAW's real decode replaces its preview (§12b): fitted if the view
        // was, else the same centre and zoom scaled by the ratio of the widths.
        let mut keep_view = None;
        if raw != opener::Raw::Real {
            // A tool waiting for the picture replaced is not wanted any more.
            self.tool_wait = None;
        }
        if raw == opener::Raw::Real {
            if let Some(old) = self.picture.as_ref().filter(|p| p.token == token && p.raw == opener::Raw::Preview) {
                if !self.view.fitted {
                    let r = l.store.header().width as f64 / old.store.header().width.max(1) as f64;
                    keep_view = Some(View { zoom: self.view.zoom / r, cx: self.view.cx * r, cy: self.view.cy * r, fitted: false });
                }
            }
        }
        if let Some(old) = self.picture.take() {
            self.retire_picture(old);
        }
        let store = l.store;
        let name = base_name(&store.header().path);
        // The waiting preview goes; the preview read for it lies under the
        // rows still to come (`set_store(store, self.pending_preview, colour)`).
        self.waiting = None;
        let preview = self.pending_preview.take();
        let req = req.unwrap_or(Request { token, trigger: Trigger::Open, file: store.header().path.to_string_lossy().into_owned(), at: trace::now() });
        // The real decode's line: trigger `raw`, timed from the request.
        let req = if raw == opener::Raw::Real { Request { trigger: Trigger::Raw, ..req } } else { req };
        let seq = self.take_seq();
        self.shot = Some(Shot {
            seq,
            trigger: req.trigger,
            file: req.file.clone(),
            key_pressed: (req.trigger != Trigger::Argv).then_some(req.at),
            decode_started,
            read_ms,
            first_paint: None,
            full_paint: None,
            error: None,
            sent: false,
            cache_hit: false,
        });
        if raw == opener::Raw::Real {
            // Asked for at the start (argv): the real line has no key either.
            if let (Some(s), Some(r)) = (self.shot.as_mut(), self.request.as_ref()) {
                s.key_pressed = (r.trigger != Trigger::Argv).then_some(r.at);
            }
        }
        self.resets_seen = store.status().resets();
        self.levels_cleared = 0;
        self.loaded = None;
        self.complete = false;
        self.open_error = None;
        self.fail_text = None;
        if self.frame_made {
            self.scale_ms = 0.0;
        }
        self.picture = Some(Picture {
            store,
            frame: l.frame,
            token,
            times: l.times,
            asked_at: req.at,
            levels: None,
            builder: None,
            levels_tried: false,
            first_look: None,
            section: None,
            colour: l.colour,
            preview,
            preview_asked: false,
            raw,
            real_asked: false,
            real_failed: false,
        });
        self.opener.set_held(self.held_bytes());
        if raw == opener::Raw::Preview {
            // The last picture's Loaded line is not this one's: a failed real
            // decode puts the line back to the hint, not to another file's line.
            self.loaded_note.clear();
        }
        self.say(if raw == opener::Raw::Preview { words::raw_preview_message(&name) } else { words::loading(&name) });
        self.chrome.texts.bar = chrome::LoadBar { visible: true, busy: false, value: 0, phase: 0, still: false };
        let mut now = false;
        if self.frame_made {
            // The title (set at creation for the picture named at start).
            let t = title(Some(&self.picture.as_ref().unwrap().store.header().path));
            // SAFETY: our own window; a NUL-terminated title.
            unsafe {
                let _ = SetWindowTextW(self.hwnd, PCWSTR(t.as_ptr()));
            }
            if let Some(g) = self.geom() {
                self.view = match keep_view {
                    Some(mut v) => {
                        v.clamp(&g);
                        v
                    }
                    None => View::fitted(&g),
                };
            }
            self.empty_text = None;
            self.redraw();
            if self.after_first_done {
                self.start_levels();
            }
            self.start_bands_timer();
            now = true;
        } else if self.first_due {
            // Opened after the 30 ms: the first band makes the first frame.
            self.start_bands_timer();
        }
        self.refresh_chrome(false);
        if self.picture.as_ref().is_some_and(|p| p.times.get().is_some()) {
            // Its load ended before it was shown: its end now.
            // SAFETY: our own window.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_APP_LOADED, WPARAM(token as usize), LPARAM(0));
            }
        }
        now
    }

    /// A load has ended (wParam: its token): for the picture on screen,
    /// `tick`'s end of a load (2081-2104).
    fn on_loaded(&mut self, token: u64) -> bool {
        let Some(p) = &self.picture else { return false };
        if p.token != token || self.loaded.is_some() {
            return false;
        }
        let Some(&(decode_done, decode_ms)) = p.times.get() else { return false };
        self.load_ended(Loaded { decode_done, decode_ms })
    }

    fn load_ended(&mut self, l: Loaded) -> bool {
        if self.picture.as_ref().is_some_and(|p| p.raw == opener::Raw::Preview) {
            return self.preview_ended(l);
        }
        // The bar goes; the line says how it went; a failed read also gets a box.
        if let Some(p) = &self.picture {
            let h = p.store.header();
            let name = base_name(&h.path);
            let st = p.store.status();
            let error = match &self.fail_text {
                Some(t) => Some(Error::internal(t.clone())),
                None => st.error(),
            };
            match error {
                Some(e) => {
                    let path = h.path.clone();
                    // A refusal only the load can find (a GIF's LZW is read
                    // at load, P4-9) goes to the Python app, as the same
                    // refusal at open does (§14); its box only if that fails.
                    let fell =
                        self.fail_text.is_none() && handoff::goes_to_python(&e) && self.start_fallback(&path, &name, &e);
                    self.loaded_note = words::read_failed_line(&name);
                    if fell {
                        self.say(words::fallback(&name));
                    } else {
                        self.say(self.loaded_note.clone());
                        let text = words::read_failed_box(&name, &plain_words(&e, Doing::Read));
                        if self.after_first_done {
                            self.queue_box(text);
                        } else {
                            self.pending_boxes.push(text);
                        }
                    }
                }
                None if !st.cancelled() => {
                    // From the open request (for the picture named at start,
                    // main_entered) to the load's end.
                    let took = (l.decode_done - p.asked_at).max(0.0);
                    let note = words::reduced_note(h.top) + &p.colour.as_ref().map_or_else(String::new, |c| words::converted_note(&c.name));
                    self.loaded_note = words::loaded(h.width as u64, h.height as u64, took, &h.how, &note);
                    self.say(self.loaded_note.clone());
                }
                None => {}
            }
        }
        if self.pending_path.is_none() {
            self.chrome.texts.bar = chrome::LoadBar::default();
        }
        self.loaded = Some(l);
        steps::stamp(steps::Step::Loaded);
        self.note_memory();
        self.stop_bands_timer();
        self.refresh_chrome(false);
        if self.after_first_done {
            // Then, with the picture on screen: its preview for next time,
            // and its neighbours (§3.5 step 5, §9).
            self.write_preview();
            self.start_prefetch();
        }
        if let Some(act) = self.raw_wait.take() {
            // The RAW data is in: what waited for it (§12b).
            self.raw_waits_done += 1;
            self.act(act);
        }
        // C or Ctrl+S pressed while the picture was still coming (§13.1 step 2).
        self.tool_wait_check();
        if !self.frame_made {
            return self.first_frame();
        }
        let changed = self.draw_new_rows();
        self.check_complete();
        if changed.is_none() {
            if self.full_paint_done.is_none() && self.first_paint_done.is_some() {
                self.full_paint_done = self.last_paint;
            }
            if let Some(s) = self.shot.as_mut() {
                if s.full_paint.is_none() && s.first_paint.is_some() {
                    // Every row was on screen already: the last paint that showed rows.
                    s.full_paint = self.last_paint;
                }
            }
        }
        self.present_rows(changed);
        self.maybe_send_trace();
        changed.is_some()
    }

    /// A RAW preview's load has ended (§12b): the line still says the
    /// camera's preview is shown (or what C or Ctrl+S waits for) and the bar
    /// stays busy until the real decode is in; no Loaded line, no cache write.
    fn preview_ended(&mut self, l: Loaded) -> bool {
        self.loaded = Some(l);
        self.chrome.texts.bar = chrome::LoadBar { visible: true, busy: true, value: 0, phase: 0, still: false };
        self.stop_bands_timer();
        self.refresh_chrome(false);
        let first = !self.frame_made && self.first_frame();
        let mut changed = None;
        if !first {
            changed = self.draw_new_rows();
            self.check_complete();
            if changed.is_none() {
                if self.full_paint_done.is_none() && self.first_paint_done.is_some() {
                    self.full_paint_done = self.last_paint;
                }
                if let Some(s) = self.shot.as_mut() {
                    if s.full_paint.is_none() && s.first_paint.is_some() {
                        s.full_paint = self.last_paint;
                    }
                }
            }
            self.present_rows(changed);
            self.maybe_send_trace();
        }
        self.maybe_ask_real();
        first || changed.is_some()
    }

    /// The real decode of the RAW whose preview is on screen starts only
    /// after the preview's first frame (and its load's end): so a CR2's
    /// first frame is made with no COM DLL loaded (§3.2, §12b).
    fn maybe_ask_real(&mut self) {
        let Some(p) = self.picture.as_mut() else { return };
        if p.raw != opener::Raw::Preview || p.real_asked || self.loaded.is_none() {
            return;
        }
        if self.shot.as_ref().is_none_or(|s| s.first_paint.is_none()) {
            return;
        }
        p.real_asked = true;
        let (token, path) = (p.token, p.store.header().path.clone());
        self.opener.want_real(token, path);
    }

    /// `fail_load` (test only): the current load's error is an Internal
    /// error with `text`; a load that has ended already ends again with it
    /// (the Python test's `store.error = ...; win.loading = True; win.tick()`).
    fn fail_load(&mut self, text: String) {
        self.fail_text = Some(text);
        if let (Some(l), true) = (self.loaded, self.picture.is_some()) {
            self.load_ended(l);
        }
    }

    /// A message box: in test mode its text is recorded (the test's
    /// `boxes`), else it is shown by the window procedure once the handler is done.
    fn queue_box(&mut self, text: String) {
        if self.test_mode {
            self.boxes.push((text, trace::now()));
        } else {
            self.late_boxes.push(text);
        }
    }

    /// Present canvas rows `y0..y1` drawn anew. Under Remote Desktop at most
    /// every 33 ms (§12a): rows that come sooner are held and presented by
    /// `CAP_TIMER` once the 33 ms are over.
    fn present_rows(&mut self, changed: Option<(i32, i32)>) {
        let Some((y0, y1)) = changed else { return };
        if !self.remote.on {
            self.rows_now(y0, y1);
            return;
        }
        let (a, b) = self.held_rows.map_or((y0, y1), |(a, b)| (a.min(y0), b.max(y1)));
        self.held_rows = Some((a, b));
        self.flush_rows();
    }

    /// The rows held back by the 33 ms rule, presented now if the 33 ms
    /// since the last rows are over, else `CAP_TIMER` is set for the rest
    /// (a timer may come a little early: it looks again). True when presented.
    fn flush_rows(&mut self) -> bool {
        let Some((y0, y1)) = self.held_rows else { return false };
        let since = self.rows_presented.map_or(f64::INFINITY, |t| t.elapsed().as_secs_f64() * 1e3);
        if since < remote::PRESENT_MS {
            if !self.cap_timer {
                self.cap_timer = true;
                let wait = (remote::PRESENT_MS - since).ceil().max(1.0) as u32;
                // SAFETY: our own window.
                unsafe { SetTimer(Some(self.hwnd), CAP_TIMER, wait, None) };
            }
            return false;
        }
        self.held_rows = None;
        self.rows_now(y0, y1);
        true
    }

    fn rows_now(&mut self, y0: i32, y1: i32) {
        let c = self.layout.canvas;
        self.invalidate(Some(RECT { left: c.x, top: y0, right: c.x + c.w, bottom: y1 }));
        self.rows_presented = Some(Instant::now());
        if self.test_mode && self.row_presents.len() < 10_000 {
            self.row_presents.push(trace::now());
        }
    }

    fn on_timer(&mut self, id: usize) -> bool {
        match id {
            FIRST_TIMER => {
                // SAFETY: our own window.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), FIRST_TIMER);
                }
                self.first_due = true;
                if self.frame_made || self.picture.is_none() {
                    // Not opened yet: the open starts the band watch (on_opened).
                    return false;
                }
                if self.any_look_in() {
                    self.start_bands_timer();
                    return self.first_frame();
                }
                // Nothing in yet: the first band makes the first frame.
                self.start_bands_timer();
                false
            }
            BANDS_TIMER => {
                if self.picture.is_none() {
                    self.stop_bands_timer();
                    return false;
                }
                if !self.frame_made {
                    return self.any_look_in() && self.first_frame();
                }
                if self.remote.on {
                    // Progressive steps at most every 33 ms (§12a).
                    if self.last_tick.is_some_and(|t| t.elapsed().as_secs_f64() * 1e3 < remote::PRESENT_MS) {
                        return false;
                    }
                    self.last_tick = Some(Instant::now());
                }
                let changed = self.draw_new_rows();
                // `tick` while loading: the bar's value, the warning.
                self.refresh_chrome(false);
                if changed.is_some() {
                    self.present_rows(changed);
                    return true;
                }
                false
            }
            REST_TIMER => {
                self.rest_timer = false;
                // SAFETY: our own window.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), REST_TIMER);
                }
                self.rest_arrows();
                false
            }
            FADE_TIMER => {
                self.fade_tick();
                false
            }
            BUSY_TIMER => {
                self.chrome.texts.bar.phase = self.chrome.texts.bar.phase.wrapping_add(1);
                self.refresh_chrome(false);
                false
            }
            WATCH_TIMER => {
                self.watch_top();
                false
            }
            SLIDE_TIMER => {
                self.slide_tick();
                false
            }
            ACTIVATE_TIMER => {
                // SAFETY: our own window.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), ACTIVATE_TIMER);
                }
                self.activate();
                false
            }
            UNCLOAK_TIMER => {
                // SAFETY: our own window.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), UNCLOAK_TIMER);
                }
                if self.cloaked {
                    self.cloaked = false;
                    startup::cloak(self.hwnd, false);
                }
                false
            }
            CAP_TIMER => {
                self.cap_timer = false;
                // SAFETY: our own window.
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), CAP_TIMER);
                }
                let presented = self.flush_rows();
                self.maybe_send_trace();
                presented
            }
            _ => false,
        }
    }

    /// Show variant b (P4-5): the window, shown without activation, is
    /// activated (once): the process was started by the foreground one, so
    /// it may take the foreground (`SetForegroundWindow`'s rules).
    fn activate(&mut self) {
        if !self.activate_pending {
            return;
        }
        self.activate_pending = false;
        // SAFETY: our own window.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), ACTIVATE_TIMER);
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(self.hwnd);
        }
    }

    fn on_size(&mut self) -> bool {
        if !self.frame_made {
            return false;
        }
        let (w, h) = render::client_size(self.hwnd);
        if w == 0 || h == 0 {
            return false;
        }
        if self.buf.as_ref().is_some_and(|b| (b.w, b.h) == (w, h)) && self.layout == self.layout_for(w, h) {
            return false;
        }
        if !self.new_buffer() {
            return false;
        }
        if self.waiting.is_some() {
            self.draw_waiting();
        }
        self.draw_new_rows();
        self.invalidate(None);
        // The cache's views are made again for this canvas (§9).
        self.cache.set_canvas(self.cache_canvas());
        true
    }

    fn paint(&mut self) {
        let hwnd = self.hwnd;
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: our own window, in WM_PAINT.
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        let overlays = self.overlays();
        let presented = match (&self.buf, self.frame_made) {
            (Some(buf), true) => {
                let r = ps.rcPaint;
                if overlays.is_empty() {
                    buf.present(hdc, r.left, r.top, r.right, r.bottom);
                } else {
                    // The canvas around the arrows, then each arrow over a
                    // copy of what is beneath it: no pixel is handed over twice.
                    // SAFETY: the paint DC.
                    unsafe {
                        let saved = SaveDC(hdc);
                        for (a, _) in &overlays {
                            ExcludeClipRect(hdc, a.x, a.y, a.x + a.w, a.y + a.h);
                        }
                        buf.present(hdc, r.left, r.top, r.right, r.bottom);
                        let _ = RestoreDC(hdc, saved);
                    }
                    for (a, px) in &overlays {
                        render::present_pixels(hdc, *a, px);
                    }
                }
                true
            }
            _ => {
                // Before the first frame: the strips and the canvas, no text.
                let (w, h) = render::client_size(hwnd);
                let l = Layout::new(w, h, self.dpi());
                let r = |r: Rect| RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h };
                // SAFETY: the paint DC and our brushes.
                unsafe {
                    FillRect(hdc, &r(l.toolbar), self.window_brush);
                    FillRect(hdc, &r(l.canvas), self.canvas_brush);
                    FillRect(hdc, &r(l.status), self.window_brush);
                }
                false
            }
        };
        // SAFETY: no arguments.
        unsafe {
            let _ = GdiFlush();
        }
        let painted = trace::now();
        // SAFETY: the BeginPaint above.
        unsafe {
            let _ = EndPaint(hwnd, &ps);
        }
        if !presented {
            return;
        }
        let paints = first::PAINTS.fetch_add(1, Ordering::AcqRel) + 1;
        self.last_paint = Some(painted);
        if self.cloaked {
            // Lost-paint variant b (P4-5): the window appears with its first frame.
            self.cloaked = false;
            startup::cloak(hwnd, false);
        }
        if self.activate_pending {
            // Show variant b (P4-5): activated once the first frame is up.
            // SAFETY: our own window.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_ACTIVATE, WPARAM(0), LPARAM(0));
            }
        }
        if self.first_paint_done.is_none() {
            self.first_paint_done = Some(painted);
            steps::stamp(steps::Step::FirstPaint);
            if self.test_mode {
                self.modules = Some(loaded_modules());
            }
            // SAFETY: our own window.
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_AFTER_FIRST, WPARAM(0), LPARAM(0));
            }
        }
        // The lost-paint fix (§3.4, PHASE4_DESIGN 3.7): once per window,
        // after the first picture paint, wait off-thread for the next
        // composition, then repaint the kept back buffer. With
        // `Lost::Present` (the default since FIX 1) the buffer is also
        // presented again every `first::PRESENT_TICK` until that
        // composition: a paint made while another process's first read of
        // this window's surface is blocked (the bench's `GetDC` + `BitBlt`,
        // 15 to 30 ms after the show) is dropped by Windows, so the
        // picture is put back as soon as the read lets go, not one
        // composition after `DwmFlush` returns.
        if !self.repaint_asked {
            self.repaint_asked = true;
            let h = hwnd.0 as isize;
            // Test mode (P4-5): what was presented, to be compared with the
            // screen at the next composition, before the repaint.
            let check = if self.test_mode { self.buf.as_ref().map(|b| (self.layout.canvas, b.copy_rect(self.layout.canvas))) } else { None };
            let composed = Arc::new(AtomicBool::new(false));
            if first::lost_variant() == first::Lost::Present {
                let c = composed.clone();
                if std::thread::Builder::new()
                    .name("present".into())
                    .spawn(move || first::present_until(&c, || post(h, WM_APP_REPAINT)))
                    .is_ok()
                {
                    steps::spawned();
                }
            }
            if std::thread::Builder::new()
                .name("repaint".into())
                .spawn(move || {
                    let _ = startup::dwm_flush();
                    composed.store(true, Ordering::Release);
                    if let Some((c, want)) = check {
                        first::check_screen(h, c, &want, painted, paints);
                    }
                    post(h, WM_APP_REPAINT);
                })
                .is_ok()
            {
                steps::spawned();
            }
        }
        // (Rows held back by the 33 ms rule are not on screen yet.)
        let complete = self.complete && self.held_rows.is_none();
        if complete && self.full_paint_done.is_none() {
            self.full_paint_done = Some(painted);
        }
        // The picture's own line (§3.6): its first paint with rows drawn, and
        // the paint once all of it is drawn.
        let rows = self.drawn.iter().any(|d| d.load(Ordering::Relaxed));
        let error = self.picture.is_none();
        if let Some(s) = self.shot.as_mut() {
            if s.first_paint.is_none() && (rows || complete || error) {
                s.first_paint = Some(painted);
                if let Some(t) = self.tracer.as_mut() {
                    t.painted(s.seq);
                }
            }
            if complete && s.full_paint.is_none() && s.first_paint.is_some() {
                s.full_paint = Some(painted);
            }
        }
        self.maybe_send_trace();
        self.maybe_ask_real();
    }

    /// §3.5 after the first frame (what exists so far): text, the levels,
    /// drag and drop, the test pipe, then the boxes waiting (shown by the
    /// window procedure outside the handler: their modal loop paints this window).
    fn after_first(&mut self) {
        steps::stamp(steps::Step::AfterFirstBegin);
        // 1. Fonts and text: the toolbar, the status bar, the empty canvas.
        self.text_ready = true;
        self.after_first_done = true;
        self.draw_empty_canvas();
        self.refresh_chrome(true);
        if self.empty_text.is_some() {
            self.invalidate(Some(self.canvas_rect()));
        }
        self.start_levels();
        // The preview cache: the picture named at start, read now if it is
        // still coming (never before the first frame, §3.2), or written.
        if let Some(path) = self.pending_path.clone() {
            if let Some(r) = &self.request {
                self.read_preview(r.token, path);
            }
        } else if let Some(p) = &self.picture {
            if self.loaded.is_none() {
                self.read_preview(p.token, p.store.header().path.clone());
            }
        }
        if self.loaded.is_some() {
            self.write_preview();
            self.start_prefetch();
        }
        // 3. Drag and drop (lazy shell32).
        self.drop_on = input::accept_files(self.hwnd);
        // The taskbar's relaunch properties and ID, and the window icon (§6.10).
        let t = taskbar::identify(self.hwnd);
        if let Some(icon) = &t.icon {
            // SAFETY: our own window.
            let dpi = unsafe { GetDpiForWindow(self.hwnd) };
            self.icons = taskbar::set_icon(self.hwnd, icon, dpi, self.icons);
        }
        self.taskbar = Some(t);
        if self.test_mode && !self.pipe {
            self.pipe = testctl::start(self.hwnd);
        }
        for text in std::mem::take(&mut self.pending_boxes) {
            self.queue_box(text);
        }
        self.note_memory();
        steps::stamp(steps::Step::AfterFirstEnd);
    }

    /// `WM_CLOSE` (§10.1): window.ini gets the window's normal rectangle and
    /// maximised state, except in full screen (as Python's `closeEvent`) and
    /// under `DFV_TEST_SIZE` (a test's window is not the user's place).
    fn save_place(&mut self) {
        if self.full.is_some() || self.test_size.is_some() {
            return;
        }
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // SAFETY: our own window; a WINDOWPLACEMENT to fill.
        if unsafe { GetWindowPlacement(self.hwnd, &mut wp) }.is_err() {
            return;
        }
        // SAFETY: our own window.
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let _ = placement::write(&placement::from_placement(&wp, dpi));
    }

    /// The test pipe's `taskbar`: the HRESULTs of §6.10's step and its values.
    fn taskbar_json(&self) -> String {
        use crate::json::{opt_str, str as js, Obj};
        let Some(t) = &self.taskbar else { return "null".into() };
        let hr = |h: Option<i32>| h.map_or_else(|| "null".into(), |h| h.to_string());
        let mut o = Obj::new();
        o.put("first_hr", hr(t.first_hr))
            .put("coinit", hr(t.coinit))
            .put("hr", hr(t.hr))
            .put("set", format!("[{}]", t.set.iter().map(|h| h.to_string()).collect::<Vec<_>>().join(",")))
            .put("commit", hr(t.commit))
            .put("values", format!("[{}]", t.values.iter().map(|v| js(v)).collect::<Vec<_>>().join(",")))
            .put("icon", opt_str(t.icon.as_ref().map(|p| p.to_string_lossy().into_owned()).as_deref()));
        o.line()
    }

    fn window_title(&self) -> String {
        let mut buf = [0u16; 1024];
        // SAFETY: our own window and a buffer to write into.
        let n = unsafe { GetWindowTextW(self.hwnd, &mut buf) }.max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }

    /// One test-pipe request, answered on the window's thread (§15.1).
    fn test_op(&mut self, op: &testctl::Op) -> String {
        use crate::json::{opt_str, str as js, Obj};
        use testctl::{num, rect_json, str_list, Op};
        let c = self.layout.canvas;
        let rect = |r: Rect| rect_json(r.x, r.y, r.w, r.h);
        match op {
            Op::State => {
                let mut o = Obj::new();
                o.put("pid", std::process::id().to_string());
                let store = match &self.picture {
                    Some(p) => {
                        let h = p.store.header();
                        let st = p.store.status();
                        let mut s = Obj::new();
                        s.put("path", js(&h.path.to_string_lossy()))
                            .put("width", h.width.to_string())
                            .put("height", h.height.to_string())
                            .put("how", js(&h.how))
                            .put("warning", opt_str(st.warning().as_deref()))
                            .put("error", opt_str(st.error().map(|e| plain_words(&e, Doing::Read)).as_deref()))
                            .put("top", h.top.to_string())
                            .put("held", format!("[{},{}]", p.frame.width(), p.frame.height()))
                            .put(
                                "region",
                                self.regions
                                    .have
                                    .as_ref()
                                    .filter(|_| self.regions.token() == p.token)
                                    .map_or_else(|| "null".into(), |r| format!("[{},{},{},{}]", r.span.x0, r.span.y0, r.span.x1, r.span.y1)),
                            )
                            .put("region_asked", self.regions.asked().is_some().to_string())
                            .put("region_cant", self.regions.cant().to_string())
                            .put("region_failed", opt_str(self.regions.failed.as_deref()))
                            .put("region_drawn", self.region_drawn.to_string())
                            .put("region_reads", region::READS.load(Ordering::Relaxed).to_string())
                            .put("done", st.done().to_string())
                            .put("version", st.version().to_string())
                            .put("bands", st.bands().to_string())
                            .put("bands_left", st.bands_left().to_string())
                            .put("bands_done", js(&(0..st.bands()).filter(|&b| st.band_done(b)).map(|b| b.to_string()).collect::<Vec<_>>().join(",")))
                            .put("first_pass_in", st.first_pass_in().to_string())
                            .put("grey", h.grey.to_string())
                            .put(
                                "profile",
                                opt_str(dfv_engine::colour::profile_name(h.icc.as_deref()).ok().flatten().as_deref()),
                            );
                        s.line()
                    }
                    None => "null".into(),
                };
                let (cw, ch) = render::client_size(self.hwnd);
                let boxes: Vec<&str> = self.boxes.iter().map(|(t, _)| t.as_str()).collect();
                let at: Vec<String> = self.boxes.iter().map(|(_, t)| num(*t)).collect();
                let time = |t: Option<f64>| t.map_or_else(|| "null".into(), num);
                o.put("store", store)
                    .put("open_error", opt_str(self.open_error.as_deref()))
                    .put(
                        "loading",
                        // A RAW preview's picture is still coming (its real decode, §12b).
                        self.picture
                            .as_ref()
                            .is_some_and(|p| self.loaded.is_none() || (p.raw == opener::Raw::Preview && !p.real_failed))
                            .to_string(),
                    )
                    .put("zoom", num(self.view.zoom))
                    .put("cx", num(self.view.cx))
                    .put("cy", num(self.view.cy))
                    .put("fitted", self.view.fitted.to_string())
                    .put("canvas", rect(c))
                    .put("toolbar", rect(self.layout.toolbar))
                    .put("status", rect(self.layout.status))
                    .put("client", format!("[{cw},{ch}]"))
                    .put("dpi", self.dpi().to_string())
                    .put("title", js(&self.window_title()))
                    .put("frame_made", self.frame_made.to_string())
                    .put("first_by", js(if self.first_adopted { "thread" } else { "window" }))
                    .put("first_miss", js(self.first_miss))
                    .put("show_variant", js(&first::variant_name()))
                    .put("first_on_screen", first::check_json())
                    .put("activate_pending", self.activate_pending.to_string())
                    .put("cloaked", self.cloaked.to_string())
                    .put("complete", self.complete.to_string())
                    .put("window_shown", num(self.startup.window_shown))
                    .put("first_paint_done", time(self.first_paint_done))
                    .put("full_paint_done", time(self.full_paint_done))
                    .put("test_size", self.test_size.map_or_else(|| "null".into(), |(w, h)| format!("[{w},{h}]")))
                    .put("boxes", str_list(boxes))
                    .put("boxes_at", format!("[{}]", at.join(",")));
                // The view's drawing (P3-3).
                let levels = self.picture.as_ref().and_then(|p| p.levels.as_ref());
                let k = self.level();
                let t = self.view.zoom * (1u64 << k) as f64;
                let filter = match render::filter_for(t) {
                    render::Filter::Box => "box",
                    render::Filter::Bilinear => "bilinear",
                    render::Filter::Nearest => "nearest",
                };
                let pans: Vec<String> = self.pan_log.iter().map(|(a, b)| format!("[{},{}]", num(*a), num(*b))).collect();
                let drawn = self.drawn.iter().filter(|d| d.load(Ordering::Relaxed)).count();
                o.put("level", k.to_string())
                    .put("deepest", self.picture.as_ref().map_or(0, |p| p.store.header().deepest).to_string())
                    .put("levels_built", levels.map_or(0, |l| l.built()).to_string())
                    .put("levels_units", levels.map_or(0, |l| l.units()).to_string())
                    .put("filter", js(filter))
                    .put("progress", num(self.picture.as_ref().map_or(0.0, |p| p.store.status().progress())))
                    .put("drawn_rows", drawn.to_string())
                    .put("dragging", self.drag.is_some().to_string())
                    .put("full_draws", self.full_draws.to_string())
                    .put("shifts", self.shifts.to_string())
                    .put("fallback_rows", self.fallback_rows.to_string())
                    .put("fallback_now", self.fallback.iter().filter(|f| **f).count().to_string())
                    .put("pan_log", format!("[{}]", pans.join(",")));
                // The strips (P3-4).
                let ch = &self.chrome;
                let t = &ch.texts;
                let opt_rect = |r: Option<Rect>| r.map_or_else(|| "null".into(), rect);
                let buttons: Vec<String> = words::TOOLBAR
                    .iter()
                    .enumerate()
                    .map(|(i, tool)| {
                        let mut b = Obj::new();
                        b.put("text", opt_str(tool.text))
                            .put("shown", opt_str(tool.text.map(words::shown)))
                            .put("tip", js(tool.tip))
                            .put("keys", str_list(tool.keys.iter().copied()))
                            .put("checkable", tool.checkable.to_string())
                            .put("rect", opt_rect(ch.buttons.get(i).copied()))
                            .put("hot", (t.hot == Some(i)).to_string())
                            .put("down", (t.down == Some(i)).to_string());
                        b.line()
                    })
                    .collect();
                let mut bar = Obj::new();
                bar.put("visible", t.bar.visible.to_string())
                    .put("busy", t.bar.busy.to_string())
                    .put("value", t.bar.value.to_string())
                    .put("rect", opt_rect(ch.status.bar));
                let mut rects = Obj::new();
                rects
                    .put("warn", opt_rect(ch.status.warn))
                    .put("msg", rect(ch.status.msg))
                    .put("bar", opt_rect(ch.status.bar))
                    .put("pixel", rect(ch.status.pixel))
                    .put("zoom", rect(ch.status.zoom));
                o.put("text_ready", self.text_ready.to_string())
                    .put("font", ch.font.as_ref().map_or_else(|| "null".into(), |f| format!("{{\"face\":{},\"points\":{},\"dpi\":{},\"lf_height\":{}}}", js(text::FACE), text::POINTS, f.dpi, text::lf_height(f.dpi))))
                    .put("msg", js(&t.msg))
                    .put("msg_shown", js(&ch.msg_shown))
                    .put("msg_tip", js(&chrome::tip_text(ch, chrome::TIP_MSG)))
                    .put("warn", js(&t.warn))
                    .put("warn_visible", ch.status.warn.is_some().to_string())
                    .put("warn_shown", js(&ch.warn_shown))
                    .put("warn_tip", js(&chrome::tip_text(ch, chrome::TIP_WARN)))
                    .put("pixel", js(&t.pixel))
                    .put("hovers", self.hovers.to_string())
                    .put("zoom_label", js(&t.zoom))
                    .put("load_bar", bar.line())
                    .put("status_rects", rects.line())
                    .put("buttons", format!("[{}]", buttons.join(",")))
                    .put("maximised", ch.maximised.to_string())
                    .put("tooltips", ch.tips.is_some().to_string())
                    .put("comctl32", lazy::COMCTL32.loaded().to_string())
                    .put("empty_text", opt_rect(self.empty_text));
                // Opening and paging (P3-5).
                let path_js = |p: &Option<PathBuf>| opt_str(p.as_ref().map(|p| p.to_string_lossy().into_owned()).as_deref());
                let n = self.opener.counts();
                let mut op = Obj::new();
                op.put("opens", n.opens.to_string())
                    .put("made", n.made.to_string())
                    .put("most_at_once", n.most.to_string())
                    .put("problems", str_list(n.problems.iter().map(|s| s.as_str())))
                    .put("running", n.running.to_string())
                    .put("retiring", n.retiring.to_string())
                    .put("hold", n.hold.to_string())
                    .put("hold_raw", n.hold_raw.to_string())
                    .put("wanted", n.wanted.to_string())
                    .put("token", self.opener.token().to_string());
                let rects = self.arrow_rects();
                let arrows: Vec<String> = (0..2)
                    .map(|i| {
                        let a = &self.arrows[i];
                        let mut b = Obj::new();
                        b.put("step", a.step.to_string())
                            .put("visible", a.visible.to_string())
                            .put("opacity", num(a.opacity))
                            .put("rect", rect(rects[i]))
                            .put("hot", (self.arrow_hot == Some(i)).to_string())
                            .put("down", (self.arrow_down == Some(i)).to_string())
                            .put("tip", js(if a.step > 0 { words::ARROW_NEXT_TIP } else { words::ARROW_PREV_TIP }));
                        b.line()
                    })
                    .collect();
                o.put("pending_path", path_js(&self.pending_path))
                    .put("paging_from", path_js(&self.paging_from))
                    .put("loaded_note", js(&self.loaded_note))
                    .put("cancelled", self.picture.as_ref().is_some_and(|p| p.store.status().cancelled()).to_string())
                    .put("opener", op.line())
                    .put("arrows", format!("[{}]", arrows.join(",")))
                    .put("arrow_tips", format!("[{}]", self.chrome.arrow_tips.iter().map(|r| rect(*r)).collect::<Vec<_>>().join(",")))
                    .put("ole32", lazy::OLE32.loaded().to_string())
                    .put("shell32", lazy::SHELL32.loaded().to_string())
                    .put("drop", self.drop_on.to_string())
                    .put("taskbar", self.taskbar_json())
                    .put("icons", format!("[{},{}]", self.icons[0], self.icons[1]))
                    .put("trigger", opt_str(self.shot.as_ref().map(|s| s.trigger.name())))
                    .put("seq", self.shot.as_ref().map_or(0, |s| s.seq).to_string());
                // Colour and the preview cache (P3-6).
                let colour = match self.screen() {
                    Some(s) => {
                        let mut c = Obj::new();
                        c.put("means", js(s.means.name())).put("note", js(&s.note())).put("name", js(&s.name));
                        c.line()
                    }
                    None => "null".into(),
                };
                let size = |p: &Option<Arc<previews::Preview>>| p.as_ref().map_or_else(|| "null".into(), |p| format!("[{},{}]", p.w, p.h));
                o.put("colour", colour)
                    .put("colour_override", self.colour_override.is_some().to_string())
                    .put("waiting_preview", size(&self.waiting))
                    .put("pending_preview", size(&self.pending_preview))
                    .put("preview", size(&self.picture.as_ref().and_then(|p| p.preview.clone())))
                    .put("preview_rows", self.preview_rows.iter().filter(|r| **r).count().to_string())
                    .put("filled_rows", self.filled_rows().to_string())
                    .put("spread", self.picture.as_ref().is_some_and(|p| p.store.status().spread()).to_string())
                    .put("coarse", self.picture.as_ref().is_some_and(|p| p.store.status().coarse().is_some()).to_string())
                    .put("coarse_drawn", self.picture.as_ref().is_some_and(|p| self.coarse_for == Some(p.token)).to_string())
                    .put("preview_reads", PREVIEW_READS.load(Ordering::Relaxed).to_string())
                    .put("preview_writes", PREVIEW_WRITES.load(Ordering::Relaxed).to_string())
                    .put("preview_touches", PREVIEW_TOUCHES.load(Ordering::Relaxed).to_string())
                    .put("preview_skips", PREVIEW_SKIPS.load(Ordering::Relaxed).to_string())
                    .put("preview_asked", self.picture.as_ref().is_some_and(|p| p.preview_asked).to_string())
                    .put("cache_dir", js(&previews::cache_dir().to_string_lossy()));
                // The RAW preview (P3-9).
                let raw = match self.picture.as_ref().map(|p| p.raw) {
                    Some(opener::Raw::Preview) => "preview",
                    Some(opener::Raw::Real) => "real",
                    _ => "none",
                };
                o.put("preview_tag", self.chrome.texts.chip.to_string())
                    .put("raw", js(raw))
                    .put("real_asked", self.picture.as_ref().is_some_and(|p| p.real_asked).to_string())
                    .put("raw_wait", opt_str(self.raw_wait.map(|a| if a == words::Act::Crop { "crop" } else { "save_as" })))
                    .put("raw_waits_done", self.raw_waits_done.to_string())
                    .put("handoff", self.handoff_json());
                // Full screen, Remote Desktop, DPI changes (P3-7).
                let b = &self.bar;
                let items: Vec<String> = b
                    .items
                    .iter()
                    .enumerate()
                    .map(|(i, r)| {
                        let mut e = Obj::new();
                        e.put("text", opt_str(fullscreen::entry_text(i)))
                            .put("shown", opt_str(fullscreen::entry_shown(i)))
                            .put("tip", js(fullscreen::entry_tip(i)))
                            .put("rect", rect(*r))
                            .put("hot", (b.hot == Some(i)).to_string())
                            .put("down", (b.down == Some(i)).to_string());
                        e.line()
                    })
                    .collect();
                let mut bar = Obj::new();
                bar.put("built", b.built.to_string())
                    .put("visible", b.visible.to_string())
                    .put("y", b.y.to_string())
                    .put("width", b.w.to_string())
                    .put("height", b.h.to_string())
                    .put("dpi", b.dpi.to_string())
                    .put("down", b.down().to_string())
                    .put("sliding", b.sliding().to_string())
                    .put("buttons", format!("[{}]", items.join(",")))
                    .put("ys", format!("[{}]", b.ys.iter().map(|y| y.to_string()).collect::<Vec<_>>().join(",")))
                    .put("tips", format!("[{}]", self.chrome.bar_tips.iter().map(|r| rect(*r)).collect::<Vec<_>>().join(",")));
                let presents: Vec<String> = self.row_presents.iter().map(|t| num(*t)).collect();
                o.put("full_screen", self.full.is_some().to_string())
                    .put("bar", bar.line())
                    .put("toolbar_visible", (self.full.is_none() && self.layout.toolbar.h > 0).to_string())
                    .put("status_visible", (self.full.is_none() && self.layout.status.h > 0).to_string())
                    .put("watching", self.watch_timer.to_string())
                    .put("foreground", self.is_foreground().to_string())
                    .put("remote", self.remote.on.to_string())
                    .put("remote_forced", self.remote.forced.to_string())
                    .put("remote_checks", self.remote.checks.to_string())
                    .put("scrolls", self.scrolls.to_string())
                    .put("row_presents", format!("[{}]", presents.join(",")))
                    .put("busy_timer", self.busy_timer.to_string())
                    .put("fade_timer", self.fade_timer.to_string())
                    .put("dpi_seen", self.dpi_seen.map_or_else(|| "null".into(), |d| d.to_string()))
                    .put("dpi_changes", self.dpi_changes.to_string());
                o.line()
            }
            Op::Foreground { on } => {
                self.foreground_override = *on;
                "{\"ok\":true}".into()
            }
            Op::PreviewName { path } => {
                let p = std::path::Path::new(path);
                let mut o = Obj::new();
                match (previews::cache_path(p), previews::cache_key(p)) {
                    (Ok(c), Ok(k)) => o.put("path", js(&c.to_string_lossy())).put("key", js(&k)),
                    (Err(e), _) | (_, Err(e)) => o.put("path", "null".into()).put("refused", js(&e.to_string())),
                };
                o.line()
            }
            Op::Colour { mode } => {
                self.colour_override = match mode.as_str() {
                    "none" => Some(None),
                    "identity" => Some(Some(colour::Screen::identity())),
                    _ => None,
                };
                self.redraw();
                // SAFETY: our own window.
                unsafe {
                    let _ = UpdateWindow(self.hwnd);
                }
                "{\"ok\":true}".into()
            }
            Op::SetView { fit, zoom, pan } => {
                let (fit, zoom, pan) = (*fit, *zoom, *pan);
                self.change_view(|v, g| {
                    if fit {
                        *v = View::fitted(g);
                    }
                    if let Some(z) = zoom {
                        v.set_zoom(z, None, g);
                    }
                    if pan != (0.0, 0.0) {
                        v.pan_by(pan.0, pan.1, g);
                    }
                });
                // SAFETY: our own window.
                unsafe {
                    let _ = UpdateWindow(self.hwnd);
                }
                "{\"ok\":true}".into()
            }
            Op::ColourTime { w, h, reps } => {
                let Some(screen) = self.screen() else { return "{\"error\":\"no conversion for this picture\"}".into() };
                let (w, h) = (*w as usize, *h as usize);
                let mut px = vec![0u8; w * h * 4];
                let mut seed = 1u32;
                for b in px.iter_mut() {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    *b = (seed >> 16) as u8;
                }
                let stride = w * 4;
                let rows = 8;
                let chunks = h.div_ceil(rows);
                let workers = dfv_engine::worker_count().clamp(1, chunks.max(1));
                let time_pool = |px: &mut [u8]| {
                    let base = px.as_mut_ptr() as usize;
                    let next = std::sync::atomic::AtomicUsize::new(0);
                    let s: &colour::Screen = &screen;
                    let work = || loop {
                        let c = next.fetch_add(1, Ordering::Relaxed);
                        if c >= chunks {
                            break;
                        }
                        for y in c * rows..((c + 1) * rows).min(h) {
                            // SAFETY: each row is handed out once, inside the buffer.
                            let row = unsafe { std::slice::from_raw_parts_mut((base + y * stride) as *mut u8, stride) };
                            s.bgrx(row);
                        }
                    };
                    let t = Instant::now();
                    dfv_core::api::pool_for(workers - 1).in_place_scope(|sc| {
                        for _ in 1..workers {
                            sc.spawn(|_| work());
                        }
                        work();
                    });
                    t.elapsed().as_secs_f64() * 1e3
                };
                let pool: Vec<String> = (0..*reps).map(|_| num(time_pool(&mut px))).collect();
                let t = Instant::now();
                screen.bgrx(&mut px);
                let one = t.elapsed().as_secs_f64() * 1e3;
                format!(
                    "{{\"w\":{w},\"h\":{h},\"workers\":{workers},\"pool_ms\":[{}],\"one_thread_ms\":{},\"means\":{}}}",
                    pool.join(","),
                    num(one),
                    js(screen.means.name())
                )
            }
            Op::Words => {
                let mut o = Obj::new();
                for (k, v) in words::samples() {
                    o.put(k, js(&v));
                }
                let zooms: Vec<String> = words::ZOOM_SAMPLES.iter().map(|(k, z)| format!("[{},{}]", js(k), num(*z))).collect();
                o.put("zoom_samples", format!("[{}]", zooms.join(",")));
                o.line()
            }
            Op::ClearPanLog => {
                self.pan_log.clear();
                "{\"ok\":true}".into()
            }
            Op::Open { path, trigger } => {
                let t = match trigger.as_str() {
                    "drop" => Trigger::Drop,
                    "key" => Trigger::Key,
                    "arrow" => Trigger::Arrow,
                    _ => Trigger::Open,
                };
                self.open_path(PathBuf::from(path), t);
                "{\"ok\":true}".into()
            }
            Op::Section { make } => self.section_json(*make),
            Op::Memory => self.memory_json(),
            Op::Modifiers { ctrl } => {
                self.ctrl_override = *ctrl;
                "{\"ok\":true}".into()
            }
            Op::Cache => {
                let r = self.cache.report();
                let st = &r.stats;
                let entries: Vec<String> = r
                    .entries
                    .iter()
                    .map(|(path, bytes, view)| {
                        let mut e = Obj::new();
                        e.put("path", js(path))
                            .put("bytes", bytes.to_string())
                            .put("view", view.map_or_else(|| "null".into(), |c| format!("[{},{},{}]", c.w, c.h, c.dpi)));
                        e.line()
                    })
                    .collect();
                let mut o = Obj::new();
                o.put("on", r.on.to_string())
                    .put("running", r.running.to_string())
                    .put("current", opt_str(r.current.as_deref()))
                    .put("entries", format!("[{}]", entries.join(",")))
                    .put("count", r.entries.len().to_string())
                    .put("bytes", r.bytes.to_string())
                    .put("inflight", opt_str(r.inflight.as_ref().map(|(p, _)| p.as_str())))
                    .put("decoding", r.inflight.as_ref().is_some_and(|(_, d)| *d).to_string())
                    .put("limit", st.limit.to_string())
                    .put("available", dfv_engine::available_ram().to_string())
                    .put("max_pictures", cache::MAX_PICTURES.to_string())
                    .put("ram_part", cache::RAM_PART.to_string())
                    .put("workers", cache::workers().to_string())
                    .put("weak", r.weak.to_string())
                    .put("only", r.only.map_or_else(|| "null".into(), |s| s.to_string()))
                    .put("background", r.background.to_string())
                    .put("usable_cpus", dfv_engine::budget::usable_cpus().map_or_else(|| "null".into(), |n| n.to_string()))
                    .put("size_skipped", st.size_skipped.to_string())
                    .put("weak_skipped", st.weak_skipped.to_string())
                    .put("made", st.made.to_string())
                    .put("hits", st.hits.to_string())
                    .put("drops", st.drops.to_string())
                    .put("over_budget", st.over_budget.to_string())
                    .put("kinds_skipped", st.kinds_skipped.to_string())
                    .put("refused", st.refused.to_string())
                    .put("cancelled", st.cancelled.to_string())
                    .put("remade", st.remade.to_string())
                    .put("stale", st.stale.to_string())
                    .put("peak_count", st.peak_count.to_string())
                    .put("peak_bytes", st.peak_bytes.to_string())
                    .put("violations", st.violations.to_string())
                    .put("alloc_failures", st.alloc_failures.to_string())
                    .put("canvas", format!("[{},{},{}]", self.cache_canvas().w, self.cache_canvas().h, self.cache_canvas().dpi));
                o.line()
            }
            Op::Prefetch { keep_running, delay_ms, reset } => {
                if let Some(k) = keep_running {
                    self.cache.set_keep_running(*k);
                }
                if let Some(d) = delay_ms {
                    self.cache.set_delay(*d);
                }
                if *reset {
                    self.cache.reset_stats();
                }
                "{\"ok\":true}".into()
            }
            Op::Neighbour { path, step } => {
                format!("{{\"path\":{}}}", opt_str(folder::neighbour(path, *step, &folder::READ_EXTS).as_deref()))
            }
            Op::ReadExts => format!("{{\"exts\":{}}}", str_list(folder::READ_EXTS)),
            Op::HoldOpen { on } => {
                self.opener.set_hold(*on);
                "{\"ok\":true}".into()
            }
            Op::HoldRaw { on } => {
                self.opener.set_hold_raw(*on);
                "{\"ok\":true}".into()
            }
            Op::Linger { ms, open_delay_ms } => {
                self.opener.set_linger(*ms, *open_delay_ms);
                "{\"ok\":true}".into()
            }
            Op::FailLoad { text } => {
                self.fail_load(text.clone());
                "{\"ok\":true}".into()
            }
            Op::Pointer { at, real } => {
                self.pointer_override = *at;
                self.pointer_real = *real;
                "{\"ok\":true}".into()
            }
            Op::Boxes => format!("{{\"boxes\":{}}}", str_list(self.boxes.iter().map(|(t, _)| t.as_str()))),
            Op::ToWidget { x, y } => {
                // Device px from the canvas's top-left (Canvas.to_widget x devicePixelRatio).
                let (px, py) = self.view.to_widget(*x, *y, c.w as f64, c.h as f64);
                format!("{{\"x\":{},\"y\":{}}}", num(px), num(py))
            }
            Op::Dump { overlay } => {
                let overlays = if *overlay { self.overlays() } else { Vec::new() };
                let Some(buf) = self.buf.as_mut() else {
                    return "{\"error\":\"no frame yet\"}".into();
                };
                self.dumps += 1;
                let path = std::env::temp_dir().join(format!("dfv-dump-{}-{}.bgrx", std::process::id(), self.dumps));
                let (w, h) = (buf.w, buf.h);
                let stride = buf.stride();
                let mut pixels = buf.pixels().to_vec();
                for (r, px) in &overlays {
                    for j in 0..r.h as usize {
                        let at = (r.y as usize + j) * stride + r.x as usize * 4;
                        pixels[at..at + r.w as usize * 4].copy_from_slice(&px[j * r.w as usize * 4..(j + 1) * r.w as usize * 4]);
                    }
                }
                if let Err(e) = std::fs::write(&path, &pixels) {
                    return format!("{{\"error\":{}}}", js(&e.to_string()));
                }
                let mut o = Obj::new();
                o.put("path", js(&path.to_string_lossy()))
                    .put("width", w.to_string())
                    .put("height", h.to_string())
                    .put("canvas", rect(c));
                o.line()
            }
        }
    }

    /// What each owner holds now, bytes (P4-1, PHASE4_DESIGN 3.1). `private`:
    /// whether its bytes are the process's own (counted in private bytes):
    /// the section's pages, and the back buffers (GDI DIB sections), are not.
    fn owners(&self) -> Vec<(String, u64, bool)> {
        let mut v: Vec<(String, u64, bool)> = Vec::new();
        if let Some(p) = &self.picture {
            // A picture shown from its file's mapping (P4-8): its bytes are
            // the file cache's, not the process's own.
            v.push(("frame".into(), p.frame.width() as u64 * p.frame.height() as u64 * 3, !p.frame.is_view()));
            if let Some(l) = &p.levels {
                // What each level holds now: 0 until the levels are wanted (P4-6).
                let top = p.store.header().top as u32;
                for k in 1..=l.deepest {
                    v.push((format!("level{}", k + top), l.level_bytes(k), true));
                }
            }
            // The hand-off's section (a copy of the frame and levels; P4-6:
            // made only when a hand-off is asked for), or the one the tools have.
            let sec = p.section.as_ref().or(self.handoff.as_ref().and_then(|c| c.section.as_ref()));
            v.push(("section".into(), sec.map_or(0, |s| s.size()), false));
            // The engine plan's figure for its working memory (not measured).
            v.push(("decoder_scratch_planned".into(), u64::try_from(p.store.scratch()).unwrap_or(u64::MAX), true));
        }
        let bb = |b: &Option<BackBuffer>| b.as_ref().map_or(0, |b| b.w.max(0) as u64 * b.h.max(0) as u64 * 4);
        v.push(("back_buffer".into(), bb(&self.buf), false));
        v.push(("spare".into(), bb(&self.spare), false));
        v
    }

    /// Keep the largest bytes seen per owner (at the start-up steps and at
    /// every `memory` request).
    fn note_memory(&mut self) {
        for (name, now, _) in self.owners() {
            match self.mem_peak.iter_mut().find(|(n, _)| *n == name) {
                Some(e) => e.1 = e.1.max(now),
                None => self.mem_peak.push((name, now)),
            }
        }
    }

    /// The pipe's `memory` (P4-1): bytes now and at peak by owner, the
    /// process's counters, and the rest (private bytes less the owners'
    /// private bytes; working set less every owner).
    fn memory_json(&mut self) -> String {
        use crate::json::Obj;
        self.note_memory();
        let mut owners: Vec<String> = Vec::new();
        let (mut own_private, mut own_all) = (0u64, 0u64);
        let item = |now: u64, peak: u64, private: bool| {
            let mut o = Obj::new();
            o.put("now", now.to_string()).put("peak", peak.to_string()).put("private", private.to_string());
            o.line()
        };
        for (name, now, private) in self.owners() {
            let peak = self.mem_peak.iter().find(|(n, _)| *n == name).map_or(now, |e| e.1);
            if name != "decoder_scratch_planned" {
                if private {
                    own_private += now;
                }
                own_all += now;
            }
            owners.push(format!("{}:{}", crate::json::str(&name), item(now, peak, private)));
        }
        // The cache's pictures: memory of their own (P4-6: never in sections).
        let r = self.cache.report();
        own_private += r.bytes;
        own_all += r.bytes;
        owners.push(format!("\"cache\":{}", item(r.bytes, r.stats.peak_bytes, true)));
        let pv = PREVIEW_MEM_NOW.load(Ordering::Relaxed);
        own_private += pv;
        own_all += pv;
        owners.push(format!("\"preview_writer\":{}", item(pv, PREVIEW_MEM_PEAK.load(Ordering::Relaxed), true)));
        let (faults, private, ws, peak_ws, peak_private) = steps::memory();
        let mut o = Obj::new();
        o.put("owners", format!("{{{}}}", owners.join(",")))
            // (P4-6: never; the section is a copy made at a hand-off.)
            .put("frame_in_section", "false".to_string())
            // (P4-8: level 0 is the file's mapping, PHASE4_DESIGN 6.1.)
            .put("frame_view", self.picture.as_ref().is_some_and(|p| p.frame.is_view()).to_string())
            .put("private", private.to_string())
            .put("peak_private", peak_private.to_string())
            .put("ws", ws.to_string())
            .put("peak_ws", peak_ws.to_string())
            .put("faults", faults.to_string())
            .put("rest_private", (private as i64 - own_private as i64).to_string())
            .put("rest_ws", (ws as i64 - own_all as i64).to_string());
        o.line()
    }

    /// The trace line of the picture on screen (or of the open that
    /// failed), once its first paint is done and its load has ended and its
    /// last rows are painted.
    fn maybe_send_trace(&mut self) {
        if self.tracer.is_none() {
            return;
        }
        let Some(s) = &self.shot else { return };
        if s.sent {
            return;
        }
        let (Some(first), Some(full)) = (s.first_paint, s.full_paint) else { return };
        let loaded = match (&self.picture, s.error.is_some()) {
            (_, true) => None,
            (Some(_), false) => match self.loaded {
                Some(l) => Some(l),
                None => return,
            },
            (None, false) => return,
        };
        let (width, height, orientation, workers, first_band, error) = match (&self.picture, &s.error) {
            (Some(p), None) => {
                let h = p.store.header();
                let st = p.store.status();
                let error = match &self.fail_text {
                    Some(t) => Some(plain_words(&Error::internal(t.clone()), Doing::Read)),
                    None => st.error().map(|e| plain_words(&e, Doing::Read)),
                };
                (h.width, h.height, h.turn, Some(p.store.workers()), st.first_band_at().map(|t| self.clock.unix(t)), error)
            }
            (_, e) => (0, 0, 1, None, None, e.clone()),
        };
        let r = Record {
            seq: s.seq,
            trigger: s.trigger.name(),
            file: s.file.clone(),
            width,
            height,
            orientation,
            error,
            process_created: self.startup.process_created,
            main_entered: self.startup.main_entered,
            key_pressed: s.key_pressed,
            decode_started: s.decode_started,
            decode_done: loaded.map(|l| l.decode_done),
            window_created: self.startup.window_created,
            window_shown: self.startup.window_shown,
            first_paint_done: first,
            read_ms: Some(s.read_ms),
            decode_ms: loaded.map(|l| l.decode_ms),
            scale_ms: self.scale_ms,
            first_band,
            preview: self.picture.as_ref().is_some_and(|p| p.raw == opener::Raw::Preview) && s.error.is_none(),
            cache_hit: s.cache_hit,
            fade: if self.fade_off { "off" } else { "windows" },
            modules_at_first_frame: self.modules.clone(),
            workers,
            full_paint_done: Some(full),
            steps: Some(steps::json(&steps::list())),
            show_messages: Some(steps::show_messages_json()),
            modules_before_show: self.modules_before_show.clone(),
        };
        if let Some(s) = self.shot.as_mut() {
            s.sent = true;
        }
        if let Some(t) = self.tracer.as_mut() {
            t.line(r);
        }
    }

    // -------------------------------------------------------------- the arrows (§6.4)

    fn arrow_rects(&self) -> [Rect; 2] {
        arrows::rects(self.layout.canvas, self.dpi())
    }

    /// The arrow under client (x, y), if it is shown.
    fn arrow_at(&self, x: i32, y: i32) -> Option<usize> {
        let rects = self.arrow_rects();
        (0..2).find(|&i| self.arrows[i].visible && arrows::inside(rects[i], x, y))
    }

    /// Where the pointer is now, in client px: the test's (`pointer`, or
    /// the last move it posted), else the real one.
    fn pointer(&self) -> Option<(i32, i32)> {
        if let Some(p) = self.pointer_override {
            return Some(p);
        }
        if self.test_mode && !self.pointer_real {
            return self.last_pointer;
        }
        let mut pt = POINT::default();
        // SAFETY: a POINT to write into; our own window.
        unsafe {
            GetCursorPos(&mut pt).ok()?;
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        Some((pt.x, pt.y))
    }

    fn invalidate_arrows(&self) {
        for r in self.arrow_rects() {
            self.invalidate(Some(RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }));
        }
    }

    /// The arrows' tooltips follow where they are shown.
    fn arrow_tips(&mut self) {
        let rects = self.arrow_rects();
        let tips = [0, 1].map(|i| if self.arrows[i].visible { rects[i] } else { Rect::default() });
        if tips != self.chrome.arrow_tips {
            self.chrome.arrow_tips = tips;
            if let Some(t) = &self.chrome.tips {
                t.update(&self.chrome);
            }
        }
    }

    fn fade_arrows(&mut self, target: f64) {
        let now = Instant::now();
        let mut changed = false;
        for a in &mut self.arrows {
            changed |= a.fade_to(target, now);
            if self.remote.on {
                // Under Remote Desktop: hidden or fully shown, no fade (§12a).
                changed |= a.tick(now, true);
            }
        }
        if self.arrows.iter().any(|a| a.fading()) && !self.fade_timer {
            self.fade_timer = true;
            // SAFETY: our own window.
            unsafe { SetTimer(Some(self.hwnd), FADE_TIMER, FADE_MS, None) };
        }
        if changed {
            self.arrow_tips();
            self.invalidate_arrows();
        }
    }

    fn set_rest_timer(&mut self, on: bool) {
        // SAFETY: our own window.
        unsafe {
            if on {
                SetTimer(Some(self.hwnd), REST_TIMER, arrows::REST_MS, None);
            } else if self.rest_timer {
                let _ = KillTimer(Some(self.hwnd), REST_TIMER);
            }
        }
        self.rest_timer = on;
    }

    /// `show_arrows`: fade in, for a moment, if there is a picture to page from.
    fn show_arrows(&mut self) {
        if self.picture.is_none() {
            self.hide_arrows();
            return;
        }
        self.fade_arrows(1.0);
        self.set_rest_timer(true);
    }

    /// `hide_arrows`.
    fn hide_arrows(&mut self) {
        self.set_rest_timer(false);
        self.fade_arrows(0.0);
    }

    /// `_rest_arrows`: the pointer on one keeps them.
    fn rest_arrows(&mut self) {
        if self.pointer().and_then(|(x, y)| self.arrow_at(x, y)).is_some() {
            self.set_rest_timer(true);
        } else {
            self.hide_arrows();
        }
    }

    fn fade_tick(&mut self) {
        let now = Instant::now();
        let mut changed = false;
        for a in &mut self.arrows {
            changed |= a.tick(now, false);
        }
        if !self.arrows.iter().any(|a| a.fading()) {
            self.fade_timer = false;
            // SAFETY: our own window.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), FADE_TIMER);
            }
        }
        if changed {
            if !self.arrows.iter().any(|a| a.visible) {
                self.arrow_hot = None;
            }
            self.arrow_tips();
            self.invalidate_arrows();
        }
    }

    /// Each shown arrow, drawn over a copy of the back buffer beneath it
    /// (client rectangle, BGRX pixels).
    fn overlays(&self) -> Vec<(Rect, Vec<u8>)> {
        let Some(buf) = &self.buf else { return Vec::new() };
        if !self.frame_made {
            return Vec::new();
        }
        let rects = self.arrow_rects();
        let dpi = self.dpi();
        let c = self.layout.canvas;
        let mut out = Vec::new();
        for i in 0..2 {
            let a = self.arrows[i];
            if !a.visible || a.opacity <= 0.0 {
                continue;
            }
            let r = rects[i];
            // Inside the canvas and the buffer only.
            if r.x < c.x || r.y < c.y || r.x + r.w > c.x + c.w || r.y + r.h > c.y + c.h || r.w <= 0 || r.h <= 0 {
                continue;
            }
            let mut px = buf.copy_rect(r);
            let look = arrows::Look { step: a.step, opacity: a.opacity, hot: self.arrow_hot == Some(i), down: self.arrow_down == Some(i) };
            arrows::draw(&mut px, r.w as usize * 4, r, dpi, look);
            out.push((r, px));
        }
        // The full-screen bar, over everything (§6.8).
        if let Some((r, px)) = self.bar.overlay() {
            if r.x >= 0 && r.y >= 0 && r.x + r.w <= buf.w && r.y + r.h <= buf.h && r.w > 0 && r.h > 0 {
                out.push((r, px));
            }
        }
        out
    }

    // -------------------------------------------------------------- full screen (§6.8)

    fn is_foreground(&self) -> bool {
        // SAFETY: no arguments.
        self.foreground_override || unsafe { GetForegroundWindow() } == self.hwnd
    }

    fn timer(&mut self, id: usize, ms: u32, on: bool) {
        let flag = match id {
            WATCH_TIMER => &mut self.watch_timer,
            SLIDE_TIMER => &mut self.slide_timer,
            _ => return,
        };
        if on == *flag {
            return;
        }
        *flag = on;
        // SAFETY: our own window.
        unsafe {
            if on {
                SetTimer(Some(self.hwnd), id, ms, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), id);
            }
        }
    }

    /// Lay the bar out for the window as it is (once it has been made: on
    /// the first full screen), and draw it.
    fn fit_bar(&mut self) {
        if self.full.is_none() && !self.bar.built {
            return;
        }
        let Some(buf) = &self.buf else { return };
        let (w, dpi) = (buf.w, self.dpi());
        if !self.text_ready || !self.chrome.ensure_font(dpi) {
            return;
        }
        let Some(font) = self.chrome.font.as_ref() else { return };
        self.bar.fit(w, dpi, font);
        self.bar_tips();
    }

    /// The bar drawn again (hover, press) and presented.
    fn redraw_bar(&mut self) {
        if let Some(font) = self.chrome.font.as_ref() {
            self.bar.draw(font);
        }
        self.invalidate_bar();
    }

    fn invalidate_bar(&self) {
        let r = self.bar.band();
        self.invalidate(Some(RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }));
    }

    /// The bar's tooltips follow it (shown only while it is down and still).
    fn bar_tips(&mut self) {
        let tips = self.bar.tips();
        if tips != self.chrome.bar_tips {
            self.chrome.bar_tips = tips;
            if let Some(t) = &self.chrome.tips {
                t.update(&self.chrome);
            }
        }
    }

    /// `_slide_top_bar`: under Remote Desktop it jumps (§12a).
    fn slide_bar(&mut self, down: bool) {
        self.fit_bar();
        if !self.bar.built {
            return;
        }
        let started = self.bar.slide(down, self.remote.on, Instant::now());
        self.timer(SLIDE_TIMER, fullscreen::STEP_MS, started || self.bar.sliding());
        self.bar_tips();
        self.invalidate_bar();
    }

    fn slide_tick(&mut self) {
        let moved = self.bar.tick(Instant::now());
        let ended = !self.bar.sliding();
        if ended {
            self.timer(SLIDE_TIMER, 0, false);
        }
        // The tooltips also when the slide ends where its last step already
        // put the bar (a step rounded to y = 0 before the 140 ms were up).
        if moved || ended {
            self.bar_tips();
        }
        if moved {
            self.invalidate_bar();
        }
    }

    /// `_watch_top` (2276-2287): the pointer at the top edge of this screen
    /// (not on a screen above it) with the window in front brings the bar
    /// down; well below it, it goes back up (not while a box or the open
    /// dialog is up).
    fn watch_top(&mut self) {
        if self.full.is_none() {
            return;
        }
        let Some((x, y)) = self.pointer() else { return };
        let (w, _) = render::client_size(self.hwnd);
        let dpi = self.dpi();
        if !self.bar.down() {
            if (0..render::scaled(fullscreen::TOP_EDGE, dpi)).contains(&y) && (0..w).contains(&x) && self.is_foreground() {
                self.slide_bar(true);
            }
        } else if y > self.bar.h + render::scaled(fullscreen::HIDE_MARGIN, dpi) && !self.modal {
            self.slide_bar(false);
        }
    }

    /// Just in or out of full screen (the window has its new style and
    /// size): the timers, the bar, and the canvas laid out again.
    fn full_changed(&mut self) -> bool {
        if self.full.is_some() {
            self.bar.log = self.test_mode;
            self.timer(WATCH_TIMER, fullscreen::WATCH_MS, true);
        } else {
            self.timer(WATCH_TIMER, 0, false);
            self.timer(SLIDE_TIMER, 0, false);
            self.bar.hide();
        }
        self.chrome.hidden = self.full.is_some();
        self.on_size();
        self.fit_bar();
        self.bar_tips();
        self.refresh_chrome(true);
        self.invalidate(None);
        true
    }

    /// The Remote Desktop rule looked at again; animations under way end
    /// at once when it came on.
    fn check_remote(&mut self) {
        if self.remote.check() && self.remote.on {
            let now = Instant::now();
            let mut changed = false;
            for a in &mut self.arrows {
                changed |= a.tick(now, true);
            }
            if changed {
                self.arrow_tips();
                self.invalidate_arrows();
            }
            if self.bar.finish() {
                self.bar_tips();
                self.invalidate_bar();
            }
        }
        self.refresh_chrome(false);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Handlers run inside `with_app`; anything that sends a message back to
    // this window synchronously (UpdateWindow, DestroyWindow) runs after it.
    let update = |now: Option<bool>| {
        if now == Some(true) {
            // SAFETY: our own window.
            unsafe {
                let _ = UpdateWindow(hwnd);
            }
        }
    };
    steps::message(msg);
    match msg {
        WM_ERASEBKGND => return LRESULT(1), // WM_PAINT covers every pixel
        WM_PAINT => {
            if with_app(|a| a.paint()).is_some() {
                return LRESULT(0);
            }
        }
        WM_SIZE => {
            if wp.0 as u32 != SIZE_MINIMIZED {
                update(with_app(|a| a.on_size()));
            }
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            // §10.3: the new DPI (wParam's low word, X = Y for a window),
            // then the suggested rectangle (or the monitor again in full
            // screen); the WM_SIZE that sends, and on_size here when the size
            // stayed, lay out the strips, the font and the bar at the new DPI
            // and refit when fitted (else keep zoom and centre, then clamp).
            let dpi = (wp.0 & 0xFFFF) as u32;
            let full = with_app(|a| {
                if (48..=960).contains(&dpi) {
                    a.dpi_seen = Some(dpi);
                    // The icons at the new DPI.
                    if let Some(icon) = a.taskbar.as_ref().and_then(|t| t.icon.clone()) {
                        a.icons = taskbar::set_icon(a.hwnd, &icon, dpi, a.icons);
                    }
                }
                a.dpi_changes += 1;
                a.check_remote();
                a.full.is_some()
            });
            if full == Some(true) {
                fullscreen::cover(hwnd);
            } else if lp.0 != 0 {
                // SAFETY: lParam of WM_DPICHANGED is the suggested RECT.
                let r = unsafe { *(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            update(with_app(|a| {
                a.on_size();
                a.fit_bar();
                a.invalidate(None);
                true
            }));
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            if with_app(|a| {
                a.check_remote();
                a.full.is_some()
            }) == Some(true)
            {
                fullscreen::cover(hwnd);
            }
        }
        WM_ACTIVATEAPP => {
            with_app(|a| a.check_remote());
        }
        WM_APP_OPENED => {
            update(with_app(|a| a.on_opened()));
            after(hwnd);
            return LRESULT(0);
        }
        WM_APP_LOADED => {
            update(with_app(|a| a.on_loaded(wp.0 as u64)));
            after(hwnd);
            return LRESULT(0);
        }
        WM_APP_FIRST => {
            update(with_app(|a| a.on_first()));
            after(hwnd);
            return LRESULT(0);
        }
        WM_APP_ACTIVATE => {
            with_app(|a| a.activate());
            return LRESULT(0);
        }
        WM_DROPFILES => {
            // SAFETY: wParam of WM_DROPFILES is its HDROP.
            if let Some(path) = unsafe { input::dropped(wp.0) } {
                with_app(|a| a.open_path(PathBuf::from(path), Trigger::Drop));
            }
            return LRESULT(0);
        }
        WM_TIMER => {
            update(with_app(|a| a.on_timer(wp.0)));
            return LRESULT(0);
        }
        WM_MOUSEMOVE => {
            let t0 = Instant::now();
            let (x, y) = xy(lp);
            // MK_LBUTTON | MK_RBUTTON | MK_MBUTTON | MK_XBUTTON1 | MK_XBUTTON2
            let buttons = wp.0 & (0x01 | 0x02 | 0x10 | 0x20 | 0x40) != 0;
            let dragged = with_app(|a| {
                if a.drag.is_some() {
                    a.on_move(x, y)
                } else {
                    a.on_pointer(x, y, buttons);
                    false
                }
            });
            if dragged == Some(true) {
                // SAFETY: our own window.
                unsafe {
                    let _ = UpdateWindow(hwnd);
                }
                let total = t0.elapsed().as_secs_f64() * 1e3;
                with_app(|a| {
                    if a.test_mode && a.pan_log.len() < 10_000 {
                        a.pan_log.push((total, a.last_render_ms));
                    }
                });
            }
            return LRESULT(0);
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let (x, y) = xy(lp);
            let left = msg == WM_LBUTTONDOWN;
            if with_app(|a| (left && (a.on_bar_press(x, y) || a.on_button_press(x, y) || a.on_arrow_press(x, y))) || a.on_press(x, y))
                == Some(true)
            {
                // SAFETY: our own window.
                unsafe {
                    SetCapture(hwnd);
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let (x, y) = xy(lp);
            if msg == WM_LBUTTONUP {
                if let Some(Some(now)) =
                    with_app(|a| a.on_bar_release(x, y).or_else(|| a.on_button_release(x, y)).or_else(|| a.on_arrow_release(x, y)))
                {
                    // SAFETY: no arguments; the capture is ours.
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    update(Some(now));
                    after(hwnd);
                    return LRESULT(0);
                }
            }
            if with_app(|a| a.on_release()) == Some(true) {
                // SAFETY: no arguments; the capture is ours.
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            // Another window took the mouse: the drag ends there.
            if lp.0 != hwnd.0 as isize {
                with_app(|a| {
                    a.on_release();
                    if a.chrome.texts.down.take().is_some() {
                        a.refresh_chrome(false);
                    }
                    if a.arrow_down.take().is_some() {
                        a.invalidate_arrows();
                    }
                    if a.bar.down.take().is_some() {
                        a.redraw_bar();
                    }
                });
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            with_app(|a| a.on_leave());
            return LRESULT(0);
        }
        WM_NOTIFY => {
            // SAFETY: lParam of WM_NOTIFY is an NMHDR (the tooltip's).
            if lp.0 != 0 && unsafe { chrome::on_notify(lp) } {
                return LRESULT(0);
            }
        }
        WM_SETCURSOR => {
            if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                if let Some(Some(c)) = with_app(|a| a.drag.and(a.closed_hand)) {
                    // SAFETY: our own cursor.
                    unsafe {
                        SetCursor(Some(c));
                    }
                    return LRESULT(1);
                }
                // The arrows' pointing hand (`PointingHandCursor`).
                if with_app(|a| a.drag.is_none() && a.last_pointer.and_then(|(x, y)| a.arrow_at(x, y)).is_some()) == Some(true) {
                    // SAFETY: a system cursor.
                    unsafe {
                        if let Ok(c) = windows::Win32::UI::WindowsAndMessaging::LoadCursorW(None, windows::Win32::UI::WindowsAndMessaging::IDC_HAND) {
                            SetCursor(Some(c));
                        }
                    }
                    return LRESULT(1);
                }
            }
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = xy(lp);
            // Qt's buttons take a double-click as a second press (QWidget's
            // mouseDoubleClickEvent), and the full-screen bar is not the
            // canvas: only a double-click on the canvas itself zooms.
            if with_app(|a| a.on_bar_press(x, y) || a.on_button_press(x, y) || a.on_arrow_press(x, y)) == Some(true) {
                // SAFETY: our own window.
                unsafe {
                    SetCapture(hwnd);
                }
                return LRESULT(0);
            }
            update(with_app(|a| a.on_double_click(x, y)));
            return LRESULT(0);
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            // Screen px; Qt's angleDelta: the vertical delta, else the
            // horizontal one with its sign turned (Qt's convention).
            let delta = (wp.0 >> 16) as u16 as i16 as i32;
            let delta = if msg == WM_MOUSEHWHEEL { -delta } else { delta };
            let mut pt = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
            // SAFETY: our own window and a POINT.
            unsafe {
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            update(with_app(|a| a.on_wheel(pt.x, pt.y, delta)));
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            // SAFETY: no arguments.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            // SAFETY: no arguments. (Test only: `modifiers` says Ctrl is down,
            // for keys posted by the test, which do not change the key state.)
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 || with_app(|a| a.ctrl_override) == Some(true);
            let vk = wp.0 as u16;
            if vk == VK_NEXT.0 || vk == VK_PRIOR.0 {
                // PgDn / PgUp, held too: each press asks; only the newest is opened.
                let step = if vk == VK_NEXT.0 { 1 } else { -1 };
                // A cache hit is presented before the handler returns (§9).
                update(with_app(|a| a.open_neighbour(step, Trigger::Key)));
                return LRESULT(0);
            }
            if vk == b'S' as u16 && ctrl {
                // Ctrl+S: Save as (waits for a RAW's real data, §12b).
                update(with_app(|a| a.act(words::Act::SaveAs)));
                return LRESULT(0);
            }
            if vk == b'O' as u16 && ctrl {
                with_app(|a| a.want_dialog = true);
                after(hwnd);
                return LRESULT(0);
            }
            // F11 toggles full screen; Esc leaves it (`keyPressEvent`, 2186-2195).
            if vk == VK_F11.0 || (vk == VK_ESCAPE.0 && with_app(|a| a.full.is_some()) == Some(true)) {
                with_app(|a| a.want_full = true);
                after(hwnd);
                return LRESULT(0);
            }
            if let Some(Some(now)) = with_app(|a| a.on_arrow(wp.0 as u16, shift)) {
                update(Some(now));
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32) {
                if let Some(Some(now)) = with_app(|a| a.on_char(ch)) {
                    update(Some(now));
                    return LRESULT(0);
                }
            }
        }
        WM_APP_BANDS => {
            bands::POSTED.store(false, Ordering::Release);
            update(with_app(|a| a.on_bands()));
            return LRESULT(0);
        }
        WM_APP_PREVIEW => {
            update(with_app(|a| a.on_preview()));
            return LRESULT(0);
        }
        WM_APP_REGION => {
            update(with_app(|a| a.on_region()));
            return LRESULT(0);
        }
        WM_APP_HIT => {
            with_app(|a| a.after_hit());
            return LRESULT(0);
        }
        WM_APP_HANDOFF => {
            update(with_app(|a| a.on_handoff(wp.0, lp.0 as u32)));
            after(hwnd);
            return LRESULT(0);
        }
        WM_GETMINMAXINFO => {
            if TEST_SIZE_ANY.load(Ordering::Relaxed) {
                // DFV_TEST_SIZE: any client size asked for, also larger than the screen.
                // SAFETY: lParam of WM_GETMINMAXINFO is a MINMAXINFO.
                let mm = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
                mm.ptMaxTrackSize = POINT { x: 32767, y: 32767 };
                return LRESULT(0);
            }
        }
        testctl::WM_APP_SYNC => {
            testctl::synced(wp.0 as u64);
            return LRESULT(0);
        }
        WM_APP_REPAINT => {
            // The back buffer is kept: one SetDIBitsToDevice, no resample.
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return LRESULT(0);
        }
        WM_APP_AFTER_FIRST => {
            // §3.5: the test pipe and a waiting box now; fonts and text, the
            // band watcher, drag and drop, the taskbar identity come here
            // with their tasks.
            with_app(|a| a.after_first());
            after(hwnd);
            return LRESULT(0);
        }
        testctl::WM_APP_TEST => {
            // Only the pipe thread's own Job (any other sender's lParam is
            // not ours to read).
            if let Some(p) = testctl::job_for(lp.0) {
                // SAFETY: the pipe thread's Job, alive until SendMessageW returns.
                let job = unsafe { &mut *p };
                job.reply = with_app(|a| a.test_op(&job.op));
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            // §10.1: the place is saved (not in full screen, not under DFV_TEST_SIZE).
            with_app(|a| a.save_place());
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// After a handler, with no borrow of the window's state: the message boxes
/// it asked for, and the open dialog (both run modal loops that paint this
/// window); the dialog's choice is opened.
fn after(hwnd: HWND) {
    if with_app(|a| std::mem::take(&mut a.want_full)) == Some(true) {
        toggle_full_screen(hwnd);
    }
    if let Some(Some(m)) = with_app(|a| a.want_move.take()) {
        // Hidden for the tools, or back from them (§13.1 steps 6-7).
        handoff::apply(hwnd, m);
    }
    while let Some(Some(text)) = with_app(|a| (!a.late_boxes.is_empty()).then(|| a.late_boxes.remove(0))) {
        with_app(|a| a.modal = true);
        show_box(hwnd, &text);
        with_app(|a| a.modal = false);
    }
    if with_app(|a| std::mem::take(&mut a.want_dialog)) == Some(true) {
        if let Some(start) = with_app(|a| a.dialog_folder()) {
            with_app(|a| a.modal = true);
            let chosen = input::choose_image(hwnd, &start);
            with_app(|a| a.modal = false);
            if let Some(path) = chosen {
                with_app(|a| a.open_path(PathBuf::from(path), Trigger::Open));
            }
        }
    }
}

/// `toggle_fullscreen` (2197-2210), outside every handler: the window's
/// style and size change here, and the WM_SIZE that sends is handled at once.
fn toggle_full_screen(hwnd: HWND) {
    let Some(saved) = with_app(|a| a.full) else { return };
    match saved {
        None => {
            let Some(s) = fullscreen::keep(hwnd) else { return };
            // In full screen from here on: the WM_SIZE lays out with no strips.
            with_app(|a| a.full = Some(s));
            fullscreen::enter(hwnd, &s);
        }
        Some(s) => {
            with_app(|a| {
                a.full = None;
                a.bar.hide();
            });
            fullscreen::leave(hwnd, &s);
        }
    }
    if with_app(|a| a.full_changed()) == Some(true) {
        // SAFETY: our own window.
        unsafe {
            let _ = UpdateWindow(hwnd);
        }
    }
}

/// Signed client coordinates of a mouse message's lParam.
fn xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32)
}

/// A message box over the window (`QMessageBox.critical`: the app's name as
/// title, the error icon, OK).
fn show_box(hwnd: HWND, text: &str) {
    let t = wide(text);
    let caption = wide(APP_NAME);
    // SAFETY: NUL-terminated texts; our own window as owner.
    unsafe {
        MessageBoxW(Some(hwnd), PCWSTR(t.as_ptr()), PCWSTR(caption.as_ptr()), MB_OK | MB_ICONERROR);
    }
}

/// `DFV_TEST_SIZE=WxH`: a client size of at least 1 x 1.
fn test_size() -> Option<(i32, i32)> {
    let v = std::env::var("DFV_TEST_SIZE").ok()?;
    let (w, h) = v.trim().split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<i32>().ok()?, h.trim().parse::<i32>().ok()?);
    (w > 0 && h > 0 && w <= 16384 && h <= 16384).then_some((w, h))
}

/// The viewer, on the main thread, until its window is closed. `path`: the
/// file named on the command line (§2.1). Gives the exit code.
pub fn run(path: Option<PathBuf>) -> i32 {
    // P4-1: the start-up steps, stamped only when traced (or a floor run).
    let trace_path: Option<OsString> = std::env::var_os("DFV_TRACE").filter(|v| !v.is_empty());
    let exit_at = std::env::var("DFV_SIM_EXIT_AT").ok().and_then(|v| steps::Step::exit_point(&v));
    steps::init(trace_path.is_some() || exit_at.is_some());
    steps::stamp(steps::Step::Main);
    sim_exit(exit_at, steps::Step::Main, trace_path.as_ref());
    // 1. Per-monitor DPI awareness, first (fails harmlessly if a manifest set it).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    steps::stamp(steps::Step::Dpi);
    let main_entered = trace::now();
    let clock = Clock::new();
    let started = Instant::now();
    // P4-2: the small-PC CPU cap (DFV_SIM_CPU, hidden; one variable read)
    // before any picture is drawn, a preview included.
    dfv_engine::budget::apply_sim_cpu();
    // 2. The decode thread (the opener's), at once.
    let opener = the_opener();
    let test_mode = env_is("DFV_TEST", "1");
    if first::show_variant() == first::Show::Preload {
        // Show variant c (P4-5): the show's DLLs mapped before it needs them.
        first::preload();
    }
    if test_mode {
        // DFV_TEST_BAND_MS (test mode only): bands in order, each one late (bands.rs).
        if let Some(ms) =
            std::env::var("DFV_TEST_BAND_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|&ms| ms > 0 && ms <= 10_000)
        {
            opener.set_band_ms(ms);
        }
        // DFV_TEST_SPREAD=1 (test mode only): band-by-band pictures of any
        // size load in the spread order (PHASE4_DESIGN 8.1).
        if env_is("DFV_TEST_SPREAD", "1") {
            opener.set_spread(true);
        }
        // DFV_TEST_HOLD_RAW=1 (test mode only): a RAW's real decode waits
        // until the pipe's `hold_raw` releases it, so the preview can be looked at.
        if env_is("DFV_TEST_HOLD_RAW", "1") {
            opener.set_hold_raw(true);
        }
    }
    let request = path.as_ref().map(|p| Request {
        token: opener.want(p.clone()),
        trigger: Trigger::Argv,
        file: p.to_string_lossy().into_owned(),
        at: main_entered,
    });
    let process_created = trace::process_created();
    // (Only the name of DFV_TRACE: the file is opened by the trace thread after the first paint.)
    // 3. window.ini: the place and the fade switch.
    let settings = placement::read();
    steps::stamp(steps::Step::Ini);
    // Decision 7 (2026-12-13): no fade by default. DFV_NO_FADE=0 or
    // `fade=windows` keeps Windows' fade; DFV_NO_FADE=1 wins over window.ini.
    let fade_off = if env_is("DFV_NO_FADE", "1") {
        true
    } else if env_is("DFV_NO_FADE", "0") {
        false
    } else {
        !settings.fade_on
    };
    // The next-picture cache (§9).
    let prefetch_on = !settings.prefetch_off && !env_is("DFV_NO_PREFETCH", "1");
    let test_size = if test_mode { test_size() } else { None };
    // DFV_TEST_DPI=n (test mode only): the layout and fonts at n dpi (the
    // port of the colour test's QT_SCALE_FACTOR=1.5 run).
    let test_dpi = if test_mode {
        std::env::var("DFV_TEST_DPI").ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|d| (48..=480).contains(d))
    } else {
        None
    };
    TEST_SIZE_ANY.store(test_size.is_some(), Ordering::Relaxed);
    // The Remote Desktop rule (§12a): one user32 call; DFV_TEST_REMOTE=1
    // (test mode only) forces it on.
    let remote = remote::Remote::new(test_mode && env_is("DFV_TEST_REMOTE", "1"));

    // 4. The class.
    if !startup::register(Some(wndproc)) {
        return 1;
    }
    steps::stamp(steps::Step::Class);
    // SAFETY: plain GDI calls.
    let (window_brush, canvas_brush) =
        unsafe { (CreateSolidBrush(COLORREF(colorref(WINDOW))), CreateSolidBrush(COLORREF(colorref(CANVAS)))) };
    APP.with(|a| {
        *a.borrow_mut() = Some(App {
            hwnd: HWND::default(),
            clock,
            startup: Startup { process_created, main_entered, ..Default::default() },
            fade_off,
            test_mode,
            window_brush,
            canvas_brush,
            picture: None,
            open_error: None,
            opened: None,
            loaded: None,
            opener,
            cache: cache::get(opener, prefetch_on),
            hit_after: None,
            pending_path: path.as_ref().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())),
            paging_from: path.as_ref().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())),
            page_key: None,
            request,
            loaded_note: String::new(),
            fail_text: None,
            shot: None,
            next_seq: 0,
            arrows: [arrows::Arrow::new(-1), arrows::Arrow::new(1)],
            arrow_hot: None,
            arrow_down: None,
            rest_timer: false,
            fade_timer: false,
            in_canvas_last: false,
            last_pointer: None,
            pointer_override: None,
            pointer_real: false,
            want_dialog: false,
            drop_on: false,
            view: View::default(),
            buf: None,
            spare: None,
            layout: Layout::new(0, 0, 96),
            drawn: Vec::new(),
            resets_seen: 0,
            frame_made: false,
            complete: false,
            bands_timer: false,
            first_due: false,
            first_paint_done: None,
            full_paint_done: None,
            last_paint: None,
            repaint_asked: false,
            first: None,
            first_adopted: false,
            first_miss: "",
            activate_pending: false,
            cloaked: false,
            scale_ms: 0.0,
            modules: None,
            modules_before_show: None,
            mem_peak: Vec::new(),
            tracer: trace_path.clone().map(Tracer::new),
            test_size,
            pending_boxes: Vec::new(),
            boxes: Vec::new(),
            pipe: false,
            dumps: 0,
            drag: None,
            closed_hand: None,
            levels_cleared: 0,
            full_draws: 0,
            shifts: 0,
            fallback_rows: 0,
            fallback: Vec::new(),
            last_render_ms: 0.0,
            pan_log: Vec::new(),
            chrome: chrome::Chrome::new(),
            text_ready: false,
            tracking: false,
            busy_timer: false,
            empty_text: None,
            hovers: 0,
            regions: region::Regions::default(),
            region_drawn: false,
            after_first_done: false,
            late_boxes: Vec::new(),
            test_dpi,
            pending_preview: None,
            waiting: None,
            preview_rows: Vec::new(),
            filled: Vec::new(),
            fill_changed: Vec::new(),
            coarse_for: None,
            colour_override: None,
            full: None,
            bar: fullscreen::Bar::new(),
            want_full: false,
            watch_timer: false,
            slide_timer: false,
            foreground_override: false,
            modal: false,
            remote,
            scrolls: 0,
            held_rows: None,
            rows_presented: None,
            cap_timer: false,
            last_tick: None,
            row_presents: Vec::new(),
            dpi_seen: None,
            dpi_changes: 0,
            taskbar: None,
            icons: [0, 0],
            raw_wait: None,
            raw_waits_done: 0,
            handoff: None,
            handoff_seq: 0,
            tool_wait: None,
            want_move: None,
            handoffs_started: 0,
            handoffs_returned: 0,
            last_child_exit: None,
            ctrl_override: false,
        })
    });
    if let Some(p) = &path {
        // `open_path` (1861-1863): drawn once text may be (§3.5).
        with_app(|a| {
            a.say(words::opening(&base_name(p)));
            a.chrome.texts.bar = chrome::LoadBar { visible: true, busy: true, value: 0, phase: 0, still: false };
        });
    }
    // 5. The window, hidden, already titled.
    let t = title(path.as_deref());
    let saved = if test_size.is_some() { None } else { settings.saved };
    // Show variant b (P4-5): a window shown maximised is made maximised.
    let maximised = first::show_variant() == first::Show::NoActivate && startup::shows_maximised(saved);
    let Some(hwnd) = startup::create(&t, saved, maximised) else { return 1 };
    if let Some((w, h)) = test_size {
        // A normal window of that client size, at the work area's corner + 40.
        startup::place_test(hwnd, w, h);
    }
    let window_created = trace::now();
    steps::stamp(steps::Step::Created);
    sim_exit(exit_at, steps::Step::Created, trace_path.as_ref());
    with_app(|a| {
        a.hwnd = hwnd;
        a.startup.window_created = window_created;
    });
    // 6. DWM: dark title bar, and the fade switch (on by default, decision 7).
    startup::dwm(hwnd, fade_off);
    steps::stamp(steps::Step::Dwm);
    if test_mode && trace_path.is_some() {
        // The DLLs Windows loads during the show are the difference (P4-1).
        let m = loaded_modules();
        with_app(|a| a.modules_before_show = Some(m));
    }
    // P4-5: the first frame is drawn off this thread while the show runs,
    // for the client area the window will have once shown.
    if path.is_some() && exit_at.is_none() {
        let (w, h) = startup::client_after_show(hwnd, saved);
        let dpi = with_app(|a| a.dpi()).unwrap_or(96);
        let f = first::start(opener, first::Target { w, h, dpi }, hwnd, WM_APP_FIRST, started, FIRST_MS);
        with_app(|a| a.first = f);
    }
    if first::lost_variant() == first::Lost::Cloak {
        // Lost-paint variant b: shown cloaked, uncloaked by the first frame's paint.
        startup::cloak(hwnd, true);
        with_app(|a| a.cloaked = true);
        // SAFETY: our own window.
        unsafe { SetTimer(Some(hwnd), UNCLOAK_TIMER, UNCLOAK_MS, None) };
    }
    // 7. Show.
    steps::show_begin();
    let activated = startup::show(hwnd, saved, first::show_variant() != first::Show::NoActivate);
    let window_shown = trace::now();
    steps::show_end();
    sim_exit(exit_at, steps::Step::ShowEnd, trace_path.as_ref());
    with_app(|a| {
        a.startup.window_shown = window_shown;
        if !activated {
            a.activate_pending = true;
        }
    });
    if !activated {
        // SAFETY: our own window.
        unsafe { SetTimer(Some(hwnd), ACTIVATE_TIMER, ACTIVATE_MS, None) };
    }
    // 8. The decode thread may post now; the 30 ms rule from main_entered.
    opener.publish(hwnd.0 as isize);
    steps::stamp(steps::Step::Published);
    // P4-5: the first frame, if the `dfv-first` thread has it, presented now.
    if with_app(|a| a.on_first()) == Some(true) {
        // SAFETY: our own window.
        unsafe {
            let _ = UpdateWindow(hwnd);
        }
    }
    if path.is_none() {
        // The empty canvas is the first frame (§6.6; its text comes with P3-4).
        if with_app(|a| a.first_frame()) == Some(true) {
            // SAFETY: our own window.
            unsafe {
                let _ = UpdateWindow(hwnd);
            }
        }
    } else {
        let left = FIRST_MS - started.elapsed().as_secs_f64() * 1e3;
        // SAFETY: our own window.
        unsafe {
            if left >= 10.0 {
                SetTimer(Some(hwnd), FIRST_TIMER, left.ceil() as u32, None);
            } else {
                // A timer would come a whole tick late (10 ms at the least,
                // and Windows' 15.6 ms clock): look now, once the queue's
                // messages before it are handled.
                let _ = PostMessageW(Some(hwnd), WM_TIMER, WPARAM(FIRST_TIMER), LPARAM(0));
            }
        }
    }
    let mut msg = MSG::default();
    // SAFETY: the standard message loop.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // A load still running is told to stop; the process ends right after.
    let tracer = APP.with(|a| a.borrow_mut().take()).and_then(|mut app| {
        if let Some(p) = app.picture.take() {
            app.retire_picture(p);
        }
        let t = app.tracer.take();
        // The pictures are left for the OS to free.
        std::mem::forget(app);
        t
    });
    if let Some(mut t) = tracer {
        // The steps line (P4-1): every step stamped, after the pictures' lines.
        t.raw(trace::steps_line(
            process_created,
            main_entered,
            None,
            &steps::json(&steps::list()),
            &steps::show_messages_json(),
        ));
        t.finish(Duration::from_millis(500));
    }
    0
}

/// `DFV_SIM_EXIT_AT=main|created|shown` (P4-1, PHASE4_DESIGN 3.1): at that
/// step, write the steps line (when traced) and end the process at once:
/// the floor of start-up for this exe.
fn sim_exit(at: Option<steps::Step>, here: steps::Step, trace_path: Option<&OsString>) {
    if at != Some(here) {
        return;
    }
    if let Some(p) = trace_path {
        let list = steps::list();
        let main = list.first().map_or(f64::NAN, |s| s.t);
        let name = match here {
            steps::Step::ShowEnd => "shown",
            s => s.name(),
        };
        let line = trace::steps_line(trace::process_created(), main, Some(name), &steps::json(&list), &steps::show_messages_json());
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            use std::io::Write;
            let _ = f.write_all(line.as_bytes());
        }
    }
    std::process::exit(0);
}
