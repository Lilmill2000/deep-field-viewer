//! `Store`: what Python's `ImageStore` holds after `open()`, and the load
//! itself (design §3.1; imaging.py:678-870, 1293-1425, 1519-1546).
//!
//! `open` reads headers only and chooses a plan; `load` decodes every row
//! into a `RowSink` on the calling thread and dfv_core's pool, and `status`
//! follows it as Python's `band_done`, `version`, `done`, `error` and
//! `warning` do. Zoom levels are not built during a load (design §10.1).

use std::io::Read;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::big::Marks;
use crate::budget::{refuse_impossible_png, work_fit, Budget, LevelPlan};
use crate::error::{Error, ErrorKind};
use crate::first_look::{self, first_look, Stamp};
use crate::fit::Want;
use crate::how::{self, Count, Decodes, How};
use crate::jpeg::scaled::{plan_scaled_from, Smaller};
use crate::mapped::Reading;
use crate::messages;
use crate::paths::{long_path, short_path};
use crate::planner;
use crate::raw_preview::RawPreview;
use crate::rich::{self, More};
use crate::room;
use crate::sink::{upright_at, upright_size, Frame, RowSink, Upright};
use crate::sizeless::{Room, Sizeless};
use crate::sniff::{identify, Kind};
use crate::sys::spare;
use crate::work::{or_no_memory, panic_error, run_tasks, run_tasks_in, spread_order, unless_no_memory, SPREAD};
use crate::{BAND, RAM_SHARE, WORK_SHARE};

/// Found out as a picture is loaded: all of its opacity is whole. (Not the
/// header's own, so two are never different.)
#[derive(Clone, Debug, Default)]
pub struct Opaque(Arc<AtomicBool>);

impl Opaque {
    /// False too where it isn't known, or not yet.
    pub fn is(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(crate) fn tell(&self) {
        self.0.store(true, Ordering::Release);
    }
}

impl PartialEq for Opaque {
    fn eq(&self, _other: &Opaque) -> bool {
        true
    }
}

/// What `read` gives; its panic as an error.
fn caught<T>(read: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    catch_unwind(AssertUnwindSafe(read)).unwrap_or_else(|p| Err(panic_error(p)))
}

/// Of a still picture and an animation in one file the one that isn't saved (`Header::apart`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Beside {
    Still,
    Film,
}

/// What `open` learnt of the picture (design §3.1).
#[derive(Debug, PartialEq)]
pub struct Header {
    /// `short_path(abspath(path))`: what the user knows (imaging.py:687).
    pub path: PathBuf,
    /// `long_path(self.path)`: what is opened (imaging.py:688).
    pub file: PathBuf,
    pub kind: Kind,
    /// Upright size, unless held as stored (turn forced to 1, §5.3).
    pub width: u32,
    pub height: u32,
    /// The upright size in the file, if the frame is smaller (`How::enough`).
    pub full: Option<(u32, u32)>,
    /// The part of such a frame that the picture fills: left, top, width and height; None:
    /// all of it. (Read at an eighth, 1001 pixels are 126, of which the last is an eighth.)
    pub(crate) shown: Option<[f64; 4]>,
    /// The picture has no pixels of its own, and the frame is a drawing of all of
    /// it at another size than its own, `width` x `height`; None: the frame's
    /// pixels are the picture's.
    pub sizeless: Option<Sizeless>,
    /// It has no pixels of its own, however it was opened: it can be drawn at any
    /// size (`sizeless::to_save`).
    pub drawn: bool,
    /// The page has more than this picture, which a save over the file would lose: words
    /// that aren't seen, links, notes (`pdf`).
    pub beside: bool,
    /// EXIF orientation 1..8 after the open() rules.
    pub turn: u8,
    pub icc: Option<Vec<u8>>,
    pub ppi: Option<f64>,
    /// Bits per sample in the file; the pixels are 8-bit RGB.
    pub bits: u8,
    pub grey: bool,
    /// The picture has opacity: it may be seen through.
    pub alpha: bool,
    /// It has, and yet nothing of it can be seen through: as many pictures of a
    /// screen. Told by its load, where the reader looks.
    pub opaque: Opaque,
    /// What `Store::rich` gives of it that 8-bit RGB can't hold; None: nothing.
    pub more: Option<More>,
    /// What its reader would have given of that, had there been the memory to read the
    /// picture whole (`big`). `more` is None then.
    pub(crate) left_out: Option<More>,
    /// Status-line text (design §7).
    pub how: String,
    /// Rows per band (BAND unless a plan changes it).
    pub band_h: u32,
    pub streamable: bool,
    /// LevelPlan (§5.1). `top > 0`: the picture is held reduced, at level
    /// `top` (P4-13, `Store::open_held`; a picture stored turned is then
    /// held as stored, `turn` 1, as Python does).
    pub deepest: u8,
    pub top: u8,
    /// How the file was opened (`Store::open_how`): it is read again the same
    /// way (`Store::region_reader`).
    pub asked: How,
    /// The pictures `How::page` can name: 1, unless the reader counted more
    /// (a TIFF's pages, F6; a PDF's, F18).
    pub pages: u32,
    /// The count stopped there, not to hold up the open: there may be more of
    /// them (`Store::count_pages`).
    pub more_pages: bool,
    /// Further pictures follow the first, in time (`anim`): a GIF, WebP,
    /// PNG, AVIF or JPEG XL that moves. Found by the look at the file that every open takes.
    pub moves: bool,
    /// The file holds a still picture and an animation that it is none of the frames of
    /// (a PNG, an AVIF), and this one of the two is what a save leaves out. (Where it
    /// `moves`: a save of all frames.)
    pub apart: Option<Beside>,
    /// What the load is to warn of however it goes: known since the open.
    pub note: Option<String>,
    /// The pixel that a pointer (CUR) points with.
    pub spot: Option<[u16; 2]>,
}

impl Clone for Header {
    fn clone(&self) -> Header {
        let &Header { ref path, ref file, kind, width, height, full, shown, turn, ref icc, ppi, bits, grey, alpha, ref opaque, ref more, ref left_out, .. } = self;
        let &Header { ref how, band_h, streamable, deepest, top, asked, pages, more_pages, moves, apart, drawn, beside, ref note, spot, ref sizeless, .. } = self;
        Header {
            path: path.clone(),
            file: file.clone(),
            kind,
            width,
            height,
            full,
            shown,
            turn,
            icc: icc.as_deref().map(room::profile),
            ppi,
            bits,
            grey,
            alpha,
            opaque: opaque.clone(),
            more: *more,
            left_out: *left_out,
            how: how.clone(),
            band_h,
            streamable,
            deepest,
            top,
            asked,
            pages,
            more_pages,
            moves,
            apart,
            drawn,
            beside,
            note: note.clone(),
            spot,
            sizeless: sizeless.clone(),
        }
    }
}

impl Header {
    /// Whether what is opened of a file that `moves` is a still picture beside the
    /// animation, and none of its frames: so it is in a PNG. (Of an AVIF with both
    /// the first frame is opened.)
    pub fn still_shown(&self) -> bool {
        self.moves && self.apart == Some(Beside::Still) && matches!(self.kind, Kind::Png | Kind::Apng)
    }

    /// A header for `path` with nothing known yet (ImageStore.__init__).
    pub fn new(path: &Path, kind: Kind) -> Header {
        let (path, file) = names(path);
        Header {
            path,
            file,
            kind,
            width: 0,
            height: 0,
            full: None,
            shown: None,
            sizeless: None,
            drawn: false,
            beside: false,
            turn: 1,
            icc: None,
            ppi: None,
            bits: 8,
            grey: false,
            alpha: false,
            opaque: Opaque::default(),
            more: None,
            left_out: None,
            how: String::new(),
            band_h: BAND,
            streamable: false,
            deepest: 0,
            top: 0,
            asked: How::default(),
            pages: 1,
            more_pages: false,
            moves: false,
            apart: None,
            note: None,
            spot: None,
        }
    }

    /// `Request`'s box and size for `want` of this picture (`Want::request`), whether all of
    /// it was read or less (`How::enough`). Of less, the fractions of the box count.
    pub fn request(&self, want: &Want) -> (Option<[f64; 4]>, Option<(u32, u32)>) {
        let held = (self.width, self.height);
        let (part, size) = want.request(self.full.unwrap_or(held), held);
        let Some([left, top, w, h]) = self.shown else { return (part, size) };
        let all = (f64::from(held.0), f64::from(held.1));
        let [cx, cy, wide, high] = part.unwrap_or([all.0 / 2.0, all.1 / 2.0, all.0, all.1]);
        let (across, down) = (w / all.0, h / all.1);
        (Some([left + cx * across, top + cy * down, wide * across, high * down]), size)
    }

    /// The size of the frame the picture is held in: the picture's, or level
    /// `top`'s for one held reduced, or that at which one without pixels is drawn.
    pub fn held_size(&self) -> (u32, u32) {
        let (w, h) = self.drawn_size();
        (w >> self.top, h >> self.top)
    }

    /// The size in the pixels that the plan's rows have: the picture's own, unless it
    /// has none.
    fn drawn_size(&self) -> (u32, u32) {
        let own = (self.width, self.height);
        self.sizeless.as_ref().map_or(own, |s| s.frame(own))
    }

    /// The same, before the picture is turned upright.
    fn coded_size(&self) -> (u32, u32) {
        let (w, h) = self.drawn_size();
        upright_size(self.turn, w, h)
    }

    /// The size of the picture as the file stores it (before it is turned upright).
    pub fn stored_size(&self) -> (u32, u32) {
        upright_size(self.turn, self.width, self.height)
    }
}

/// `(short_path(abspath(path)), long_path(that))`, as `ImageStore.__init__`
/// names a file (imaging.py:687-688). The name opened is made from the name
/// shown, so a short path given with the `\\?\` prefix is opened without it,
/// as in Python. (`long_path` does the `abspath`; `short_path` takes off any
/// prefix it has.)
fn names(path: &Path) -> (PathBuf, PathBuf) {
    let shown = short_path(&long_path(path));
    let file = long_path(&shown);
    (shown, file)
}

/// How a load ended (design §3.1).
#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    /// One or two plain sentences: the file is damaged or incomplete.
    pub warning: Option<String>,
    pub how: String,
    /// Rows of the picture that are in the sink.
    pub rows: u32,
}

/// Decodes rows of the picture as stored into a buffer.
// The planners that make plans come in T9-T14; until then only the tests do.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) trait Fill: Send + Sync {
    /// Decode stored rows `y0..y1` into `rows`: `y1 - y0` rows, `stride`
    /// bytes apart, `stored width * 3` bytes used of each.
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error>;

    /// Workers the bands are filled on, given the load's (`cap`): a plan
    /// whose bands are cheap asks for fewer (workers by work, PHASE4_DESIGN
    /// 3.6). Default: all of them.
    fn workers(&self, cap: usize) -> usize {
        cap
    }

    /// The rows for one call of `fill` when only some of the picture is held
    /// at a time (`export::parts`): it is asked for this many from a multiple
    /// of them on, or for what is left at the end. Default: a band.
    fn unit(&self, band_h: u32) -> u32 {
        band_h
    }

    /// What is kept for all its rows together (`Whole::holds`).
    fn holds(&self) -> u64 {
        0
    }

    /// Whether a row takes much longer to decode than to read from a scratch file: what
    /// has to go over the rows twice then does better with one.
    fn dear(&self) -> bool {
        false
    }

    /// `fill`, for rows that may take long to come to: `cancel` is looked at on
    /// the way. What reads rows asks for them by this name.
    fn fill_or_stop(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32, cancel: &AtomicI32) -> Result<(), Error> {
        let _ = cancel;
        self.fill(rows, stride, y0, y1)
    }

    /// The order in which the bands cost least. Default: any does.
    fn order(&self) -> Order {
        Order::Any
    }

    /// What the rows read so far are to be shown with: they aren't all there.
    fn warning(&self) -> Option<String> {
        None
    }

    /// Whether nothing of the rows read so far can be seen through, though the picture has
    /// opacity. False where it isn't known.
    fn opaque(&self) -> bool {
        false
    }

    /// The places in the file that were found while rows were read, for a second
    /// reader of it (`Store::region_reader`), and
    fn marks(&self) -> Option<Marks> {
        None
    }

    /// have this one go by them.
    fn go_by(&mut self, _marks: &Marks) {}
}

/// How the rows of a picture lie in its file, as far as it matters to who reads
/// them (`Fill::order`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    /// Any band can be read by itself.
    Any,
    /// To come to a band, the file is gone through from its start: that is the
    /// top of the picture, or
    Down,
    /// its foot, or
    Up,
    /// every eighth row of all of it, and what lies between them after (GIF).
    Laced,
}

/// Decodes the whole picture as stored in one go (a decoder with no row
/// callback, such as zune-jpeg's: design §5.1).
pub(crate) trait Whole: Send + Sync {
    /// Decode every stored row into `out`: `stored width * 3` bytes a row,
    /// rows packed. Gives the warning to show, if any. `cancel` is checked
    /// before and after, as the decoder can't be stopped half-way.
    /// `workers`: the load's workers (1: decode on the loading thread alone).
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error>;

    /// Whether most of the work is spread over `workers` threads.
    fn spreads(&self) -> bool {
        false
    }

    /// A JPEG, which can give its rows on without holding them.
    fn jpeg(&self) -> Option<&crate::jpeg::whole::WholeJpeg> {
        None
    }

    /// `decode`, telling `rows` as the rows at the top become final, so that
    /// their bands can be marked done before the whole picture is (an export
    /// that follows the load, PHASE2_DESIGN §6). A decoder that can't say
    /// keeps the default: nothing until the end.
    fn decode_marking(
        &self,
        out: &mut [u8],
        cancel: &AtomicI32,
        workers: usize,
        rows: &dyn RowsDone,
    ) -> Result<Option<String>, Error> {
        let _ = rows;
        self.decode(out, cancel, workers)
    }

    /// What `decode` holds besides, however many threads it has and beyond
    /// what the plan counts (which decides what is refused).
    fn holds(&self) -> u64 {
        0
    }

    /// Of that what it can't do without: a load ends for want of memory if this isn't to
    /// be had beside the frame, so a kind of `big` is read by rows then.
    fn needs(&self) -> u64 {
        0
    }

    /// The reader that gave the pixels, when it is not the one the header
    /// names: a GIF libvips opened and could not decode, read by Pillow
    /// instead (`_load_again` sets `how` from the other reader, P5-6).
    fn how(&self) -> Option<String> {
        None
    }

    /// What `rich::read` gives of a PNG or a TIFF (`Store::rich`), in place of
    /// `decode`'s pixels: the picture as it has it, upright. None: there is
    /// nothing more, or it is decoded and no longer here. A damaged one is the
    /// Damaged error.
    fn rich(&self, floats: bool, budget: Budget, cancel: &AtomicI32) -> Option<Result<rich::Got, Error>> {
        let _ = (floats, budget, cancel);
        None
    }
}

/// What a whole-file decoder tells the load as it goes (`Whole::decode_marking`).
pub(crate) trait RowsDone: Sync {
    /// Rows `0..upto` of the picture are final.
    fn rows_done(&self, upto: u32);
    /// The rows told so far are to be drawn again (another decoder takes over).
    fn again(&self);
    /// A coarse look at the whole picture as stored, before any row is final
    /// (a progressive JPEG's DC look, PHASE4_DESIGN 6.7). Default: unused.
    fn coarse(&self, look: Coarse) {
        let _ = look;
    }
}

/// A coarse look at a picture that is still loading (PHASE4_DESIGN 6.7 and
/// 8): the whole picture at `1 / SCALE` of its size, RGB8, rows packed. Pixel
/// (x, y) of the look stands for the picture's `SCALE x SCALE` block at
/// (`SCALE * x`, `SCALE * y`); the last column and row may stand for less.
/// Its colours are the picture's own (not converted for the screen). It is
/// drawn under the rows that are not in yet and never makes a row final.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coarse {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

impl Coarse {
    /// A look's pixel stands for this many of the picture's each way.
    pub const SCALE: u32 = 8;

    /// The look of a picture stored with orientation `turn`, turned upright
    /// (as the picture's rows are, `sink::upright_at`).
    /// None when there is no memory for it.
    pub fn upright(self, turn: u8) -> Option<Coarse> {
        if turn <= 1 || turn > 8 {
            return Some(self);
        }
        let (w, h) = (self.width, self.height);
        let (uw, uh) = upright_size(turn, w, h);
        let mut rgb = room::filled::<u8>(self.rgb.len()).ok()?;
        for y in 0..h {
            for x in 0..w {
                let (uy, ux) = upright_at(turn, y, x, w, h);
                let (s, d) = (((y * w + x) * 3) as usize, ((uy * uw + ux) * 3) as usize);
                rgb[d..d + 3].copy_from_slice(&self.rgb[s..s + 3]);
            }
        }
        Some(Coarse { width: uw, height: uh, rgb })
    }
}

/// `RowsDone` for a picture decoded upright into the frame: a band is done
/// once every row of it is final.
struct BandMarks<'a> {
    status: &'a Status,
    band_h: u32,
    height: u32,
    /// Bands marked so far (from the top).
    marked: AtomicUsize,
    /// Told when a coarse look is in (`RowSink::coarse_shown`).
    sink: &'a dyn RowSink,
}

/// `RowsDone` for a picture decoded as stored into a frame of its own
/// (stored turned): its rows are final only at the end, but a coarse look,
/// turned upright, can be shown before.
struct LookOnly<'a> {
    status: &'a Status,
    turn: u8,
    sink: &'a dyn RowSink,
}

impl RowsDone for LookOnly<'_> {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
    fn coarse(&self, look: Coarse) {
        if let Some(look) = look.upright(self.turn) {
            self.status.set_coarse(look);
            self.sink.coarse_shown();
        }
    }
}

impl RowsDone for BandMarks<'_> {
    fn coarse(&self, look: Coarse) {
        self.status.set_coarse(look);
        self.sink.coarse_shown();
    }

    fn rows_done(&self, upto: u32) {
        let upto = upto.min(self.height);
        let full = if upto == self.height { self.status.bands() } else { (upto / self.band_h) as usize };
        let from = self.marked.fetch_max(full, Ordering::AcqRel);
        for b in from..full {
            self.status.mark_band(b);
        }
    }

    fn again(&self) {
        if self.marked.swap(0, Ordering::AcqRel) > 0 {
            self.status.reset_bands();
        }
    }
}

/// How the rows are read (Python's `plan["kind"]`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Plan {
    /// Band by band, each band a task of its own (Python's `_band`,
    /// imaging.py:1519-1546). `scratch`: memory each task's decoder needs.
    Bands { fill: Box<dyn Fill>, scratch: u128 },
    /// The whole picture at once, on the loading thread (the native stand-in
    /// for `_load_vips`). `scratch`: a frame of its own it is decoded into
    /// first (a picture stored turned), which Python does not hold (§4.4).
    Whole { decode: Box<dyn Whole>, scratch: u128 },
    /// A JPEG with restart markers, decoded a run of rows at a time on every
    /// core, with the whole-file decoder behind it (`_plan_jpeg` /
    /// `_load_jpeg`, imaging.py:1134-1171, 1851-1902; `jpeg/parallel.rs`).
    /// `scratch`: memory each task's decoder needs.
    Parallel { jpeg: Box<crate::jpeg::parallel::ParallelJpeg>, scratch: u128 },
    /// Any PNG, decoded whole by dfv_core on its own threads, a band at a
    /// time top to bottom (`_load_any_png`, imaging.py:1812-1849; `png/mod.rs`).
    /// `scratch`: a frame of its own it is decoded into first (a picture
    /// stored turned), counted as for `Whole`.
    Png { png: Box<crate::png::AnyPng>, scratch: u128 },
    /// An uncompressed 8-bit RGB TIFF whose file mapping is the picture
    /// (PHASE4_DESIGN 6.1, `tiff/view.rs`): `Store::frame` gives a frame over
    /// it, and loading into that frame only marks its bands done. Into any
    /// other sink the rows are copied band by band from the mapping.
    View { view: Box<crate::tiff::view::View> },
}

impl Plan {
    fn holds(&self) -> u64 {
        match self {
            Plan::Whole { decode, .. } => decode.holds(),
            Plan::Bands { fill, .. } => fill.holds(),
            _ => 0,
        }
    }
}

/// How a load is going, as the Python fields (design §3.1).
pub struct Status {
    band_done: Vec<AtomicBool>,
    /// Rows per band (the header's `band_h`), for `Frame::ready_rows`.
    band_h: u32,
    bands_left: AtomicUsize,
    version: AtomicU64,
    /// +1 each time every band is to be done again (`reset_bands`).
    resets: AtomicU64,
    cancelled: AtomicI32,
    done: Mutex<bool>,
    done_cv: Condvar,
    error: Mutex<Option<Error>>,
    warning: Mutex<Option<String>>,
    load_seconds: Mutex<Option<f64>>,
    /// When the first band was marked done (for `engine_bench`'s
    /// `first_band_ms`, design §8).
    first_band: OnceLock<Instant>,
    /// A coarse look at the picture while it loads (`coarse`), and when it came.
    coarse: Mutex<Option<Arc<Coarse>>>,
    coarse_at: OnceLock<Instant>,
    /// +1 per coarse look (not a `version`: that stays Python's count).
    looks: AtomicU64,
    /// The bands are loaded in the spread order (PHASE4_DESIGN 8.1).
    spread: AtomicBool,
    /// Bands of the pass shown first (`FIRST_SPREAD`) not yet in.
    pass_left: AtomicUsize,
    /// When the load started.
    started: OnceLock<Instant>,
}

/// Pictures over this many pixels are loaded in the spread order when their
/// plan decodes band by band (PHASE4_DESIGN 8.1, decision 10: the coarse
/// look from 100 MP up).
pub const SPREAD_PX: u64 = 100_000_000;

/// The pass of the spread order whose bands make the first look: every
/// `FIRST_SPREAD`-th band. The shallowest depth the bench harness's own
/// checks recognise as the picture (`bench/tests/test_coarse_match.py`,
/// P4-12: 1/16 and 1/8 are not recognised for galactic.tif in a 1366 x 768
/// window, nor 1/16 for fornax.tif; 1/4 is, for both at both sizes).
pub const FIRST_SPREAD: u32 = 4;

/// A spread load whose first pass is not in by this long after its start
/// shows what it has (filled), so a slow PC still shows something within a
/// quarter of a second.
pub const SPREAD_WAIT: Duration = Duration::from_millis(250);

/// Bands `b < bands` with `b % FIRST_SPREAD == 0`.
fn first_pass(bands: usize) -> usize {
    bands.div_ceil(FIRST_SPREAD as usize)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Status {
    fn new(bands: usize, band_h: u32) -> Status {
        Status {
            band_done: (0..bands).map(|_| AtomicBool::new(false)).collect(),
            band_h,
            bands_left: AtomicUsize::new(bands),
            version: AtomicU64::new(0),
            resets: AtomicU64::new(0),
            cancelled: AtomicI32::new(0),
            done: Mutex::new(false),
            done_cv: Condvar::new(),
            error: Mutex::new(None),
            warning: Mutex::new(None),
            load_seconds: Mutex::new(None),
            first_band: OnceLock::new(),
            coarse: Mutex::new(None),
            coarse_at: OnceLock::new(),
            looks: AtomicU64::new(0),
            spread: AtomicBool::new(false),
            pass_left: AtomicUsize::new(first_pass(bands)),
            started: OnceLock::new(),
        }
    }

    /// Whether the bands come in the spread order (PHASE4_DESIGN 8.1): the
    /// viewer then draws a band that is not in from the nearest that is
    /// (nearest-row fill, 8.2) and shows the first frame once the pass of
    /// `FIRST_SPREAD` is in.
    pub fn spread(&self) -> bool {
        self.spread.load(Ordering::Acquire)
    }

    /// The bands no longer come in the spread order (a road that takes
    /// them otherwise: the JPEG's whole-file reader, runs of rows).
    pub(crate) fn no_spread(&self) {
        self.spread.store(false, Ordering::Release);
    }

    /// Every band of the pass shown first (`FIRST_SPREAD`) is in.
    pub fn first_pass_in(&self) -> bool {
        self.pass_left.load(Ordering::Acquire) == 0
    }

    /// Something to make a first frame of (the first frame's rule, §3.3,
    /// with PHASE4_DESIGN 6.7 and 8.1): a coarse look; else a band, and for a
    /// spread load the first pass in or `SPREAD_WAIT` gone since the load
    /// started.
    pub fn look_in(&self) -> bool {
        if self.coarse().is_some() {
            return true;
        }
        if self.bands_left() >= self.bands() {
            return false;
        }
        !self.spread() || self.first_pass_in() || self.started.get().is_some_and(|t| t.elapsed() >= SPREAD_WAIT)
    }

    /// A coarse look at the whole picture, upright, while it loads
    /// (PHASE4_DESIGN 6.7: a progressive JPEG's DC look): drawn under the rows
    /// that are not in yet. None before one is made, for a picture that has
    /// none, and once the load has ended (every row is in, or it failed).
    pub fn coarse(&self) -> Option<Arc<Coarse>> {
        lock(&self.coarse).clone()
    }

    /// When this load's coarse look came, if one has.
    pub fn coarse_at(&self) -> Option<Instant> {
        self.coarse_at.get().copied()
    }

    /// Coarse looks this load has had (`coarse`): +1 each.
    pub fn looks(&self) -> u64 {
        self.looks.load(Ordering::Acquire)
    }

    /// The load's coarse look (`coarse`): `looks` goes up and waiters wake
    /// (`version` does not: it counts bands and the end, as Python's).
    pub(crate) fn set_coarse(&self, look: Coarse) {
        if self.done() {
            return;
        }
        *lock(&self.coarse) = Some(Arc::new(look));
        self.coarse_at.get_or_init(Instant::now);
        self.looks.fetch_add(1, Ordering::AcqRel);
        self.notify();
    }

    /// Number of bands: `ceil(height / band_h)`.
    pub fn bands(&self) -> usize {
        self.band_done.len()
    }

    /// Rows per band: band `b` is rows `b * band_h` to `(b + 1) * band_h - 1`
    /// of the upright picture.
    pub fn band_h(&self) -> u32 {
        self.band_h
    }

    /// Whether every row of band `b` is in the sink.
    pub fn band_done(&self, b: usize) -> bool {
        self.band_done.get(b).is_some_and(|f| f.load(Ordering::Acquire))
    }

    /// Bands not yet in the sink.
    pub fn bands_left(&self) -> usize {
        self.bands_left.load(Ordering::Acquire)
    }

    /// `1 - bands_left / bands`, or 1.0 when there are no bands (imaging.py:1327-1330).
    pub fn progress(&self) -> f64 {
        let total = self.bands();
        if total == 0 {
            1.0
        } else {
            1.0 - self.bands_left() as f64 / total as f64
        }
    }

    /// +1 per band, +1 at the end.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    /// How many times the load has started its bands again (a road that
    /// failed part-way, whose rows come again from another): rows read
    /// while this was lower may have been drawn over since.
    pub fn resets(&self) -> u64 {
        self.resets.load(Ordering::Acquire)
    }

    /// Wait until `version()` is no longer `seen`, the load has finished, or
    /// `timeout` has passed; gives `version()` then. (Bands are marked done
    /// as they land, so an export can follow the load: PHASE2_DESIGN §6.)
    /// A coarse look coming (`looks`) ends the wait too.
    pub fn wait_change(&self, seen: u64, timeout: Duration) -> u64 {
        let end = Instant::now() + timeout;
        let looks = self.looks();
        let mut done = lock(&self.done);
        while !*done && self.version() == seen && self.looks() == looks {
            let now = Instant::now();
            if now >= end {
                break;
            }
            done = self.done_cv.wait_timeout(done, end - now).unwrap_or_else(|p| p.into_inner()).0;
        }
        drop(done);
        self.version()
    }

    /// Ask the load to stop: tasks not yet started are not run.
    pub fn cancel(&self) {
        self.cancelled.store(1, Ordering::Release);
    }

    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire) != 0
    }

    /// The flag every task polls.
    pub fn cancel_flag(&self) -> &AtomicI32 {
        &self.cancelled
    }

    /// Whether the load has finished (check `error`).
    pub fn done(&self) -> bool {
        *lock(&self.done)
    }

    /// Wait until the load has finished.
    pub fn wait(&self) {
        let mut done = lock(&self.done);
        while !*done {
            done = self.done_cv.wait(done).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Wait at most `timeout`; true when the load has finished.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        let mut done = lock(&self.done);
        while !*done {
            let now = Instant::now();
            if now >= end {
                return false;
            }
            done = self.done_cv.wait_timeout(done, end - now).unwrap_or_else(|p| p.into_inner()).0;
        }
        true
    }

    /// Why the load failed. A cancelled load has none, as in Python.
    pub fn error(&self) -> Option<Error> {
        lock(&self.error).clone()
    }

    /// One or two plain sentences: the file is damaged or incomplete, and
    /// what is shown may not be the whole picture. Set at any time until `done`.
    pub fn warning(&self) -> Option<String> {
        lock(&self.warning).clone()
    }

    /// Seconds the load took, when it finished without being cancelled.
    pub fn load_seconds(&self) -> Option<f64> {
        *lock(&self.load_seconds)
    }

    /// When that was: the load's end.
    pub(crate) fn loaded_at(&self) -> Option<Instant> {
        Some(*self.started.get()? + Duration::from_secs_f64(self.load_seconds()?))
    }

    /// When the first band of this load was marked done, if one has been.
    pub fn first_band_at(&self) -> Option<Instant> {
        self.first_band.get().copied()
    }

    /// Every band is to be done again: a road that failed part-way is left
    /// for another (`_drop_tasks`, imaging.py:1730-1741).
    /// The flags are cleared before `resets` goes up, so whoever reads the
    /// new count after them sees no band of the road given up.
    pub(crate) fn reset_bands(&self) {
        for flag in &self.band_done {
            flag.store(false, Ordering::Release);
        }
        self.bands_left.store(self.band_done.len(), Ordering::Release);
        self.pass_left.store(first_pass(self.band_done.len()), Ordering::Release);
        self.resets.fetch_add(1, Ordering::AcqRel);
        self.notify();
    }

    /// Wake `wait_change`. Taken under the `done` lock, so that a waiter
    /// that has just found the version unchanged can't miss it.
    fn notify(&self) {
        let _done = lock(&self.done);
        self.done_cv.notify_all();
    }

    /// Band `b` is in the sink (`_pyramid`'s end, imaging.py:1543-1546).
    pub(crate) fn mark_band(&self, b: usize) {
        if let Some(flag) = self.band_done.get(b) {
            if !flag.swap(true, Ordering::AcqRel) {
                self.first_band.get_or_init(Instant::now);
                if b % FIRST_SPREAD as usize == 0 {
                    self.pass_left.fetch_sub(1, Ordering::AcqRel);
                }
                self.bands_left.fetch_sub(1, Ordering::AcqRel);
                self.version.fetch_add(1, Ordering::AcqRel);
                self.notify();
            }
        }
    }

    /// The load has ended (`_load`'s `finally`, imaging.py:1383-1414).
    fn finish(&self, result: &Result<Outcome, Error>, seconds: f64) {
        match result {
            Ok(outcome) => {
                if outcome.warning.is_some() {
                    *lock(&self.warning) = outcome.warning.clone();
                }
                if !self.cancelled() {
                    *lock(&self.load_seconds) = Some(seconds);
                }
            }
            Err(e) if e.kind == ErrorKind::Cancelled => {}
            Err(e) => *lock(&self.error) = Some(e.clone()),
        }
        // The coarse look is for a load in progress only (its memory goes now).
        *lock(&self.coarse) = None;
        let mut done = lock(&self.done);
        *done = true;
        self.version.fetch_add(1, Ordering::AcqRel);
        self.done_cv.notify_all();
    }
}

/// The "unpacked whole" refusal (TooBig; imaging.py:841-857): a decoder's
/// frame of its own (`scratch`) and the frame together get the share of
/// memory any whole-file decoder gets.
pub(crate) fn unpacked_whole(header: &Header, frame: u128, scratch: u128, budget: Budget) -> Result<(), Error> {
    let share = budget.ram as f64 * RAM_SHARE;
    if scratch > 0 && (frame + scratch) as f64 > share {
        return Err(Error::too_big(messages::unpacked_whole(
            header.width.into(),
            header.height.into(),
            scratch as f64,
            share - frame as f64,
        )));
    }
    Ok(())
}

/// Whether the bands of `plan` can be loaded in the spread order.
fn in_any_order(plan: &Plan) -> bool {
    match plan {
        Plan::Bands { fill, .. } => fill.order() == Order::Any,
        Plan::Parallel { .. } | Plan::View { .. } => true,
        _ => false,
    }
}

/// Have the picture of `header` held as its file stores it.
fn as_stored(header: &mut Header, plan: &mut Plan) {
    if header.turn >= 5 {
        (header.width, header.height) = (header.height, header.width);
        header.full = header.full.map(|(w, h)| (h, w));
    }
    // (As it is stored, nothing hangs over on the left or at the top.)
    let turned = header.turn >= 5;
    header.shown = header.shown.map(|[_, _, w, h]| if turned { [0.0, 0.0, h, w] } else { [0.0, 0.0, w, h] });
    header.turn = 1;
    match plan {
        // (A frame of their own to turn it in is not needed now.)
        Plan::Whole { scratch, .. } | Plan::Png { scratch, .. } => *scratch = 0,
        Plan::Parallel { jpeg, .. } => jpeg.as_stored(),
        _ => {}
    }
}

/// The budget rules `with_plan` puts a `Plan::Whole` through (the level
/// plan, then the "unpacked whole" check), for a planner that has to decode
/// at open: run before the decode, so that a picture with no room is
/// refused before its pixels are unpacked (`_plan_vips` reads only the
/// header; ImageStore.open raises TooBig before any pixel is decoded). The
/// refusal is final: no other reader takes less.
pub(crate) fn whole_fits(header: &Header, scratch: u128, budget: Budget) -> Result<(), Error> {
    let levels = LevelPlan::new(header.width, header.height, budget.ram, false);
    if levels.top > 0 {
        // A decoder that unpacks the whole picture at open can't hold it
        // reduced.
        let (w, h) = (header.width as u64, header.height as u64);
        let kind = header.kind.display_name().unwrap_or("big");
        let need = (w as u128 * h as u128 * 4 + scratch) as f64; // (with its smaller levels)
        return Err(Error::too_big(messages::check_need(kind, w, h, need, budget.ram as f64 * RAM_SHARE)).final_());
    }
    unpacked_whole(header, header.width as u128 * header.height as u128 * 3, scratch, budget).map_err(Error::final_)
}

/// Whether the open now planning on this thread may hold the picture
/// reduced (`Store::open_held`).
pub(crate) fn holding() -> bool {
    how::asked().held
}

/// How a store may hold its picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hold {
    /// Level 0 whole, or not at all: a picture too big for that is refused
    /// (`open`: `decode`, the bench).
    Whole,
    /// Level `top` and down when level 0 does not fit (`open_held`: the viewer).
    Reduced,
    /// Level 0, in a scratch file when it does not fit (`open_to_save`).
    /// `as_stored`: not turned upright, as `Reduced` holds it.
    ToSave { as_stored: bool },
}

/// Rows of a picture stored turned that are turned at a time when the picture is
/// in a scratch file: a page's worth of columns, so that each page of the file is
/// written once and not for every band.
const TURN_ROWS: u32 = 4096 / 3 + 1;

/// What `Store::look` finds.
pub enum Look {
    Opened(Box<Store>),
    Decodes(Decodes),
}

/// A picture file, opened: its header, how it is read, and how loading it goes.
pub struct Store {
    header: Header,
    /// Taken out and dropped when the load ends, so that the mapped file
    /// it holds is let go then, not when the Store is dropped: the picture
    /// stays shown, and the file can be saved over (`_load`'s `finally`
    /// releases the view, closes the mmap and clears the plan,
    /// imaging.py:1383-1414).
    plan: Mutex<Option<Plan>>,
    /// The plan's `scratch`, kept for `scratch()` after the plan is gone.
    scratch: u128,
    /// What its decode holds besides (`Whole::holds`), kept likewise.
    holds: u64,
    workers: usize,
    /// How many of them there is room for as the load begins (`room_now`).
    fits: AtomicUsize,
    status: Status,
    /// The files its plan and its load map.
    reading: Reading,
    /// Opened to be saved, and too big for memory: its frame is a scratch file's.
    on_disk: bool,
    /// Where that file goes when the temp folder won't do.
    scratch_beside: OnceLock<PathBuf>,
    /// What the load leaves for `region_reader` (`Fill::marks`).
    marks: Option<Marks>,
    /// The file as it was when it was opened. (Not kept of a part of one.)
    stamp: Option<Stamp>,
    /// `spare::times` when its open began.
    refused: usize,
    /// Opened to be saved: what is read of another file by then is no load.
    to_save: bool,
    /// `count_pages`, once it has been asked.
    counted: OnceLock<Count>,
}

/// A load that `Store::start` began.
pub struct Loading(Option<JoinHandle<()>>);

impl Loading {
    /// Whether its thread has ended.
    pub fn is_finished(&self) -> bool {
        self.0.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Wait for its thread to end.
    pub fn join(self) -> std::thread::Result<()> {
        self.0.map_or(Ok(()), JoinHandle::join)
    }
}

impl Store {
    /// First look, identify, png_size_impossible, planners, budget
    /// (ImageStore.open, imaging.py:740-870). Reads headers only.
    ///
    /// The planners are in `planner.rs` (design §4.6).
    pub fn open(path: &Path, budget: Budget) -> Result<Store, Error> {
        Store::open_how(path, budget, How::default())
    }

    /// What the picture's file says of it, however big the picture is: `open`'s
    /// header, with no memory for the pixels asked for or taken. Only a kind that
    /// has to be decoded for its header is read as the viewer reads it.
    pub fn facts(path: &Path) -> Result<Header, Error> {
        let how = How { held: true, facts: true, ..How::default() };
        match how::look(|| Store::open_as(path, crate::big::ROOM, how, Hold::Whole)) {
            (opened, None) => opened.map(|store| store.header),
            (_, Some(_)) => Store::open_how(path, Budget::now(), how).map(|store| store.header),
        }
    }

    /// `open_to_save`, but a file that has to be decoded for that isn't: what
    /// doing it takes is told instead. (Anything else is read at the load, and what
    /// that takes can be told from the header.)
    pub fn look(path: &Path, budget: Budget) -> Result<Look, Error> {
        Store::look_how(path, budget, How::default())
    }

    /// `look`, with the choices some kinds leave (`How`).
    pub fn look_how(path: &Path, budget: Budget, how: How) -> Result<Look, Error> {
        let (opened, decodes) = how::look(|| Store::open_to_save(path, budget, how));
        match decodes {
            Some(d) => Ok(Look::Decodes(d)),
            None => opened.map(|store| Look::Opened(Box::new(store))),
        }
    }

    /// `open`, for a reader that can show a picture held reduced (the
    /// viewer; PHASE4_DESIGN 9, decision 27): a picture whose levels do not
    /// fit `RAM_SHARE` of free memory is held from level `top` down
    /// (`Header::top`), as Python holds it, and is not refused. Its frame
    /// (`frame`) is level `top`; `region_reader` reads level 0 again.
    pub fn open_held(path: &Path, budget: Budget) -> Result<Store, Error> {
        Store::open_how(path, budget, How { held: true, ..How::default() })
    }

    /// `open_how` for a picture that is to fill the `room` it has on the screen: one
    /// without pixels of its own (a drawing) is drawn as large as that
    /// (`Header::sizeless`).
    pub fn open_shown(path: &Path, budget: Budget, how: How, room: Room) -> Result<Store, Error> {
        how::shown_in(room, || Store::open_how(path, budget, How { held: true, ..how }))
    }

    /// `open`, with the choices some kinds leave: a page, the camera's own
    /// JPEG of a RAW, the size to draw at (`How`). A RAW without such a JPEG
    /// gives its sensor data.
    pub fn open_how(path: &Path, budget: Budget, how: How) -> Result<Store, Error> {
        Store::open_as(path, budget, how, if how.held { Hold::Reduced } else { Hold::Whole })
    }

    /// `open_how` for `export::save`: a picture too big for the memory there is
    /// is neither refused nor held reduced. It is read a few rows at a time as
    /// it is saved, or loaded into a scratch file (`on_disk`).
    pub fn open_to_save(path: &Path, budget: Budget, how: How) -> Result<Store, Error> {
        // (`held`: what is too big to be read whole is read a few rows at a
        // time, `planner::plan`.)
        Store::open_as(path, budget, How { held: true, ..how }, Hold::ToSave { as_stored: false })
    }

    /// Whether the picture was opened to be saved and doesn't fit in memory.
    pub fn on_disk(&self) -> bool {
        self.on_disk
    }

    /// Have the scratch files of this picture made in `folder` when they can't
    /// be made in the temp folder.
    pub(crate) fn scratch_beside(&self, folder: PathBuf) {
        let _ = self.scratch_beside.set(folder);
    }

    /// The picture's file opened once more, to be saved as this store holds it:
    /// one held reduced is held as stored.
    pub(crate) fn again_to_save(&self, budget: Budget) -> Result<Store, Error> {
        let store = self.again(budget, self.header.asked)?;
        if (store.header.width, store.header.height) != (self.header.width, self.header.height) {
            return Err(Error::damaged(messages::DAMAGED_PART));
        }
        Ok(store)
    }

    /// The same, as `how` says.
    pub(crate) fn again(&self, budget: Budget, how: How) -> Result<Store, Error> {
        let store = Store::open_as(&self.header.path, budget, How { held: true, ..how }, Hold::ToSave { as_stored: true });
        // (Whatever became of that: another file's pixels aren't this picture's.)
        if self.changed() {
            return Err(Error::value(messages::CHANGED));
        }
        store
    }

    /// Whether the picture's file is another one by now than was opened. (Ask when
    /// it has been opened again. One that is gone isn't another.)
    pub fn changed(&self) -> bool {
        let now = std::fs::metadata(&self.header.file).ok().map(|m| Stamp::of(&m));
        self.stamp.zip(now).is_some_and(|(then, now)| then != now)
    }

    /// `read`, which came of reading a picture that is to be saved, unless its file is
    /// another one by now: its pixels may be of both.
    pub(crate) fn still<T>(&self, read: Result<T, Error>) -> Result<T, Error> {
        match read {
            Err(e) if e.kind == ErrorKind::Cancelled => Err(e),
            _ if self.to_save && self.changed() => Err(Error::value(messages::CHANGED_MEANWHILE)),
            read => read,
        }
    }

    /// The bytes of the picture's file, if it is still the one that was opened.
    pub(crate) fn file_again(&self) -> Option<Vec<u8>> {
        let mut file = first_look::open(&self.header.file).ok()?;
        let mut data = Vec::new();
        file.read_to_end(&mut data).ok()?;
        // (Afterwards: it may be written to while it is read.)
        let now = Stamp::of(&file.metadata().ok()?);
        self.stamp.is_none_or(|then| then == now).then_some(data)
    }

    /// `Fill::dear` of its rows.
    pub(crate) fn dear(&self) -> bool {
        matches!(&*lock(&self.plan), Some(Plan::Bands { fill, .. }) if fill.dear())
    }

    /// For a picture that is stored upright and can be read a few rows at a
    /// time: `read` with what reads them. The file is let go of afterwards.
    pub(crate) fn by_parts<T>(&self, read: impl FnOnce(&dyn Fill) -> T) -> Option<T> {
        // (What is read from the top down and leaves no marks to go on from is saved from a scratch file: the
        // writers' tasks ask as they come.)
        let as_they_come = |fill: &dyn Fill| fill.order() == Order::Any || fill.marks().is_some();
        if self.header.turn != 1 || !matches!(&*lock(&self.plan), Some(Plan::Bands { fill, .. }) if as_they_come(fill.as_ref())) {
            return None;
        }
        let plan = lock(&self.plan).take();
        let Some(Plan::Bands { fill, .. }) = &plan else { return None };
        let done = read(fill.as_ref());
        if let Some(warning) = fill.warning() {
            *lock(&self.status.warning) = Some(warning);
        }
        Some(done)
    }

    /// For a JPEG that is stored upright: `read` with it, as it is read from the top down
    /// and, if it has restart markers, anywhere, which
    /// gives what came of it and the warning to show. The file is let go of afterwards,
    /// unless that is None: then nothing has changed.
    pub(crate) fn as_jpeg<T>(
        &self,
        read: impl FnOnce(&crate::jpeg::whole::WholeJpeg, Option<&crate::jpeg::parallel::ParallelJpeg>) -> Option<(T, Option<String>)>,
    ) -> Option<T> {
        if self.header.turn != 1 {
            return None;
        }
        let plan = lock(&self.plan).take();
        let done = match &plan {
            Some(Plan::Whole { decode, .. }) => decode.jpeg().and_then(|whole| read(whole, None)),
            Some(Plan::Parallel { jpeg, .. }) => read(jpeg.whole(), Some(jpeg)),
            _ => None,
        };
        match done {
            Some((done, warning)) => {
                if warning.is_some() {
                    *lock(&self.status.warning) = warning;
                }
                Some(done)
            }
            None => {
                *lock(&self.plan) = plan;
                None
            }
        }
    }

    /// The picture with its transparency and all its bits (`rich::read::read`),
    /// in place of a load. None: what a load gives is all that can be had, and
    /// nothing is changed. So it is, too, when the file, which is opened again by
    /// its name, is another one by then.
    pub fn rich(&self, floats: bool, budget: Budget, cancel: &AtomicI32) -> Result<Option<rich::Got>, Error> {
        let h = &self.header;
        let ready = |store: &Store| match &*lock(&store.plan) {
            Some(Plan::Whole { decode, .. }) => store.reading.run(|| {
                Reading::take_in(cancel);
                caught(|| decode.rich(floats, budget, cancel).transpose())
            }),
            _ => Ok(None),
        };
        // (As `rich::read`: the plain road shows what there is of it, and has the words.)
        let sound = |got: Result<Option<rich::Got>, Error>| match got {
            Err(e) if e.kind == ErrorKind::Damaged => Ok(None),
            got => got,
        };
        match ready(self) {
            Ok(None) => {}
            Ok(got) => {
                self.let_go(); // (That was all there is of it.)
                // (Decoded at the opening, maybe. The plain road refuses it then, too: `still`.)
                return Ok(got.filter(|_| !(self.to_save && self.changed())));
            }
            got => return sound(got),
        }
        if h.more.is_some() && !rich::read::reads(h.kind) {
            let got = sound(ready(&Store::open_how(&h.path, budget, h.asked)?))?;
            return Ok(got.filter(|_| !self.changed()));
        }
        let read = rich::read::read(&h.path, h.kind, h.asked, floats, budget, cancel)?;
        // (Asked afterwards: it may be written to while it is read.)
        let read = read.filter(|_| !self.changed());
        if h.alpha && read.as_ref().is_some_and(|p| !p.alpha) {
            h.opaque.tell(); // (The reader has looked.)
        }
        Ok(read.map(|picture| rich::Got { picture, light: false, mixes_light: false }))
    }

    /// Whether a load can still be started.
    pub(crate) fn unread(&self) -> bool {
        lock(&self.plan).is_some()
    }

    /// Let go of the file of a picture that is not to be loaded.
    pub(crate) fn let_go(&self) {
        drop(lock(&self.plan).take());
    }

    /// `read` as part of this picture's reading (`Reading::run`).
    pub(crate) fn reading<T>(&self, read: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
        self.reading.run(|| {
            Reading::take_in(self.status.cancel_flag());
            read()
        })
    }

    fn open_as(path: &Path, budget: Budget, how: How, hold: Hold) -> Result<Store, Error> {
        unless_no_memory(messages::NO_MEMORY_OPEN, || Store::planned(path, budget, how, hold))
    }

    fn planned(path: &Path, budget: Budget, how: How, hold: Hold) -> Result<Store, Error> {
        let refused = spare::times();
        let (_, file) = names(path);
        let (stamp, to_save) = (Some(first_look::look(&file)?.1), matches!(hold, Hold::ToSave { .. }));
        // (What finds out what it is may map it, too.)
        let reading = Reading::default();
        let kind = reading.run(|| identify(&file))?;
        if matches!(kind, Some(Kind::Png | Kind::Apng)) {
            refuse_impossible_png(&file)?;
        }
        let raw = |kind| matches!(kind, Kind::Raw | Kind::RawMaybe);
        if how.camera_preview && how.page == 0 && kind.is_some_and(raw) {
            if let Some(p) = reading.run(|| crate::raw_preview::find(&file, budget.ram))? {
                let smaller = Smaller::of(&how, None, budget);
                let (mut header, plan) = reading.run(|| Store::plan_range(path, p.offset, p.len, budget, Some(&p), smaller))?;
                header.asked = how;
                // (Never held reduced: it is a RAW's own JPEG.)
                let hold = if hold == Hold::Reduced { Hold::Whole } else { hold };
                return Ok(Store { reading, stamp, to_save, refused, ..Store::with_plan_as(header, plan, budget, hold)? });
            }
        }
        let (mut header, plan) = reading.run(|| caught(|| how::planning(how, || planner::plan(path, kind, budget))))?;
        if how.page >= header.pages {
            return Err(how::no_such_page(how.page, header.pages));
        }
        header.asked = how;
        if how.camera_preview && how.page == 0 && raw(header.kind) && header.note.is_none() {
            header.note = Some(messages::RAW_WITHOUT_JPEG.into());
        }
        Ok(Store { reading, stamp, to_save, refused, ..Store::with_plan_as(header, plan, budget, hold)? })
    }

    /// `len` bytes of `path` from `offset`, opened as a JPEG (PHASE3_DESIGN
    /// §12b: the embedded preview of a camera RAW, `raw_preview::find`). The
    /// JPEG planners run on a mapped sub-range of the file: the parallel
    /// path when it has restart markers, else the whole-file reader, with
    /// the rules every plan goes through. The header names `path` (the RAW
    /// file), kind JPEG; the turn is the embedded JPEG's own.
    pub fn open_range(path: &Path, offset: u64, len: u64, budget: Budget) -> Result<Store, Error> {
        Store::of_planned(budget, || Store::plan_range(path, offset, len, budget, None, None))
    }

    /// `open_range` on the preview found in a camera RAW, upright: a JPEG
    /// that doesn't name its own turn takes the RAW's.
    pub fn open_preview(path: &Path, preview: &RawPreview, budget: Budget) -> Result<Store, Error> {
        Store::of_planned(budget, || Store::plan_preview(path, preview, budget))
    }

    /// The store of what `plan` plans, with the files it maps.
    fn of_planned(budget: Budget, plan: impl FnOnce() -> Result<(Header, Plan), Error>) -> Result<Store, Error> {
        let (reading, refused) = (Reading::default(), spare::times());
        let (header, plan) = unless_no_memory(messages::NO_MEMORY_OPEN, || reading.run(|| caught(plan)))?;
        let mut store = Store::with_plan(header, plan, budget)?;
        (store.reading, store.refused) = (reading, refused);
        Ok(store)
    }

    /// The plan `open_preview` makes a store of.
    pub(crate) fn plan_preview(path: &Path, preview: &RawPreview, budget: Budget) -> Result<(Header, Plan), Error> {
        Store::plan_range(path, preview.offset, preview.len, budget, Some(preview), None)
    }

    /// `smaller`: what is to be made of it, if it needn't be read whole for that.
    pub(crate) fn plan_range(
        path: &Path,
        offset: u64,
        len: u64,
        budget: Budget,
        raw: Option<&RawPreview>,
        smaller: Option<Smaller>,
    ) -> Result<(Header, Plan), Error> {
        let (_, file) = names(path);
        first_look(&file)?;
        let data = Arc::new(crate::mapped::Mapped::open_range(&file, offset, len, budget.ram, "JPEG")?);
        let header = Header::new(path, Kind::Jpeg);
        let mut walk = crate::jpeg::segments::read_header(&data);
        if let (Ok(jpeg), Some(raw)) = (&mut walk, raw) {
            let own = jpeg.facts.turn_given.then_some(jpeg.facts.turn);
            jpeg.facts.turn = raw.turn(own);
            let in_colour = jpeg.frame.as_ref().is_some_and(|f| f.bands == 3);
            if raw.adobe_rgb == Some(true) && in_colour && !jpeg.facts.colours_given {
                jpeg.facts.icc = Some(crate::colour::adobe_rgb::PROFILE.to_vec());
            }
        }
        if let (Ok(jpeg), Some(smaller)) = (&walk, smaller) {
            if let Some(planned) = plan_scaled_from(header.clone(), &data, jpeg, smaller, budget)? {
                return Ok(planned);
            }
        }
        if let Some(planned) = crate::jpeg::parallel::plan_parallel_from(header.clone(), data.clone(), &walk)? {
            return Ok(planned);
        }
        crate::jpeg::whole::plan_whole_from(header, data, walk, None)
    }

    /// The store for a plan a planner chose, after the rules every plan
    /// goes through (imaging.py:813-840; design §4.6 "After a plan is
    /// chosen"): no pixels, the level plan, and the workers there is room for.
    pub(crate) fn with_plan(header: Header, plan: Plan, budget: Budget) -> Result<Store, Error> {
        Store::with_plan_as(header, plan, budget, Hold::Whole)
    }

    /// `with_plan` for a store that may hold its picture reduced (`hold`).
    pub(crate) fn with_plan_as(mut header: Header, mut plan: Plan, budget: Budget, hold: Hold) -> Result<Store, Error> {
        if header.width < 1 || header.height < 1 {
            return Err(Error::value(messages::NO_PIXELS));
        }
        if header.band_h < 1 {
            return Err(Error::internal("a plan with bands of no rows"));
        }
        let to_save = matches!(hold, Hold::ToSave { .. });
        if hold == (Hold::ToSave { as_stored: true }) && header.turn != 1 {
            // (First: the bands, the workers and the scratch file go by it.)
            as_stored(&mut header, &mut plan);
        }
        // (One that is to be saved is taken out of its file if there is room.)
        let over_file = matches!(plan, Plan::View { .. }) && !to_save;
        let plan_levels = |h: &Header| {
            let (w, h_) = h.drawn_size();
            match over_file {
                true => LevelPlan::over_file(w, h_, budget.ram),
                // (Nothing is seen of it from further away than its frame is drawn for.)
                false if h.sizeless.is_some() => LevelPlan { deepest: 0, ..LevelPlan::new(w, h_, budget.ram, true) },
                false => LevelPlan::new(w, h_, budget.ram, false),
            }
        };
        let mut levels = plan_levels(&header);
        let mut on_disk = to_save && levels.top > 0;
        if to_save {
            levels.top = 0;
        }
        if levels.top > 0 && hold == Hold::Whole {
            let need = LevelPlan::new(header.width, header.height, u64::MAX, false).held_bytes();
            let words = messages::too_big_to_hold(header.width.into(), header.height.into(), need as f64, budget.ram as f64 * RAM_SHARE);
            return Err(Error::too_big(words).final_());
        }
        if levels.top > 0 && header.turn != 1 {
            // Turning it upright needs the whole picture in memory: shown as
            // stored (imaging.py:862-867).
            as_stored(&mut header, &mut plan);
            levels = plan_levels(&header);
        }
        if let (true, Plan::Bands { .. }, holds @ 1..) = (levels.top > 0, &plan, plan.holds()) {
            // (Whether that is enough its planner has asked.)
            levels.beside(budget.ram, holds.into());
        }
        if levels.top > 0 && header.band_h % (1 << levels.top) != 0 {
            // Every plan's bands are a multiple of BAND (2**MAX_LEVELS) rows.
            return Err(Error::too_big(messages::TOO_BIG_FOR_ROWS).final_());
        }
        header.deepest = levels.deepest as u8;
        header.top = levels.top as u8;
        if header.top > 0 {
            return Ok(Store::reduced(header, plan, budget, &levels));
        }
        let (width, height) = header.drawn_size();
        let mut frame = width as u128 * height as u128 * 3;
        if to_save {
            if let Plan::Png { scratch, .. } | Plan::Whole { scratch, .. } = &mut plan {
                on_disk |= unpacked_whole(&header, frame, *scratch, budget).is_err();
                if on_disk && header.turn != 1 {
                    *scratch = 0; // (the frame it is turned from: a scratch file's too)
                }
            }
            if on_disk {
                frame = 0;
            }
        }
        let workers = match &mut plan {
            Plan::Bands { scratch, .. } | Plan::Parallel { scratch, .. } => {
                work_fit(budget.ram, frame, header.band_h, width, 0, *scratch, budget.workers)
            }
            Plan::View { .. } => work_fit(budget.ram, frame, header.band_h, width, 0, 0, budget.workers),
            Plan::Png { png, scratch } => {
                // dfv_core's decoder holds more the more threads it unpacks
                // on: as many as there is room for (imaging.py:818-826).
                unpacked_whole(&header, frame, *scratch, budget)?;
                let room = (budget.ram as f64 - frame as f64) * WORK_SHARE;
                png.threads = crate::png::png_decode_threads(room, budget.workers);
                png.threads
            }
            Plan::Whole { scratch, .. } => {
                // The whole-file decoder runs without work_fit, but a frame
                // of its own counts against the share (design §4.4; the
                // "unpacked whole" check, imaging.py:841-857).
                unpacked_whole(&header, frame, *scratch, budget)?;
                budget.workers
            }
        };
        let bands = height.div_ceil(header.band_h) as usize;
        let scratch = match &plan {
            Plan::Bands { scratch, .. }
            | Plan::Whole { scratch, .. }
            | Plan::Parallel { scratch, .. }
            | Plan::Png { scratch, .. } => *scratch,
            Plan::View { .. } => 0,
        };
        let status = Status::new(bands, header.band_h);
        // The spread order (PHASE4_DESIGN 8.1): a big picture decoded band by
        // band, upright, with bands enough for a pass to spread over.
        let spread = in_any_order(&plan)
            && !matches!(plan, Plan::View { .. })
            && header.turn == 1
            && width as u64 * height as u64 > SPREAD_PX
            && bands >= 2 * SPREAD;
        status.spread.store(spread && !to_save, Ordering::Release);
        let holds = plan.holds();
        Ok(Store { header, plan: Mutex::new(Some(plan)), scratch, holds, workers, fits: AtomicUsize::new(usize::MAX), status, reading: Reading::default(), on_disk, scratch_beside: OnceLock::new(), marks: None, stamp: None, to_save: false, counted: OnceLock::new(), refused: spare::times() })
    }

    /// A store whose picture is held from level `top` down (P4-13): the
    /// workers are those there is room for beside the levels held and a band
    /// of level 0 each (`work_fit` with `top`, imaging.py:827-840); a decoder
    /// that unpacks the whole picture does so into a scratch file's mapping
    /// (`reduced::spill_frame`), not into memory.
    fn reduced(header: Header, mut plan: Plan, budget: Budget, levels: &LevelPlan) -> Store {
        let held = levels.held_bytes();
        let top = levels.top;
        let workers = match &mut plan {
            Plan::Bands { scratch, .. } | Plan::Parallel { scratch, .. } => {
                work_fit(budget.ram, held, header.band_h, header.width, top, *scratch, budget.workers)
            }
            Plan::View { .. } => work_fit(budget.ram, held, header.band_h, header.width, top, 0, budget.workers),
            Plan::Png { png, .. } => {
                let room = (budget.ram as f64 - held as f64) * WORK_SHARE;
                png.threads = crate::png::png_decode_threads(room, budget.workers);
                png.threads
            }
            Plan::Whole { .. } => budget.workers,
        };
        let scratch = match &plan {
            Plan::Bands { scratch, .. }
            | Plan::Whole { scratch, .. }
            | Plan::Parallel { scratch, .. }
            | Plan::Png { scratch, .. } => *scratch,
            Plan::View { .. } => 0,
        };
        let marks = if let Plan::Bands { fill, .. } = &plan { fill.marks() } else { None };
        let bands = header.height.div_ceil(header.band_h) as usize;
        // The held frame's rows per band: level `top`'s share of a band.
        let status = Status::new(bands, header.band_h >> top);
        let spread = in_any_order(&plan)
            && header.width as u64 * header.height as u64 > SPREAD_PX
            && bands >= 2 * SPREAD;
        status.spread.store(spread, Ordering::Release);
        let holds = plan.holds();
        Store { header, plan: Mutex::new(Some(plan)), scratch, holds, workers, fits: AtomicUsize::new(usize::MAX), status, reading: Reading::default(), on_disk: false, scratch_beside: OnceLock::new(), marks, stamp: None, to_save: false, counted: OnceLock::new(), refused: spare::times() }
    }

    /// The size of the frame the picture is held in (`Header::held_size`).
    pub fn held_size(&self) -> (u32, u32) {
        self.header.held_size()
    }

    /// A reader of level 0 for a picture held reduced (P4-13): its file
    /// planned again; None when the picture is held whole, or when its
    /// reader can't read a region (it is then shown at level `top`).
    pub fn region_reader(&self) -> Result<crate::reduced::RegionReader, Error> {
        if self.header.top == 0 {
            return Err(Error::internal("the picture is held whole"));
        }
        // (Planned as `open` plans: what is read here is never held reduced.
        // A kind of `big` is asked for its rows in any case.)
        let how = How { held: false, ..self.header.asked };
        // (Refused memory while it is planned, it isn't one that "can't read a region".)
        how::planning(how, || unless_no_memory(messages::NO_MEMORY_TO_READ, || crate::reduced::RegionReader::new(&self.header, Budget::now(), self.marks.as_ref())))
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// How many pages the file has, as far as they have been counted.
    pub fn pages(&self) -> Count {
        let h = &self.header;
        self.counted.get().copied().unwrap_or(Count { pages: h.pages, more: h.more_pages })
    }

    /// Its pages were counted before, when another of them was shown. (Of the same
    /// file: the caller has looked.)
    pub fn pages_known(&self, count: Count) {
        if self.header.more_pages && !count.more && count.pages >= self.header.pages {
            let _ = self.counted.set(count);
        }
    }

    /// `pages`, counted to the end if the open stopped before it: for `within`
    /// at most, and no longer than the load may go on (`Status::cancel`). The
    /// first call counts.
    pub fn count_pages(&self, within: Duration) -> Count {
        self.count_pages_until(within, self.status.cancel_flag())
    }

    /// The same, until `stop` isn't 0.
    pub fn count_pages_until(&self, within: Duration, stop: &AtomicI32) -> Count {
        if self.header.more_pages && self.counted.get().is_none() {
            match crate::tiff::pages::count(&self.header.file, within, stop) {
                // (Fewer than there were: it isn't the file that was opened.)
                Ok(count) if count.pages >= self.header.pages => drop(self.counted.set(count)),
                _ => {}
            }
        }
        self.pages()
    }

    /// Workers the load runs on at most.
    pub fn workers(&self) -> usize {
        self.workers.min(self.fits.load(Ordering::Relaxed))
    }

    /// The workers of a load by bands, by what is left when it begins: `budget.ram` is
    /// the PC's free memory, not what this process may still have, and the frame is
    /// there by now. (P6-W5c: 28 runs of a wide JPEG took 70 MB beside the picture, or were
    /// refused, where two do with 5.)
    fn room_now(&self, plan: &Plan) {
        if let (Plan::Bands { scratch, .. } | Plan::Parallel { scratch, .. }, Some(left)) = (plan, crate::sys::left()) {
            let h = &self.header;
            self.fits.store(work_fit(left, 0, h.band_h, h.width, h.top as u32, *scratch, self.workers), Ordering::Relaxed);
        }
    }

    /// Whether the load keeps several threads busy. (Of the decoders that read
    /// a file whole most don't, nor does the turning afterwards.)
    pub fn spreads(&self) -> bool {
        match &*self.plan.lock().unwrap_or_else(|p| p.into_inner()) {
            Some(Plan::Whole { decode, .. }) => decode.spreads() && self.header.turn == 1,
            _ => true,
        }
    }

    /// The memory the plan counts for each worker (or for the whole
    /// decode's own frame), beyond the picture: what `work_fit` was given.
    pub fn scratch(&self) -> u128 {
        self.scratch
    }

    /// The tasks of the load that each take `scratch`.
    pub fn tasks(&self) -> u32 {
        match &*self.plan.lock().unwrap_or_else(|p| p.into_inner()) {
            Some(Plan::Whole { .. } | Plan::Png { .. }) => 1,
            _ => self.header.coded_size().1.div_ceil(self.header.band_h),
        }
    }

    /// What the load holds besides, once (`Whole::holds`, `Fill::holds`).
    pub fn holds(&self) -> u64 {
        self.holds
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// The load found something missing or wrong, which is more than the open's
    /// own note on a sound file.
    pub(crate) fn flawed(&self) -> bool {
        self.status.warning().is_some_and(|w| self.header.note.as_ref() != Some(&w))
    }

    /// Load the bands in the spread order or not, whatever the size
    /// (PHASE4_DESIGN 8.1; the viewer's test mode and the engine bench).
    /// Call it before `load`; only a plan that decodes band by band, upright,
    /// uses it.
    pub fn set_spread(&self, on: bool) {
        self.status.spread.store(on, Ordering::Release);
    }

    /// Decode every row into `sink`, on the calling thread and dfv_core's
    /// pool. Blocks. Call it once per store: `status` follows this load,
    /// and the plan (with the file it maps) is dropped when it ends, before
    /// `status` says done. A second load gives an Internal error.
    pub fn load(&self, sink: &dyn RowSink) -> Result<Outcome, Error> {
        let started = Instant::now();
        self.status.started.get_or_init(|| started);
        if !sink.spread_ok() {
            // Rows that must come in order (a streaming encoder).
            self.status.spread.store(false, Ordering::Release);
        }
        let plan = lock(&self.plan).take();
        plan.iter().for_each(|plan| self.room_now(plan));
        // (A reader that panics must not leave those who wait on `status` waiting.)
        let result = or_no_memory(self.status.cancel_flag(), messages::NO_MEMORY_READ, || {
            self.reading.run(|| {
                Reading::take_in(self.status.cancel_flag());
                caught(|| match &plan {
                    Some(plan) if self.header.top > 0 => self.run_reduced(plan, sink),
                    Some(plan) => self.run(plan, sink),
                    None => Err(Error::internal("the picture has been loaded already")),
                })
            })
        });
        drop(plan);
        let result = self.still(result);
        let result = result.map(|o| match &self.header.note {
            // (This one is about a sound picture: a flaw goes before it.)
            Some(note) if note == messages::RAW_WITHOUT_JPEG => Outcome { warning: o.warning.or_else(|| Some(note.clone())), ..o },
            // (The note says more than a flaw found in the preview it is about.)
            Some(note) => Outcome { warning: Some(note.clone()), how: self.header.how.clone(), ..o },
            None => o,
        });
        // A picture with a flaw is shown with a warning, but not one that may be
        // whole in the file: its reader was refused memory, and made a flaw of it.
        let result = match result {
            Ok(Outcome { warning: Some(_), .. }) if self.header.note.is_none() && spare::times() != self.refused => {
                Err(Error::memory(messages::NO_MEMORY_READ))
            }
            other => other,
        };
        self.status.finish(&result, started.elapsed().as_secs_f64());
        result
    }

    /// Whether `load` has been called.
    pub(crate) fn was_loaded(&self) -> bool {
        lock(&self.plan).is_none()
    }

    /// The frame to load this picture into, as the viewer holds it: a new
    /// one (`Frame::new`, upright size), or for a picture shown straight
    /// from its file's mapping (`Plan::View`) a frame over that mapping,
    /// which keeps the file mapped and open while it lives. Call it before
    /// `load` (after it, every picture gets a new frame).
    pub fn frame(&self) -> Result<Frame, Error> {
        if self.header.top > 0 {
            // Held reduced: level `top` (P4-13).
            let (w, h) = self.held_size();
            return Frame::new(w, h);
        }
        if let Some(Plan::View { view }) = lock(&self.plan).as_ref() {
            return view.frame();
        }
        let (w, h) = self.held_size();
        self.whole_buffer(w, h)
    }

    /// The frame `export::save` loads this picture into: `frame`, but one of its
    /// own whenever there is memory for it, or when the file is saved `over`.
    pub(crate) fn frame_to_save(&self, over: bool) -> Result<Frame, Error> {
        let (w, h) = (self.header.width, self.header.height);
        match self.on_disk {
            false => Frame::new(w, h),
            true if over => self.whole_buffer(w, h),
            true => self.frame(),
        }
    }

    /// A load of a picture held reduced: level 0's rows go through a
    /// `LevelSink` into `sink`, which must be the held frame (`frame`).
    fn run_reduced(&self, plan: &Plan, sink: &dyn RowSink) -> Result<Outcome, Error> {
        let Some(out) = sink.as_frame() else {
            return Err(Error::internal("a picture held reduced is loaded into its held frame"));
        };
        let h = &self.header;
        let levels = crate::reduced::LevelSink::new(out, h.top as u32, h.width, h.height)?;
        match plan {
            Plan::Bands { fill, .. } => self.load_bands(fill.as_ref(), &levels),
            Plan::View { view } => self.load_bands(view.as_ref(), &levels),
            Plan::Parallel { jpeg, .. } => crate::jpeg::parallel::load(self, jpeg, &levels),
            Plan::Whole { decode, .. } => self.load_whole(decode.as_ref(), &levels),
            Plan::Png { png, .. } => crate::png::load(self, png, &levels),
        }
    }

    /// The frame a decoder that unpacks the whole picture decodes into
    /// before its rows are put into a sink that has none to give: a new one,
    /// or for a picture held reduced a scratch file's mapping (P4-13).
    pub(crate) fn whole_buffer(&self, w: u32, h: u32) -> Result<Frame, Error> {
        if self.header.top > 0 || self.on_disk {
            crate::reduced::spill_frame(w, h, self.scratch_beside.get().map(|p| p.as_path()))
        } else {
            Frame::new(w, h)
        }
    }

    /// Put every row of `buf` (a whole picture, `whole_buffer`) into `sink`
    /// a band at a time, letting each go from the working set once put.
    pub(crate) fn put_whole(&self, buf: &Frame, sink: &dyn RowSink) -> Result<(), Error> {
        let (w, h) = (buf.width(), buf.height());
        let row = w as usize * 3;
        if self.header.top == 0 {
            // Held whole: in one go, as before P4-13.
            // SAFETY: the decode into `buf` has ended; nothing writes it.
            return sink.put(0, unsafe { buf.rows_at(0, h) }, row);
        }
        let step = self.header.band_h.max(1);
        let mut y0 = 0;
        while y0 < h {
            let y1 = h.min(y0 + step);
            // SAFETY: the decode into `buf` has ended; nothing writes it.
            let rows = unsafe { buf.rows_at(y0, y1) };
            sink.put(y0, rows, row)?;
            buf.release_rows(y0, y1);
            y0 = y1;
        }
        buf.kept()
    }

    /// Allocate a Frame (upright size) and load into it.
    pub fn load_frame(&self) -> Result<(Frame, Outcome), Error> {
        let (w, h) = self.header.drawn_size();
        let frame = match Frame::new(w, h) {
            Ok(f) => f,
            Err(e) => {
                drop(lock(&self.plan).take());
                self.status.finish(&Err(e.clone()), 0.0);
                return Err(e);
            }
        };
        let outcome = self.load(&frame)?;
        Ok((frame, outcome))
    }

    /// Load in the background, as Python does (its daemon thread); `status()`
    /// follows it. Where no thread can be had it is loaded here and now.
    pub fn start(self: Arc<Self>, frame: Arc<Frame>) -> Loading {
        let thread = dfv_core::api::room_for_a_thread().and_then(|()| {
            let (store, frame) = (Arc::clone(&self), Arc::clone(&frame));
            std::thread::Builder::new().name("dfv-load".into()).spawn(move || drop(store.load(&*frame)))
        });
        if thread.is_err() {
            let _ = self.load(&*frame);
        }
        Loading(thread.ok())
    }

    fn run(&self, plan: &Plan, sink: &dyn RowSink) -> Result<Outcome, Error> {
        match plan {
            Plan::Bands { fill, .. } => self.load_bands(fill.as_ref(), sink),
            Plan::Whole { decode, .. } => self.load_whole(decode.as_ref(), sink),
            Plan::Parallel { jpeg, .. } => crate::jpeg::parallel::load(self, jpeg, sink),
            Plan::Png { png, .. } => crate::png::load(self, png, sink),
            Plan::View { view } => {
                let own = sink.as_frame().is_some_and(|f| f.is_view() && std::ptr::eq(f.as_ptr(), view.ptr()));
                if !own {
                    return self.load_bands(view.as_ref(), sink);
                }
                // The frame is the mapping: every row is in already (a test
                // sink may pace the bands, `RowSink::pace`).
                let band_h = self.header.band_h;
                for b in 0..self.status.bands() {
                    if self.status.cancelled() {
                        return Err(Error::cancelled());
                    }
                    let y0 = b as u32 * band_h;
                    sink.pace(y0, (y0 + band_h).min(self.header.height));
                    self.status.mark_band(b);
                }
                Ok(Outcome { warning: None, how: self.header.how.clone(), rows: self.header.height })
            }
        }
    }

    /// The whole picture decoded at once: straight into the sink's rows when
    /// it holds the picture upright, else into a buffer that is then `put`
    /// (turned through `Upright` into a Frame). No band is done until the
    /// decoder has finished (design §5.1, "Bands").
    pub(crate) fn load_whole(&self, decode: &dyn Whole, sink: &dyn RowSink) -> Result<Outcome, Error> {
        let h = &self.header;
        let (sw, sh) = h.coded_size();
        let row = sw as usize * 3;
        let cancel = self.status.cancel_flag();
        if self.status.cancelled() {
            return Err(Error::cancelled());
        }
        let warning = if h.turn == 1 {
            match sink.direct(0, sh) {
                Some(rows) if rows.stride == row => {
                    // Straight into the sink's rows: bands can be done as they land.
                    let marks = BandMarks {
                        status: &self.status,
                        band_h: h.band_h,
                        height: sh,
                        marked: AtomicUsize::new(0),
                        sink,
                    };
                    decode.decode_marking(rows.data, cancel, self.workers, &marks)?
                }
                Some(_) => return Err(Error::internal("rows to decode into are not packed")),
                None => {
                    let buf = self.whole_buffer(sw, sh)?;
                    let rows = buf.direct(0, sh).ok_or_else(|| Error::internal("a new frame refused its rows"))?;
                    let warning = decode.decode(rows.data, cancel, self.workers)?;
                    drop(rows);
                    self.put_whole(&buf, sink)?;
                    warning
                }
            }
        } else {
            let Some(frame) = sink.as_frame() else {
                return Err(Error::internal("a picture stored turned can only be loaded into a Frame"));
            };
            let upright = Upright::new(frame, h.turn, sw, sh)?;
            let stored = self.whole_buffer(sw, sh)?;
            let rows = stored.direct(0, sh).ok_or_else(|| Error::internal("a new frame refused its rows"))?;
            // No row is final before the end; a coarse look can be shown, turned.
            let look = LookOnly { status: &self.status, turn: h.turn, sink };
            let warning = decode.decode_marking(rows.data, cancel, self.workers, &look)?;
            drop(rows);
            self.turn_whole(&stored, &upright)?;
            warning
        };
        for b in 0..self.status.bands() {
            self.status.mark_band(b);
        }
        Ok(Outcome { warning, how: decode.how().unwrap_or_else(|| h.how.clone()), rows: h.drawn_size().1 })
    }

    /// Put a picture decoded as stored through `upright`: at once, or a stretch
    /// at a time when both are scratch files'.
    pub(crate) fn turn_whole(&self, stored: &Frame, upright: &Upright) -> Result<(), Error> {
        let (h, row) = (stored.height(), stored.stride());
        // (In memory only so that a cancel is seen soon.)
        let step = if self.on_disk { TURN_ROWS } else { 256 };
        for y0 in (0..h).step_by(step as usize) {
            if self.status.cancelled() {
                return Err(Error::cancelled());
            }
            let y1 = h.min(y0 + step);
            // SAFETY: the decode into `stored` has ended; nothing writes it.
            upright.put_or_stop(y0, unsafe { stored.rows_at(y0, y1) }, row, self.status.cancel_flag())?;
            stored.release_rows(y0, y1);
        }
        stored.kept()
    }

    /// Every band a task: decoded into the sink's own rows when it has them
    /// (`direct`), else into a buffer of the task's that is then `put`. A
    /// picture stored turned is decoded into the Frame through `Upright`,
    /// and its bands are done only when all of it is in (imaging.py:1583-1597).
    fn load_bands(&self, fill: &dyn Fill, sink: &dyn RowSink) -> Result<Outcome, Error> {
        let h = &self.header;
        let (sw, sh) = h.coded_size();
        let band_h = h.band_h;
        let tasks = sh.div_ceil(band_h) as usize;
        let cancel = self.status.cancel_flag();
        let row = sw as usize * 3;
        let workers = fill.workers(self.workers()).clamp(1, self.workers().max(1));
        let into_buffer = |target: &dyn RowSink, b: usize| -> Result<(), Error> {
            let y0 = b as u32 * band_h;
            let y1 = sh.min(y0 + band_h);
            if let Some(rows) = target.direct(y0, y1) {
                return fill.fill_or_stop(rows.data, rows.stride, y0, y1, cancel);
            }
            let mut buf = Vec::new();
            buf.try_reserve_exact((y1 - y0) as usize * row).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
            buf.resize((y1 - y0) as usize * row, 0);
            fill.fill_or_stop(&mut buf, row, y0, y1, cancel)?;
            target.put(y0, &buf, row)
        };
        if h.turn == 1 {
            // Rows that must arrive in order get one worker, which takes the bands in order.
            let workers = if sink.in_order() { 1 } else { workers };
            let band = |b: usize| {
                into_buffer(sink, b)?;
                self.status.mark_band(b);
                Ok(())
            };
            if self.status.spread() {
                // A big picture: a coarse whole first (PHASE4_DESIGN 8.1).
                run_tasks_in(&spread_order(tasks), workers, cancel, band)?;
            } else if fill.order() == Order::Up && !sink.in_order() {
                run_tasks_in(&Vec::from_iter((0..tasks).rev()), workers, cancel, band)?;
            } else {
                run_tasks(tasks, workers, cancel, band)?;
            }
        } else {
            let Some(frame) = sink.as_frame() else {
                return Err(Error::internal("a picture stored turned can only be loaded into a Frame"));
            };
            let upright = Upright::new(frame, h.turn, sw, sh)?;
            if self.on_disk {
                let per = TURN_ROWS.div_ceil(band_h);
                let stretch = |s: usize| {
                    let y0 = s as u32 * per * band_h;
                    let y1 = sh.min(y0 + per * band_h);
                    let mut buf = Vec::new();
                    buf.try_reserve_exact((y1 - y0) as usize * row).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
                    buf.resize((y1 - y0) as usize * row, 0);
                    let going_on = || if self.status.cancelled() { Err(Error::cancelled()) } else { Ok(()) };
                    for (i, part) in buf.chunks_mut(band_h as usize * row).enumerate() {
                        going_on()?;
                        let y = y0 + i as u32 * band_h;
                        fill.fill_or_stop(part, row, y, y1.min(y + band_h), cancel)?;
                    }
                    // (A part at a time, for a cancel: the pages stay in memory in between.)
                    for (i, part) in buf.chunks(TURN_ROWS.div_ceil(4) as usize * row).enumerate() {
                        going_on()?;
                        upright.put_or_stop(y0 + i as u32 * TURN_ROWS.div_ceil(4), part, row, cancel)?;
                    }
                    Ok(())
                };
                // (Two such buffers, of 4 KB for each column, and no more.)
                run_tasks(tasks.div_ceil(per as usize), workers.min(2), cancel, stretch)?;
            } else {
                run_tasks(tasks, workers, cancel, |b| into_buffer(&upright, b))?;
            }
            for b in 0..self.status.bands() {
                self.status.mark_band(b);
            }
        }
        if fill.opaque() {
            h.opaque.tell();
        }
        Ok(Outcome { warning: fill.warning(), how: h.how.clone(), rows: h.drawn_size().1 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::OnceLock;

    /// The fake planner's pixel: stripes that change with the row, the
    /// column and the band.
    fn stripe(y: u32, x: u32, band_h: u32) -> [u8; 3] {
        [(y % 251) as u8, ((x / 4) % 2 * 200) as u8, (y / band_h % 256) as u8]
    }

    type Hook = Box<dyn Fn(u32) + Send + Sync>;

    /// A test-only planner's plan: a striped pattern, with bands that fail,
    /// panic or wait on request.
    struct Stripes {
        width: u32,
        band_h: u32,
        fail: HashSet<u32>,
        panic_at: Option<u32>,
        slow: HashSet<u32>,
        filled: Mutex<Vec<u32>>,
        hook: Option<Hook>,
    }

    impl Stripes {
        fn new(width: u32, band_h: u32) -> Stripes {
            Stripes {
                width,
                band_h,
                fail: HashSet::new(),
                panic_at: None,
                slow: HashSet::new(),
                filled: Mutex::new(Vec::new()),
                hook: None,
            }
        }
    }

    impl Fill for Arc<Stripes> {
        fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
            let b = y0 / self.band_h;
            if let Some(hook) = &self.hook {
                hook(b);
            }
            if self.slow.contains(&b) {
                std::thread::sleep(Duration::from_millis(80));
            }
            if self.panic_at == Some(b) {
                panic!("stripes: band {b} blew up");
            }
            lock(&self.filled).push(b);
            if self.fail.contains(&b) {
                return Err(Error::damaged(format!("band {b} is damaged")));
            }
            for y in y0..y1 {
                let r = &mut rows[(y - y0) as usize * stride..];
                for x in 0..self.width {
                    r[x as usize * 3..x as usize * 3 + 3].copy_from_slice(&stripe(y, x, self.band_h));
                }
            }
            Ok(())
        }
    }

    const PLENTY: u64 = 64 << 30;

    fn header(w: u32, h: u32, band_h: u32, turn: u8) -> Header {
        let (w, h) = upright_size(turn, w, h);
        Header { width: w, height: h, turn, band_h, how: "stripes".into(), ..Header::new(Path::new("fake.png"), Kind::Png) }
    }

    fn store(stripes: &Arc<Stripes>, h: Header, workers: usize) -> Store {
        let plan = Plan::Bands { fill: Box::new(stripes.clone()), scratch: 0 };
        Store::with_plan(h, plan, Budget { ram: PLENTY, workers }).unwrap()
    }

    fn filled(s: &Stripes) -> Vec<u32> {
        let mut v = lock(&s.filled).clone();
        v.sort();
        v
    }

    #[test]
    fn band_count_is_ceil_of_height_over_band_h() {
        for (h, band_h, bands) in [(1000, 128, 8), (1024, 128, 8), (1025, 128, 9), (1, 128, 1), (300, 16, 19), (7, 7, 1)] {
            let s = Arc::new(Stripes::new(5, band_h));
            let st = store(&s, header(5, h, band_h, 1), 4);
            assert_eq!(st.status().bands(), bands, "h {h}, band_h {band_h}");
            assert_eq!(st.status().bands(), (h as f64 / band_h as f64).ceil() as usize);
        }
    }

    #[test]
    fn load_fills_every_row_and_marks_every_band() {
        let s = Arc::new(Stripes::new(37, 16));
        let st = store(&s, header(37, 300, 16, 1), 4);
        let status = st.status();
        assert_eq!((status.progress(), status.version(), status.done()), (0.0, 0, false));
        let (mut frame, outcome) = st.load_frame().unwrap();
        assert_eq!(outcome, Outcome { warning: None, how: "stripes".into(), rows: 300 });
        assert_eq!(filled(&s), (0..19).collect::<Vec<_>>());
        assert!((0..19).all(|b| status.band_done(b)));
        assert!(!status.band_done(19));
        assert_eq!(status.bands_left(), 0);
        assert_eq!(status.progress(), 1.0);
        assert_eq!(status.version(), 19 + 1, "one per band and one at the end");
        assert!(status.done() && status.error().is_none() && status.warning().is_none());
        assert!(status.load_seconds().is_some());
        let rows = frame.rows();
        for y in 0..300u32 {
            for x in 0..37u32 {
                let at = (y as usize * 37 + x as usize) * 3;
                assert_eq!(rows[at..at + 3], stripe(y, x, 16), "({y}, {x})");
            }
        }
    }

    #[test]
    fn ready_rows_only_for_complete_bands() {
        // Band 2 waits until the test has looked at the frame mid-load.
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let go_rx = Mutex::new(go_rx);
        let mut s = Stripes::new(6, 10);
        s.hook = Some(Box::new(move |b| {
            if b == 2 {
                let _ = lock(&go_rx).recv_timeout(Duration::from_secs(20));
            }
        }));
        let s = Arc::new(s);
        let st = Arc::new(store(&s, header(6, 45, 10, 1), 4));
        assert_eq!(st.status().band_h(), 10);
        let frame = Arc::new(Frame::new(6, 45).unwrap());
        let loading = st.clone().start(frame.clone());
        let status = st.status();
        let t = Instant::now();
        while !(status.band_done(0) && status.band_done(1) && status.band_done(3) && status.band_done(4)) {
            assert!(t.elapsed() < Duration::from_secs(20), "bands 0, 1, 3 and 4 never came");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Rows of done bands are there, with the right pixels.
        let rows = frame.ready_rows(status, 5, 20).expect("bands 0 and 1 are done");
        assert_eq!(rows.len(), 15 * 6 * 3);
        assert_eq!(rows[..3], stripe(5, 0, 10));
        assert_eq!(rows[(14 * 6 + 5) * 3..(14 * 6 + 6) * 3], stripe(19, 5, 10));
        assert!(frame.ready_rows(status, 30, 45).is_some(), "bands 3 and 4");
        // Any row of band 2 (rows 20..30) makes the range not ready.
        assert!(frame.ready_rows(status, 19, 21).is_none());
        assert!(frame.ready_rows(status, 29, 30).is_none());
        assert!(frame.ready_rows(status, 0, 45).is_none());
        // Empty and outside ranges.
        assert!(frame.ready_rows(status, 7, 7).is_none());
        assert!(frame.ready_rows(status, 40, 46).is_none());
        go_tx.send(()).unwrap();
        loading.join().unwrap();
        assert_eq!(frame.ready_rows(status, 0, 45).map(|r| r.len()), Some(45 * 6 * 3));
    }

    #[test]
    fn first_band_time_is_set_by_the_first_band() {
        let s = Arc::new(Stripes::new(9, 8));
        let st = store(&s, header(9, 100, 8, 1), 4);
        assert_eq!(st.status().first_band_at(), None);
        let before = Instant::now();
        st.load_frame().unwrap();
        let after = Instant::now();
        let first = st.status().first_band_at().expect("a band was done");
        assert!(before <= first && first <= after);
    }

    /// A sink without rows of its own, that wants them in order.
    struct Collect {
        got: Mutex<Vec<(u32, Vec<u8>)>>,
        in_order: bool,
    }

    impl RowSink for Collect {
        fn put(&self, y0: u32, rows: &[u8], stride: usize) -> Result<(), Error> {
            assert_eq!(stride, 4 * 3);
            lock(&self.got).push((y0, rows.to_vec()));
            Ok(())
        }
        fn in_order(&self) -> bool {
            self.in_order
        }
    }

    #[test]
    fn put_sinks_get_every_row() {
        for in_order in [false, true] {
            let s = Arc::new(Stripes::new(4, 8));
            let st = store(&s, header(4, 50, 8, 1), 8);
            let sink = Collect { got: Mutex::new(Vec::new()), in_order };
            st.load(&sink).unwrap();
            let mut got = lock(&sink.got).clone();
            let starts: Vec<u32> = got.iter().map(|g| g.0).collect();
            if in_order {
                assert_eq!(starts, (0..50).step_by(8).collect::<Vec<_>>());
            }
            got.sort();
            let all: Vec<u8> = got.into_iter().flat_map(|g| g.1).collect();
            let want: Vec<u8> = (0..50).flat_map(|y| (0..4).flat_map(move |x| stripe(y, x, 8))).collect();
            assert_eq!(all, want);
            assert_eq!(st.status().version(), 7 + 1);
        }
    }

    #[test]
    fn progress_goes_from_0_to_1() {
        let s = Arc::new(Stripes { slow: (0..12).collect(), ..Stripes::new(8, 4) });
        let st = Arc::new(store(&s, header(8, 48, 4, 1), 2));
        assert_eq!(st.status().progress(), 0.0);
        let frame = Arc::new(Frame::new(8, 48).unwrap());
        let job = st.clone().start(frame.clone());
        let mut seen = vec![st.status().progress()];
        while !st.status().wait_timeout(Duration::from_millis(5)) {
            seen.push(st.status().progress());
        }
        job.join().unwrap();
        seen.push(st.status().progress());
        assert_eq!(seen[0], 0.0);
        assert_eq!(*seen.last().unwrap(), 1.0);
        assert!(seen.windows(2).all(|w| w[0] <= w[1]), "progress went back: {seen:?}");
        assert!(seen.iter().any(|&p| p > 0.0 && p < 1.0), "no progress seen between: {seen:?}");
        assert_eq!(st.status().version(), 12 + 1);
        let mut frame = Arc::try_unwrap(frame).ok().unwrap();
        assert_eq!(frame.rows()[(47 * 8 + 5) * 3..(47 * 8 + 6) * 3], stripe(47, 5, 4));
    }

    #[test]
    fn wait_change_wakes_on_a_band_and_times_out_without_one() {
        let status = Arc::new(Status::new(4, BAND));
        // A version already past `seen`: at once.
        status.mark_band(0);
        let t = Instant::now();
        assert_eq!(status.wait_change(0, Duration::from_secs(30)), 1);
        assert!(t.elapsed() < Duration::from_secs(5));
        // Nothing happens: the timeout, and the same version.
        let t = Instant::now();
        assert_eq!(status.wait_change(1, Duration::from_millis(60)), 1);
        assert!(t.elapsed() >= Duration::from_millis(60));
        // A band marked on another thread wakes it long before the timeout.
        let marker = {
            let status = Arc::clone(&status);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                status.mark_band(2);
            })
        };
        let t = Instant::now();
        assert_eq!(status.wait_change(1, Duration::from_secs(30)), 2);
        assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
        marker.join().unwrap();
        // A band marked twice changes nothing.
        status.mark_band(2);
        assert_eq!(status.version(), 2);
        // The end of the load wakes it too.
        let finisher = {
            let status = Arc::clone(&status);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                status.finish(&Ok(Outcome { warning: None, how: String::new(), rows: 0 }), 0.1);
            })
        };
        let t = Instant::now();
        assert_eq!(status.wait_change(2, Duration::from_secs(30)), 3);
        assert!(t.elapsed() < Duration::from_secs(10));
        finisher.join().unwrap();
        // Done: at once, whatever `seen` is.
        let t = Instant::now();
        assert_eq!(status.wait_change(3, Duration::from_secs(30)), 3);
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn wait_change_follows_a_load_band_by_band() {
        let s = Arc::new(Stripes { slow: (0..6).collect(), ..Stripes::new(8, 4) });
        let st = Arc::new(store(&s, header(8, 24, 4, 1), 1));
        let frame = Arc::new(Frame::new(8, 24).unwrap());
        let job = st.clone().start(frame.clone());
        let status = st.status();
        let mut seen = 0;
        let mut versions = vec![];
        while !status.done() {
            let v = status.wait_change(seen, Duration::from_secs(30));
            if v != seen {
                versions.push(v);
                // Every band up to the version is done (one worker, in order).
                let marked = (v as usize).min(6);
                assert!((0..marked).all(|b| status.band_done(b)), "version {v}");
            }
            seen = v;
        }
        job.join().unwrap();
        assert_eq!(status.version(), 7);
        assert!(versions.len() >= 3, "too few changes seen: {versions:?}");
        assert!(versions.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn resets_count_every_start_again() {
        let status = Status::new(3, BAND);
        assert_eq!(status.resets(), 0);
        status.mark_band(0);
        status.mark_band(1);
        status.reset_bands();
        assert_eq!(status.resets(), 1);
        assert!((0..3).all(|b| !status.band_done(b)));
        assert_eq!(status.bands_left(), 3);
        assert_eq!(status.version(), 2, "a start again is not a change of version");
        status.reset_bands();
        assert_eq!(status.resets(), 2);
    }

    #[test]
    fn band_marks_mark_whole_bands_and_start_again() {
        let status = Status::new(4, 10); // 4 bands of 10 rows, 35 rows
        let sink = Frame::new(1, 1).unwrap();
        let marks = BandMarks { status: &status, band_h: 10, height: 35, marked: AtomicUsize::new(0), sink: &sink };
        marks.again(); // nothing marked: no reset
        assert_eq!(status.resets(), 0);
        marks.rows_done(9);
        assert!(!status.band_done(0));
        marks.rows_done(20);
        assert!(status.band_done(0) && status.band_done(1) && !status.band_done(2));
        marks.rows_done(15); // (never back)
        assert!(status.band_done(1));
        marks.rows_done(35); // the last band is short
        assert!((0..4).all(|b| status.band_done(b)));
        assert_eq!(status.version(), 4);
        marks.again();
        assert_eq!(status.resets(), 1);
        assert_eq!(status.bands_left(), 4);
        marks.rows_done(10);
        assert!(status.band_done(0) && !status.band_done(1));
    }

    /// P4-7: a coarse look is kept while the load runs (`looks` goes up and
    /// waiters wake; `version` does not), turned upright as the rows are, and
    /// let go when the load ends.
    #[test]
    fn a_coarse_look_while_loading() {
        let status = Status::new(2, 10);
        assert!(status.coarse().is_none() && status.coarse_at().is_none());
        // 3 x 2, pixel (x, y) = [x, y, 7].
        let look = Coarse { width: 3, height: 2, rgb: (0..2).flat_map(|y| (0..3).flat_map(move |x| [x, y, 7])).collect() };
        let sink = Frame::new(1, 1).unwrap();
        let marks = BandMarks { status: &status, band_h: 10, height: 20, marked: AtomicUsize::new(0), sink: &sink };
        marks.coarse(look.clone());
        assert_eq!((status.version(), status.looks()), (0, 1), "a look is not a version");
        assert_eq!(status.coarse().as_deref(), Some(&look));
        assert!(status.coarse_at().is_some() && !status.band_done(0), "a look makes no row final");
        // Turned: every pixel where `upright_at` puts the picture's.
        for turn in 1..=8u8 {
            let u = look.clone().upright(turn).unwrap();
            assert_eq!((u.width, u.height), upright_size(turn, 3, 2), "turn {turn}");
            for y in 0..2u32 {
                for x in 0..3u32 {
                    let (uy, ux) = upright_at(turn, y, x, 3, 2);
                    let at = ((uy * u.width + ux) * 3) as usize;
                    assert_eq!(&u.rgb[at..at + 3], &[x as u8, y as u8, 7], "turn {turn} ({x}, {y})");
                }
            }
        }
        let turned = Status::new(1, 10);
        LookOnly { status: &turned, turn: 6, sink: &sink }.coarse(look.clone());
        assert_eq!(turned.coarse().as_deref(), look.clone().upright(6).as_ref());
        status.finish(&Ok(Outcome { warning: None, how: String::new(), rows: 20 }), 0.1);
        assert!(status.coarse().is_none(), "the look goes with the load");
        marks.coarse(look.clone());
        assert!(status.coarse().is_none(), "no look after the end");
        // A look wakes a waiter, whose version is then unchanged.
        let waiting = Status::new(2, 10);
        let t0 = Instant::now();
        std::thread::scope(|sc| {
            sc.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                waiting.set_coarse(look);
            });
            assert_eq!(waiting.wait_change(0, Duration::from_secs(30)), 0);
        });
        assert!(t0.elapsed() < Duration::from_secs(10) && waiting.looks() == 1);
    }

    #[test]
    fn cancel_stops_remaining_tasks() {
        for workers in [1, 4] {
            let me: Arc<OnceLock<std::sync::Weak<Store>>> = Arc::new(OnceLock::new());
            let to_cancel = me.clone();
            let hook: Hook = Box::new(move |b| {
                if b == 5 {
                    to_cancel.get().and_then(|w| w.upgrade()).unwrap().status().cancel();
                } else if b > 5 {
                    // Bands that take a while, so that those started before the
                    // cancel came can't have run far ahead of band 5.
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            let s = Arc::new(Stripes { hook: Some(hook), ..Stripes::new(3, 2) });
            let st = Arc::new(store(&s, header(3, 200, 2, 1), workers));
            me.set(Arc::downgrade(&st)).unwrap();
            let e = st.load_frame().err().unwrap();
            assert_eq!(e.kind, ErrorKind::Cancelled);
            let ran = filled(&s);
            if workers == 1 {
                assert_eq!(ran, (0..=5).collect::<Vec<_>>());
            } else {
                assert!((0..=5).all(|b| ran.contains(&b)));
                assert!(ran.len() < 40, "{} bands ran after a cancel at band 5", ran.len());
            }
            let status = st.status();
            assert!(status.cancelled() && status.done());
            assert!(status.error().is_none(), "a cancel is not an error, as in Python");
            assert!(status.load_seconds().is_none());
            assert!(status.bands_left() >= 100 - ran.len());
            assert!(status.progress() < 1.0);
        }
    }

    #[test]
    fn lowest_failing_task_is_the_error() {
        // Band 3 fails late, band 7 at once; both are under way together: 3 waits until 7
        // has begun. (Beside other tests the shared threads may come after seconds.)
        let begun = Arc::new((Mutex::new(false), Condvar::new()));
        let told = begun.clone();
        let hook: Hook = Box::new(move |b| match b {
            3 => drop(told.1.wait_timeout_while(lock(&told.0), Duration::from_secs(60), |begun| !*begun)),
            7 => {
                *lock(&told.0) = true;
                told.1.notify_all();
            }
            _ => {}
        });
        let s = Arc::new(Stripes { fail: [3, 7].into(), slow: [3].into(), hook: Some(hook), ..Stripes::new(10, 4) });
        let st = store(&s, header(10, 80, 4, 1), 8);
        let e = st.load_frame().err().unwrap();
        assert_eq!(e.kind, ErrorKind::Damaged);
        assert_eq!(e.reason, "band 3 is damaged");
        let ran = filled(&s);
        assert!([0, 1, 2, 3, 7].iter().all(|b| ran.contains(b)), "{ran:?}");
        let status = st.status();
        assert!((0..3).all(|b| status.band_done(b)));
        assert!(!status.band_done(3) && !status.band_done(7));
        assert_eq!(status.error().unwrap().reason, "band 3 is damaged");
        assert!(status.done());
    }

    #[test]
    fn spread_from_100_mp_for_band_plans() {
        // Over 100 MP, upright, 32 bands or more: spread (PHASE4_DESIGN 8.1).
        let s = Arc::new(Stripes::new(10001, 128));
        assert!(store(&s, header(10001, 10000, 128, 1), 4).status().spread());
        assert!(!store(&s, header(10000, 10000, 128, 1), 4).status().spread(), "100 MP exactly");
        assert!(!store(&s, header(10001, 10000, 128, 6), 4).status().spread(), "stored turned");
        assert!(!store(&s, header(40000, 3000, 128, 1), 4).status().spread(), "24 bands");
        let small = store(&s, header(10, 80, 4, 1), 4);
        assert!(!small.status().spread());
        small.set_spread(true);
        assert!(small.status().spread());
    }

    #[test]
    fn a_spread_load_takes_the_bands_in_its_order_with_the_same_pixels() {
        let (w, h, band_h) = (13, 400, 4); // 100 bands
        let s = Arc::new(Stripes::new(w, band_h));
        let st = store(&s, header(w, h, band_h, 1), 1);
        st.set_spread(true);
        let status = st.status();
        assert!(!status.look_in() && !status.first_pass_in());
        let (mut frame, outcome) = st.load_frame().unwrap();
        assert_eq!(outcome.rows, h);
        // One worker: exactly the spread order.
        assert_eq!(*lock(&s.filled), spread_order(100).iter().map(|&b| b as u32).collect::<Vec<_>>());
        assert!(status.first_pass_in() && status.bands_left() == 0);
        let rows = frame.rows();
        for y in 0..h {
            for x in 0..w {
                let at = (y as usize * w as usize + x as usize) * 3;
                assert_eq!(rows[at..at + 3], stripe(y, x, band_h), "({y}, {x})");
            }
        }
        // The same picture on many workers, and from a load in index order.
        let s2 = Arc::new(Stripes::new(w, band_h));
        let st2 = store(&s2, header(w, h, band_h, 1), 8);
        st2.set_spread(true);
        let (mut f2, _) = st2.load_frame().unwrap();
        let s3 = Arc::new(Stripes::new(w, band_h));
        let (mut f3, _) = store(&s3, header(w, h, band_h, 1), 8).load_frame().unwrap();
        assert!(f2.rows() == rows && f3.rows() == rows);
    }

    #[test]
    fn a_spread_load_shows_its_first_pass_before_the_rest() {
        // A hook stops the load at the first band past the first pass: by
        // then every 4th band (FIRST_SPREAD) is in and no other.
        let seen: Arc<Mutex<Option<(bool, bool, Vec<usize>)>>> = Arc::new(Mutex::new(None));
        let st_cell: Arc<OnceLock<Arc<Store>>> = Arc::new(OnceLock::new());
        let (seen2, cell2) = (seen.clone(), st_cell.clone());
        let hook: Hook = Box::new(move |b| {
            if b % FIRST_SPREAD != 0 && lock(&seen2).is_none() {
                let st = cell2.get().unwrap().status();
                let done: Vec<usize> = (0..st.bands()).filter(|&i| st.band_done(i)).collect();
                *lock(&seen2) = Some((st.first_pass_in(), st.look_in(), done));
            }
        });
        let s = Arc::new(Stripes { hook: Some(hook), ..Stripes::new(5, 4) });
        let st = Arc::new(store(&s, header(5, 4 * 64, 4, 1), 1));
        st.set_spread(true);
        let _ = st_cell.set(st.clone());
        st.load_frame().unwrap();
        let (pass_in, look, done) = lock(&seen).clone().unwrap();
        assert!(pass_in && look);
        assert_eq!(done, (0..64).filter(|b| b % 4 == 0).collect::<Vec<_>>());
    }

    #[test]
    fn a_spread_load_keeps_the_lowest_failing_band() {
        // Band 32 (first pass) fails at once; band 5 (last pass) much later
        // in the order: the error is band 5's, as in index order.
        let s = Arc::new(Stripes { fail: [5, 32].into(), ..Stripes::new(10, 4) });
        let st = store(&s, header(10, 4 * 64, 4, 1), 4);
        st.set_spread(true);
        let e = st.load_frame().err().unwrap();
        assert_eq!(e.reason, "band 5 is damaged");
        let ran = filled(&s);
        assert!((0..=5).all(|b| ran.contains(&b)), "{ran:?}");
        assert!((0..5).all(|b| st.status().band_done(b)));
    }

    #[test]
    fn an_in_order_sink_is_never_spread() {
        let s = Arc::new(Stripes::new(4, 8));
        let st = store(&s, header(4, 8 * 40, 8, 1), 8);
        st.set_spread(true);
        let sink = Collect { got: Mutex::new(Vec::new()), in_order: true };
        st.load(&sink).unwrap();
        assert!(!st.status().spread());
        let ys: Vec<u32> = lock(&sink.got).iter().map(|(y, _)| *y).collect();
        assert_eq!(ys, (0..40).map(|b| b * 8).collect::<Vec<_>>());
    }

    #[test]
    fn a_panic_in_a_task_becomes_internal() {
        let s = Arc::new(Stripes { panic_at: Some(2), ..Stripes::new(6, 4) });
        let st = store(&s, header(6, 40, 4, 1), 4);
        let e = st.load_frame().err().unwrap();
        assert_eq!(e.kind, ErrorKind::Internal);
        assert_eq!(e.reason, "internal error in dfv_engine: stripes: band 2 blew up");
        assert_eq!(st.status().error().unwrap().kind, ErrorKind::Internal);
        assert!(st.status().done());
    }

    #[test]
    fn turned_pictures_are_loaded_upright() {
        // Stored 7 x 20; every turn lands each stored pixel where upright_at says.
        for turn in 1..=8u8 {
            let s = Arc::new(Stripes::new(7, 4));
            let st = store(&s, header(7, 20, 4, turn), 3);
            assert_eq!(st.header().stored_size(), (7, 20));
            let (mut frame, outcome) = st.load_frame().unwrap();
            assert_eq!(outcome.rows, st.header().height);
            let (fw, fh) = (frame.width(), frame.height());
            assert_eq!((fw, fh), upright_size(turn, 7, 20));
            let rows = frame.rows();
            for y in 0..20 {
                for x in 0..7 {
                    let (uy, ux) = crate::sink::upright_at(turn, y, x, 7, 20);
                    let at = (uy as usize * fw as usize + ux as usize) * 3;
                    assert_eq!(rows[at..at + 3], stripe(y, x, 4), "turn {turn} ({y}, {x})");
                }
            }
            assert_eq!(st.status().bands_left(), 0);
            assert_eq!(st.status().version(), st.status().bands() as u64 + 1);
        }
        // A turned picture needs a Frame.
        let s = Arc::new(Stripes::new(4, 8));
        let st = store(&s, header(4, 8, 8, 6), 2);
        let sink = Collect { got: Mutex::new(Vec::new()), in_order: false };
        assert_eq!(st.load(&sink).err().unwrap().kind, ErrorKind::Internal);
    }

    #[test]
    fn plan_rules() {
        let s = Arc::new(Stripes::new(4, 8));
        let plan = || Plan::Bands { fill: Box::new(s.clone()), scratch: 0 };
        let budget = Budget { ram: PLENTY, workers: 8 };
        let e = Store::with_plan(header(0, 8, 8, 1), plan(), budget).err().unwrap();
        assert_eq!((e.kind, e.reason.as_str()), (ErrorKind::Value, messages::NO_PIXELS));
        // Too big to hold whole.
        let e = Store::with_plan(header(5184, 3456, 128, 1), plan(), Budget { ram: 50_000_000, workers: 8 }).err().unwrap();
        assert_eq!((e.kind, e.final_), (ErrorKind::TooBig, true));
        assert_eq!(e.reason, messages::too_big_to_hold(5184, 3456, 71_593_632.0, 30_000_000.0));
        let st = Store::with_plan(header(5184, 3456, 128, 1), plan(), budget).unwrap();
        assert_eq!((st.header().deepest, st.header().top, st.workers()), (4, 0, 8));
        // Workers are cut to the room each one's scratch leaves (work_fit):
        // with just enough memory to hold the levels, (ram - frame) / 2 is
        // 32,787,504 bytes, room for 3 decoders of 10 MB.
        let held = LevelPlan::new(5184, 3456, PLENTY, false).held_bytes();
        assert_eq!(held, 71_593_632);
        let ram = (held as f64 / 0.6) as u64 + 1;
        let plan = Plan::Bands { fill: Box::new(s.clone()), scratch: 10_000_000 };
        let st = Store::with_plan(header(5184, 3456, 128, 1), plan, Budget { ram, workers: 8 }).unwrap();
        assert_eq!(st.header().top, 0);
        assert_eq!(st.workers(), 3);
        assert_eq!(st.workers(), work_fit(ram, 5184 * 3456 * 3, 128, 5184, 0, 10_000_000, 8));
    }

    #[test]
    fn open_until_the_planners_come() {
        let dir = std::env::temp_dir().join(format!("dfv_t7_store_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let budget = Budget { ram: PLENTY, workers: 4 };
        let e = Store::open(&dir.join("gone.jpg"), budget).err().unwrap();
        assert_eq!((e.kind, e.reason.as_str()), (ErrorKind::FileNotFound, messages::GONE));
        let p = dir.join("notes.jpg");
        std::fs::write(&p, b"just some words, not a picture at all").unwrap();
        let e = Store::open(&p, budget).err().unwrap();
        assert_eq!((e.kind, e.reason.as_str(), e.final_), (ErrorKind::Unreadable, messages::NOT_A_PICTURE, true));
        let p = dir.join("a.jpg");
        std::fs::write(&p, b"\xff\xd8\xff\xe0\0\x10JFIF\0").unwrap();
        let e = Store::open(&p, budget).err().unwrap();
        assert_eq!(e.kind, ErrorKind::Unreadable);
        // libjpeg reads no picture in it, nor do Python's other readers (P5-7):
        // their words, as Python gives them (checked 2026-12-21).
        assert_eq!(e.reason, messages::unreadable_kind(Kind::Jpeg.display_name()));
        assert_eq!(
            e.said,
            [
                "libvips: premature end of JPEG image",
                "libvips: JPEG datastream contains no image",
                "Pillow: Truncated File Read",
                "imagecodecs: JPEG datastream contains no image"
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_how_is_open_with_choices() {
        let p = std::env::temp_dir().join(format!("dfv_open_how_{}.ppm", std::process::id()));
        std::fs::write(&p, b"P6 2 1 255\n\x01\x02\x03\x04\x05\x06").unwrap();
        let budget = Budget { ram: PLENTY, workers: 4 };
        let open = Store::open(&p, budget).unwrap();
        assert_eq!((open.header().pages, open.header().asked), (1, How::default()));
        // What a picture has no use for changes nothing.
        let how = How { camera_preview: true, size: Some((9, 9)), ..How::default() };
        let same = Store::open_how(&p, budget, how).unwrap();
        assert_eq!(*same.header(), Header { asked: how, ..open.header().clone() });
        let e = Store::open_how(&p, budget, How { page: 1, ..How::default() }).err().unwrap();
        assert_eq!(e.reason, how::no_such_page(1, 1).reason);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn header_paths() {
        let h = Header::new(Path::new("x/y.png"), Kind::Png);
        assert!(h.path.is_absolute());
        assert_eq!(h.file, long_path(Path::new("x/y.png")));
        assert_eq!(h.path, short_path(&h.file));
        assert_eq!((h.turn, h.bits, h.band_h), (1, 8, BAND));
    }

    #[cfg(windows)]
    #[test]
    fn header_paths_as_image_store_names_them() {
        // ImageStore.__init__: path = short_path(abspath(p)), file =
        // long_path(path). Expected values printed by the .venv Python
        // (formats.short_path / long_path, 2026-12-12).
        let cases = [
            (r"\\?\C:\a\b.png", r"C:\a\b.png", r"C:\a\b.png"),
            (r"\\?\UNC\srv\sh\b.png", r"\\srv\sh\b.png", r"\\srv\sh\b.png"),
            (r"\\?\C:\a\..\b.png", r"C:\b.png", r"C:\b.png"),
        ];
        for (given, path, file) in cases {
            let h = Header::new(Path::new(given), Kind::Png);
            assert_eq!((h.path.as_path(), h.file.as_path()), (Path::new(path), Path::new(file)), "{given}");
        }
        // A long one gets (or keeps) the prefix for opening, not for showing.
        let long = format!(r"C:\{}\b.png", "d".repeat(250));
        for given in [long.clone(), format!(r"\\?\{long}")] {
            let h = Header::new(Path::new(&given), Kind::Png);
            assert_eq!(h.path, PathBuf::from(&long), "{given}");
            assert_eq!(h.file, PathBuf::from(format!(r"\\?\{long}")), "{given}");
        }
    }

    /// A whole-file decoder of the stripes (stored rows, one go).
    struct WholeStripes(u32, u32);

    /// A reader with a fault of its own.
    struct Panics;

    impl Whole for Panics {
        fn decode(&self, _out: &mut [u8], _cancel: &AtomicI32, _workers: usize) -> Result<Option<String>, Error> {
            panic!("a fault")
        }
    }

    /// It is an error like others, and those who wait for the picture hear of it.
    #[test]
    fn a_reader_that_panics_ends_the_load() {
        let mut header = Header::new(Path::new("fault.tif"), Kind::Tiff);
        (header.width, header.height) = (64, 64);
        let store = Store::with_plan(header, Plan::Whole { decode: Box::new(Panics), scratch: 0 }, Budget { ram: 1 << 30, workers: 2 }).unwrap();
        let e = store.load_frame().map(|_| ()).unwrap_err();
        assert_eq!(e.kind, crate::ErrorKind::Internal, "{e:?}");
        assert!(store.status().done() && store.status().error().is_some());
        let planned = Store::of_planned(Budget { ram: 1 << 30, workers: 2 }, || panic!("a fault"));
        assert_eq!(planned.err().map(|e| e.kind), Some(crate::ErrorKind::Internal));
    }

    impl Whole for WholeStripes {
        fn decode(&self, out: &mut [u8], _cancel: &AtomicI32, _workers: usize) -> Result<Option<String>, Error> {
            for y in 0..self.1 {
                for x in 0..self.0 {
                    let at = (y as usize * self.0 as usize + x as usize) * 3;
                    out[at..at + 3].copy_from_slice(&stripe(y, x, 128));
                }
            }
            Ok(None)
        }
    }

    /// The stripes as stored, `w` x `h`, halved `top` times (the level a
    /// reduced store holds).
    fn stripes_level(w: u32, h: u32, top: u32) -> Vec<u8> {
        let img: Vec<u8> = (0..h).flat_map(|y| (0..w).flat_map(move |x| stripe(y, x, 128))).collect();
        let mut f = Frame::new(w, h).unwrap();
        f.put(0, &img, w as usize * 3).unwrap();
        let levels = f.build_levels(top).unwrap();
        levels[top as usize - 1].data.clone()
    }

    /// P4-13 (PHASE4_DESIGN 9): a picture whose levels don't fit is refused
    /// only where level 0 is wanted whole (`open`);
    /// a store that may hold it reduced (`open_held`) holds level `top` and
    /// down, for every plan that hands rows over (bands, a view of the
    /// file, a whole-file decoder through a scratch file).
    #[test]
    fn too_big_for_memory_is_held_reduced_not_handed_on() {
        let (w, h) = (1500u32, 1000u32);
        // Room for level 1 and down but not level 0: top 1.
        let ram = (LevelPlan::new(w, h, PLENTY, false).held_bytes() as f64 / 0.6 * 0.5) as u64;
        assert_eq!(LevelPlan::new(w, h, ram, false).top, 1);
        let budget = Budget { ram, workers: 4 };
        let s = Arc::new(Stripes::new(w, 128));
        let bands = || Plan::Bands { fill: Box::new(s.clone()), scratch: 0 };
        let e = Store::with_plan(header(w, h, 128, 1), bands(), budget).err().unwrap();
        assert!(e.kind == ErrorKind::TooBig && e.final_ && e.reason.contains("needs about"), "{e:?}");
        for turn in [1u8, 6] {
            let plans: Vec<(&str, Plan)> = vec![
                ("bands", bands()),
                ("whole", Plan::Whole { decode: Box::new(WholeStripes(w, h)), scratch: 0 }),
            ];
            for (name, plan) in plans {
                let st = Store::with_plan_as(header(w, h, 128, turn), plan, budget, Hold::Reduced)
                    .unwrap_or_else(|e| panic!("{name} turn {turn}: {e:?}"));
                let hd = st.header();
                // Held as stored (turn 1), as Python does.
                assert_eq!((hd.top, hd.turn, hd.width, hd.height), (1, 1, w, h), "{name} turn {turn}");
                assert_eq!(st.held_size(), (w / 2, h / 2));
                assert_eq!(st.status().band_h(), 64, "the held frame's rows per band");
                let frame = st.frame().unwrap();
                assert_eq!((frame.width(), frame.height()), (w / 2, h / 2));
                let mut frame = frame;
                st.load(&frame).unwrap();
                assert!(st.status().bands_left() == 0 && st.status().error().is_none());
                assert_eq!(frame.rows(), &stripes_level(w, h, 1)[..], "{name} turn {turn}");
            }
        }
        // Less memory: deeper.
        let st = Store::with_plan_as(header(w, h, 128, 1), bands(), Budget { ram: ram / 8, workers: 4 }, Hold::Reduced).unwrap();
        assert!(st.header().top >= 2);
        let mut frame = st.frame().unwrap();
        st.load(&frame).unwrap();
        assert_eq!(frame.rows(), &stripes_level(w, h, st.header().top as u32)[..]);
        // A reduced store is loaded into its held frame only.
        let st = Store::with_plan_as(header(w, h, 128, 1), bands(), budget, Hold::Reduced).unwrap();
        assert_eq!(st.load(&Frame::new(w, h).unwrap()).err().unwrap().kind, ErrorKind::Internal);
    }

    /// The levels of a picture shown from its file count from level 1
    /// (level 0 is the file's): held whole while they fit.
    #[test]
    fn levels_over_a_file_leave_level_0_out() {
        let (w, h) = (4000u32, 3000u32);
        let all = LevelPlan::new(w, h, PLENTY, false);
        let ram = ((all.held_bytes() - all.size(0)) as f64 / 0.6) as u64 + 16;
        assert!(LevelPlan::new(w, h, ram, false).top > 0);
        assert_eq!(LevelPlan::over_file(w, h, ram).top, 0);
        let tight = LevelPlan::over_file(w, h, ram / 3);
        assert!(tight.top >= 2, "{tight:?}");
        assert!(tight.held_bytes() as f64 <= ram as f64 / 3.0 * 0.6);
    }
}
