//! CMYK pictures brought to sRGB, as Python brings them (PHASE5_DESIGN 4.8).
//!
//! Python has a rule for each reader that gives it the inks:
//!
//! - **The plain rule**: `rgb = (255 - ink) * (255 - black) / 255`,
//!   the profile not looked at. For what is read whole: TIFFs by tifffile
//!   (`imaging._plan_whole_tiff`), Photoshop files and Windows' codecs
//!   (`formats._inks_to_rgb8`), each ported with its reader.
//! - **Pillow's** (`pillow`), nearly the same: arithmetic-coded JPEGs, and
//!   Photoshop files the viewer's own reader gives up on.
//! - **By a profile** (`Inks`): the picture's own, else a general one. For the
//!   JPEGs and TIFFs Python reads with libvips. Worked out here from the
//!   published standards, and within 1 level of what Python shows
//!   (PHASE6_DESIGN 9.6, P6-R6b: how near, and why not nearer).
//!
//! `cmyk.icc` is libvips' built-in CMYK profile ("Chemical proof", by Graeme
//! W. Gill: "Released into the public domain. No Warranty, Use at your own
//! risk."), cut down to what a conversion reads: its header, its name and
//! copyright, and its A2B table (`tests/fixtures/make_cmyk_profile.py`).

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::icc::Icc;
use super::lcms::{blend, inverse, linear_interp, srgb_colorants};
use super::{intent, lcms_header, pipe, LCMS_2_20};
use crate::budget::worker_count;
use crate::error::Error;
use crate::room;
use crate::work::{spread, workers_for_in};

static CMYK_ICC: &[u8] = include_bytes!("cmyk.icc");

/// Pillow's `convert("RGB")` of a CMYK picture (`cmyk2rgb`, Convert.c): what
/// a CMYK JPEG or Photoshop file is shown as where Pillow is its reader.
pub fn pillow(inks: [u8; 4]) -> [u8; 3] {
    let paper = 255 - inks[3] as u32;
    [0, 1, 2].map(|c| {
        // MULDIV255
        let t = inks[c] as u32 * paper + 128;
        (paper - (((t >> 8) + t) >> 8)) as u8
    })
}

// -- The way of a picture's inks ------------------------------------------------------

/// Why a picture's own profile isn't used, or not as it is meant to be, for
/// the words "This file is slightly damaged (...)".
const UNREADABLE: &str = "its colour profile can't be read, so a general one is used";
const TOO_NEW: &str = "its colour profile is of a newer kind than is known here, so a general one is used";
const NO_TABLE: &str = "its colour profile has no table that fits, so a general one is used";
const NOT_INKS: &str = "its colour profile isn't one for four inks, so a general one is used";
const OTHER_TABLE: &str = "its colour profile lacks the table for exact colours, so another of its tables is used";
/// All that `Inks::said` can say.
pub const SAID: [&str; 5] = [UNREADABLE, TOO_NEW, NO_TABLE, NOT_INKS, OTHER_TABLE];

/// How a CMYK picture is brought to sRGB by a profile, found once a picture.
///
/// The profile's own stages, joined by `pipe::link_inks`, are sampled into a
/// table of XYZ, 17 nodes an ink (`pipe::inks16`); between its nodes a colour
/// is found as Little CMS finds it, to the last of its 16 bits. From there it
/// is one matrix (`to_linear`) and sRGB's curve (`curve`), both worked out
/// here from the published standards.
///
/// The table is made at the load (`ready`): there are threads for it, and the
/// load can be cancelled. That of a picture's own profile is made before, on the
/// pool too: whether the profile may be used is seen by what it paints.
///
/// Where no way leads from the profile (it is damaged, for other inks, a
/// device link) the general one is used and that is said. libvips shows the
/// first three inks as red, green and blue then, a picture in wild colours
/// (P5-9).
pub struct Inks {
    way: Way,
    said: Option<&'static str>,
}

/// A profile's way to XYZ, and the table of it once that is made.
struct Way {
    icc: Cow<'static, [u8]>,
    intent: usize,
    stages: Vec<pipe::Stage>,
    table: OnceLock<Arc<Table>>,
}

impl std::fmt::Debug for Inks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inks").field("said", &self.said).finish()
    }
}

/// Pixels a part of `frame8` has: 1 ms of one thread here and a few on a
/// slow PC, so a cancelled load ends soon.
const PART: usize = 1 << 17;
/// Pixels that are worth one more thread.
const PER_WORKER: usize = 1 << 19;

impl Inks {
    /// For a CMYK picture that carries `icc`.
    pub fn new(icc: Option<&[u8]>) -> Result<Inks, Error> {
        Inks::of(icc, true)
    }

    /// `new`, whatever the inks come out as: what LittleCMS makes of the
    /// profile. (The tests compare it with LittleCMS itself.)
    pub fn way(icc: Option<&[u8]>) -> Result<Inks, Error> {
        Inks::of(icc, false)
    }

    fn of(icc: Option<&[u8]>, sensible: bool) -> Result<Inks, Error> {
        let own = icc.filter(|icc| !icc.is_empty()).map(|icc| own(icc, sensible));
        let said = match own {
            Some(Ok((way, said))) => return Ok(Inks { way, said }),
            Some(Err(why)) => Some(why),
            None => None,
        };
        let way = Way::of(Cow::Borrowed(CMYK_ICC), pipe::RELATIVE).ok_or_else(|| Error::internal("the general profile for inks can't be read"))?;
        Ok(Inks { way, said })
    }

    /// Have the table made, on `workers` threads of the pool at most, unless
    /// it is there. (Whoever asks for colours before that waits for one.)
    pub fn ready(&self, workers: usize, cancel: &AtomicI32) -> Result<(), Error> {
        self.way.table(workers, cancel).map(|_| ())
    }

    /// (Without room for it no colours come, and what comes of that isn't used.)
    fn table(&self) -> Option<&Table> {
        room::or_left_out(self.way.table(1, &AtomicI32::new(0)))
    }

    /// Why the picture's own profile isn't used, or not as it is meant to be.
    pub fn said(&self) -> Option<&str> {
        self.said
    }

    /// 8-bit samples, four a pixel, to 8-bit RGB. `paper`: the samples say
    /// how much paper shows, not how much ink there is (every CMYK JPEG).
    pub fn rgb8(&self, px: &[u8], paper: bool, rgb: &mut [u8]) {
        let turn = if paper { 0xFF } else { 0 };
        if let Some(table) = self.table() {
            table.run::<false>(Level::best(), px, turn, rgb);
        }
    }

    /// 16-bit samples (two bytes each, machine order), four a pixel, to
    /// 8-bit RGB.
    pub fn rgb16(&self, px: &[u8], rgb: &mut [u8]) {
        if let Some(table) = self.table() {
            table.run::<true>(Level::best(), px, 0, rgb);
        }
    }

    /// A whole picture of 8-bit samples (`rgb8`) on the engine's pool, on
    /// `cap` threads at most. `cancel` is looked at before every part.
    pub fn frame8(&self, px: &[u8], paper: bool, rgb: &mut [u8], cap: usize, cancel: &AtomicI32) -> Result<(), Error> {
        let table = self.way.table(cap, cancel)?;
        let turn = if paper { 0xFF } else { 0 };
        let workers = workers_for_in(rgb.len() / 3, PER_WORKER, cap);
        let parts: Vec<_> = px.chunks(PART * 4).zip(rgb.chunks_mut(PART * 3)).map(|p| Mutex::new(Some(p))).collect();
        let stopped = AtomicBool::new(false);
        spread(parts.len(), workers, |i| {
            if cancel.load(Ordering::Relaxed) != 0 {
                stopped.store(true, Ordering::Relaxed);
                return;
            }
            // Each part is handed out once.
            if let Some((px, rgb)) = parts[i].lock().unwrap_or_else(|p| p.into_inner()).take() {
                table.run::<false>(Level::best(), px, turn, rgb);
            }
        });
        if stopped.into_inner() {
            return Err(Error::cancelled());
        }
        Ok(())
    }
}

/// The way of a picture's own profile, and what is said of it; or why it has
/// none that can be used. `sensible`: nor one that is not `believable`.
fn own(icc: &[u8], sensible: bool) -> Result<(Way, Option<&'static str>), &'static str> {
    let head = lcms_header(icc).ok_or(UNREADABLE)?;
    if head.version > LCMS_2_20 {
        return Err(TOO_NEW);
    }
    // ("4CLR": four inks that it doesn't name; its table knows them.)
    let linked = [b"link", b"abst", b"nmcl"].iter().any(|c| &icc[12..16] == *c);
    if linked || !matches!(&icc[16..20], b"CMYK" | b"4CLR") {
        return Err(NOT_INKS);
    }
    let intent = intent(icc, &head).ok_or(NO_TABLE)?;
    if !matches!(&icc[20..24], b"XYZ " | b"Lab ") {
        return Err(UNREADABLE);
    }
    // (Without room for either the general profile would be used: what comes of that isn't.)
    let kept = room::or_left_out(room::copied(icc)).ok_or(UNREADABLE)?;
    let way = Way::of(Cow::Owned(kept), intent).ok_or(UNREADABLE)?;
    if sensible {
        // (`How::cpus`: others are converted beside this one.)
        let workers = match crate::how::asked().cpus { 0 => worker_count(), cpus => cpus };
        let table = room::or_left_out(way.table(workers, &AtomicI32::new(0))).ok_or(UNREADABLE)?;
        if !believable(table, &icc[16..20] == b"CMYK") {
            return Err(UNREADABLE);
        }
    }
    Ok((way, (intent != pipe::RELATIVE).then_some(OTHER_TABLE)))
}

/// Whether a picture may go by `table`: no ink has to be light and nearly
/// neutral, all of it dark, and the way from paper to black has to go down
/// without a jump back and stay near grey. Of the coloured inks (`named`: they
/// are cyan, magenta and yellow, in that order) each has to darken the paper,
/// without getting dark itself, and hold back its own light the most. A damaged
/// table is read as well as it goes, and paints wild colours (as
/// `super::believable` has it for RGB).
fn believable(table: &Table, named: bool) -> bool {
    const STEPS: usize = 17;
    let shown = |ink: &dyn Fn(u8) -> [u8; 4]| {
        let px: Vec<u8> = (0..STEPS).flat_map(|i| ink((i * 255 / (STEPS - 1)) as u8)).collect();
        let mut rgb = vec![0u8; STEPS * 3];
        table.run::<false>(Level::Plain, &px, 0, &mut rgb);
        rgb.chunks_exact(3).map(|c| [c[0] as i32, c[1] as i32, c[2] as i32]).collect::<Vec<_>>()
    };
    let light = |c: &[i32; 3]| c.iter().sum::<i32>() / 3;
    let spread = |c: &[i32; 3]| c.iter().max().unwrap() - c.iter().min().unwrap();
    // (How far it climbs back anywhere on the way.)
    let climbs = |way: &[[i32; 3]]| {
        let mut least = i32::MAX;
        way.iter().map(|c| { least = least.min(light(c)); light(c) - least }).max().unwrap()
    };
    let all = shown(&|v| [v; 4]);
    if light(&all[0]) < 150 || spread(&all[0]) > 80 || light(&all[STEPS - 1]) > 110 || climbs(&all) > 32 {
        return false;
    }
    if !named {
        return true;
    }
    let black = shown(&|v| [0, 0, 0, v]);
    if light(&black[STEPS - 1]) > 135 || climbs(&black) > 32 || black.iter().any(|c| spread(c) > 100) {
        return false;
    }
    (0..3).all(|own| {
        let way = shown(&|v| std::array::from_fn(|i| if i == own { v } else { 0 }));
        let full = &way[STEPS - 1];
        light(full) >= 70 && climbs(&way) <= 32 && full[own] < 200 && full.iter().all(|&v| v >= full[own])
    })
}

/// The table made last, and the profile and intent it is of: making one takes
/// some 15 ms of one thread, more than a small picture takes to open, and one
/// picture after another has the same profile (or none, which is the general one).
/// (A profile of more than `KEPT` bytes isn't kept.)
static LAST: Mutex<Option<(Vec<u8>, usize, Arc<Table>)>> = Mutex::new(None);

const KEPT: usize = 4 << 20;

impl Way {
    /// The way from `icc` by `intent`; None when none leads from it.
    fn of(icc: Cow<'static, [u8]>, intent: usize) -> Option<Way> {
        let head = lcms_header(&icc)?;
        let mut stages = pipe::link_inks(&Icc { data: &icc, tags: &head.tags }, head.version, intent).ok()?;
        pipe::pre_optimize(&mut stages);
        Some(Way { icc, intent, stages, table: OnceLock::new() })
    }

    /// Its table, made if it isn't there; an error when `cancel` came first or there
    /// is no memory for it.
    fn table(&self, workers: usize, cancel: &AtomicI32) -> Result<&Table, Error> {
        if let Some(table) = self.table.get() {
            return Ok(table);
        }
        let table = self.make(workers, cancel)?;
        Ok(self.table.get_or_init(|| table))
    }

    /// The last one made if that is it, else a new one.
    fn make(&self, workers: usize, cancel: &AtomicI32) -> Result<Arc<Table>, Error> {
        let last = || LAST.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((of, by, table)) = &*last() {
            if *by == self.intent && *of == *self.icc {
                return Ok(table.clone());
            }
        }
        let table = Arc::new(Table::new(&pipe::inks16(&self.stages, workers, cancel)?)?);
        // (Without room for the profile it is only not kept.)
        if let Some(icc) = (self.icc.len() <= KEPT).then(|| room::copied(&self.icc).ok()).flatten() {
            *last() = Some((icc, self.intent, table.clone()));
        }
        Ok(table)
    }
}

// -- From XYZ to sRGB -----------------------------------------------------------------

/// A linear value is a whole number of this many parts of 1.0, 31 bits: the
/// upper 12 say in which part of the curve it is, the rest where in it.
const ONE: f64 = (1u64 << (12 + REST)) as f64;
const REST: u32 = 19;
const PARTS: usize = 1 << 12;

/// XYZ as the table has it (32768 is 1.0, against D50) to linear red, green
/// and blue in parts of `ONE`, by column: what X adds to each, then Y, then Z.
///
/// Two steps in one. Bradford's method takes a colour seen under D50 to one
/// that looks the same under D65: both whites are turned into the answers of
/// three cones, and the cones' answers of the colour are scaled by the
/// ratios, B(D50, D65). IEC 61966-2-1 gives sRGB's three primaries and its
/// white, D65, so the matrix P whose columns are red, green and blue in XYZ;
/// its inverse takes XYZ to linear sRGB. Together that is P^-1 B(D50, D65).
/// As scaling by a ratio is undone by scaling by its inverse, B(D50, D65) is
/// B(D65, D50)^-1, and the whole is (B(D65, D50) P)^-1: the inverse of
/// sRGB's primaries brought to D50 (`srgb_colorants`). White, D50 itself,
/// comes out as 1, 1, 1.
fn to_linear() -> [[f64; 4]; 3] {
    let m = inverse(&srgb_colorants()).expect("sRGB's primaries are not in one plane");
    [0, 1, 2].map(|xyz| [m[0][xyz], m[1][xyz], m[2][xyz], 0.0].map(|v| v * (ONE / 32768.0)))
}

/// sRGB's curve (IEC 61966-2-1), from parts of `ONE` to 8 bits.
fn level(v: u32) -> u32 {
    let l = v as f64 / ONE;
    let e = if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
    (e * 255.0).round() as u32
}

/// Close to the first value of level `n` (1 to 255): the curve backwards, from
/// where rounding goes up to n.
fn near(n: u32) -> u32 {
    let e = (n as f64 - 0.5) / 255.0;
    let l = if e <= 12.92 * 0.0031308 { e / 12.92 } else { ((e + 0.055) / 1.055).powf(2.4) };
    (l * ONE) as u32
}

/// The first value of level `n`, by `level`'s own word.
fn begins(n: u32) -> u32 {
    let mut v = near(n);
    while level(v) < n {
        v += 1;
    }
    while level(v - 1) >= n {
        v -= 1;
    }
    v
}

/// The curve as a table that gives what `level` gives for every one of the
/// 2^31 values, by one look and one sum.
///
/// The curve rises by at most 12.92 x 255 = 3295 levels from 0 to 1, so in
/// 1/4096 it passes from one level to the next once at most. A part that
/// starts at level n holds n x 2^19, and where the next level begins in it,
/// at `rest` r, it holds (n + 1) x 2^19 - r: with a value's own rest added,
/// the sum's upper bits are the level.
///
/// Made from the 255 places where a level begins (0.1 ms), not by a search in
/// each part (10 ms): the first picture of a process waits for it.
fn curve() -> &'static [u32; PARTS] {
    static CURVE: OnceLock<Box<[u32; PARTS]>> = OnceLock::new();
    CURVE.get_or_init(|| {
        let mut parts = Box::new([0; PARTS]);
        let (mut n, mut next) = (0, begins(1));
        for (i, part) in parts.iter_mut().enumerate() {
            let first = (i as u32) << REST;
            while next <= first {
                n += 1;
                next = if n < 255 { begins(n + 1) } else { u32::MAX };
            }
            *part = ((n + 1) << REST) - (next - first).min(1 << REST);
        }
        parts
    })
}

// -- The table ------------------------------------------------------------------------

/// Nodes an ink has.
const NODES: u32 = pipe::GRID_CMYK as u32;
/// From a node to the next one of each ink: cyan moves quickest, so that the
/// two nodes it lies between are read at once.
const STEP: [u32; 4] = [1, NODES, NODES * NODES, NODES * NODES * NODES];
/// Room for the 17^4 nodes, up to a power of two: an index cut to its bits
/// never misses it. (What lies behind the nodes is never written, so it takes
/// no memory.)
const ROOM: usize = 1 << 17;
/// Numbers in the table: X, Y, Z and an unused 0 a node, and one node more, as
/// two are read at once.
const NUMBERS: usize = (ROOM + 1) * 4;

struct Table {
    xyz: Box<[u16; NUMBERS]>,
    linear: [[f64; 4]; 3],
    curve: &'static [u32; PARTS],
}

/// Pixels worked on together.
const BLOCK: usize = 64;

/// Where the colours of a block lie in the table.
struct Ways {
    /// The nodes on the way from the first of a colour's cell to the last
    /// (magenta, yellow and black; each with the next one of cyan behind it).
    at: [[u32; BLOCK]; 4],
    /// The rests of those three inks from the greatest to the least, and
    /// cyan's: how far they are from their node to the next, of 65536.
    rest: [[u32; BLOCK]; 4],
}

impl Ways {
    fn new() -> Ways {
        Ways { at: [[0; BLOCK]; 4], rest: [[0; BLOCK]; 4] }
    }

    /// For the pixels of `px`, a block at most: 16-bit samples or (not
    /// `WIDE`) 8-bit ones, turned over by `turn` = 0xFF.
    ///
    /// Little CMS's way (`pipe::Clut::eval`): between two nodes of the first
    /// ink in a straight line, and in the other three through the tetrahedron
    /// that the falling order of their rests names. Here a rest and the step
    /// to the ink's next node are one number, the rest above, and three such
    /// numbers in falling order are the way. (Equal rests: either way gives
    /// the same sum.)
    #[inline(always)]
    fn find<const WIDE: bool>(&mut self, px: &[u8], turn: u8) {
        let mut inks = [[0u32; BLOCK]; 4];
        if WIDE {
            for (i, p) in px.chunks_exact(8).enumerate().take(BLOCK) {
                for (k, ink) in inks.iter_mut().enumerate() {
                    ink[i] = u16::from_ne_bytes([p[2 * k], p[2 * k + 1]]) as u32;
                }
            }
        } else {
            let turn = u32::from_ne_bytes([turn; 4]);
            let mut four = [0u32; BLOCK];
            for (v, p) in four.iter_mut().zip(px.chunks_exact(4)) {
                *v = u32::from_le_bytes([p[0], p[1], p[2], p[3]]) ^ turn;
            }
            for (k, ink) in inks.iter_mut().enumerate() {
                for (ink, v) in ink.iter_mut().zip(&four) {
                    *ink = (v >> (8 * k) & 0xFF) * 257;
                }
            }
        }
        // (Loops of a few steps on numbers side by side, which the compiler
        // turns into ones that take four or eight at once.)
        let mut first = [0u32; BLOCK];
        for (ink, step) in inks.iter_mut().zip(STEP) {
            for (ink, first) in ink.iter_mut().zip(&mut first) {
                let at = place(*ink);
                *first += (at >> 16) * step;
                *ink = at << 16 | step;
            }
        }
        let [c, m, y, k] = &inks;
        for i in 0..BLOCK {
            let most = m[i].max(y[i]).max(k[i]);
            let least = m[i].min(y[i]).min(k[i]);
            let mid = m[i] ^ y[i] ^ k[i] ^ most ^ least;
            let second = first[i] + (most & 0xFFFF);
            let third = second + (mid & 0xFFFF);
            let last = third + (least & 0xFFFF);
            self.at[0][i] = first[i];
            self.at[1][i] = second;
            self.at[2][i] = third;
            self.at[3][i] = last;
            self.rest[0][i] = most >> 16;
            self.rest[1][i] = mid >> 16;
            self.rest[2][i] = least >> 16;
            self.rest[3][i] = c[i] >> 16;
        }
    }
}

/// Where an ink of `amount` (16 bits) is between its nodes: the node above 16
/// bits of rest. `to_fixed_domain(16 * amount)` without its division, which
/// comes to the same for every amount (a test looks at each).
#[inline(always)]
fn place(amount: u32) -> u32 {
    let a = amount * (NODES - 1);
    a + ((a + 0x8000 + (a >> 16)) >> 16)
}

/// Which copy of the loop runs. All give the same pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Level {
    Plain,
    #[cfg(target_arch = "x86_64")]
    Sse41,
    #[cfg(target_arch = "x86_64")]
    Avx2,
}

impl Level {
    fn best() -> Level {
        #[cfg(target_arch = "x86_64")]
        match dfv_core::api::cpu_level() {
            3.. => return Level::Avx2,
            2 => return Level::Sse41,
            _ => {}
        }
        Level::Plain
    }
}

impl Table {
    /// `nodes`: `pipe::inks16`'s, the last ink moving quickest.
    fn new(nodes: &[[u16; 4]]) -> Result<Table, Error> {
        let mut xyz: Box<[u16; NUMBERS]> = room::filled::<u16>(NUMBERS)?.into_boxed_slice().try_into().expect("NUMBERS of them");
        let n = NODES as usize;
        for (i, node) in xyz.chunks_exact_mut(4).take(nodes.len()).enumerate() {
            let [c, m, y, k] = STEP.map(|s| i / s as usize % n);
            node.copy_from_slice(&nodes[((c * n + m) * n + y) * n + k]);
        }
        Ok(Table { xyz, linear: to_linear(), curve: curve() })
    }

    fn run<const WIDE: bool>(&self, level: Level, px: &[u8], turn: u8, rgb: &mut [u8]) {
        match level {
            Level::Plain => self.plain::<WIDE>(px, turn, rgb),
            // SAFETY: `Level::best` names these only on a CPU that has them.
            #[cfg(target_arch = "x86_64")]
            Level::Sse41 => unsafe { self.sse41::<WIDE>(px, turn, rgb) },
            #[cfg(target_arch = "x86_64")]
            Level::Avx2 => unsafe { self.avx2::<WIDE>(px, turn, rgb) },
        }
    }

    /// Node `at` and the next one of cyan.
    #[inline(always)]
    fn two(&self, at: u32) -> &[u16; 8] {
        let at = at as usize % ROOM * 4;
        self.xyz[at..at + 8].try_into().expect("eight numbers")
    }

    fn plain<const WIDE: bool>(&self, px: &[u8], turn: u8, rgb: &mut [u8]) {
        let mut ways = Ways::new();
        let bytes = if WIDE { 8 } else { 4 };
        for (px, rgb) in px.chunks(BLOCK * bytes).zip(rgb.chunks_mut(BLOCK * 3)) {
            ways.find::<WIDE>(px, turn);
            for (i, out) in rgb.chunks_exact_mut(3).enumerate() {
                let [w1, w2, w3, w4] = [0, 1, 2, 3].map(|k| ways.rest[k][i]);
                let v: [u32; 8] = blend([0, 1, 2, 3].map(|k| self.two(ways.at[k][i])), [w1, w2, w3]);
                let xyz = [0, 1, 2].map(|c| linear_interp(w4 as i32, v[c] as i32, v[c + 4] as i32) as f64);
                for (c, out) in out.iter_mut().enumerate() {
                    let l = xyz[0] * self.linear[0][c] + xyz[1] * self.linear[1][c] + xyz[2] * self.linear[2][c];
                    // To the nearest whole number, as the other two round: 2^52
                    // more leaves no bit for a fraction.
                    let v = (l.clamp(0.0, ONE - 1.0) + 4_503_599_627_370_496.0).to_bits() as u32;
                    *out = ((self.curve[(v >> REST) as usize % PARTS] + (v & ((1 << REST) - 1))) >> REST) as u8;
                }
            }
        }
    }

    /// `plain`, with the eight numbers of two nodes in two registers.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn sse41<const WIDE: bool>(&self, px: &[u8], turn: u8, rgb: &mut [u8]) {
        use std::arch::x86_64::*;
        let mut ways = Ways::new();
        let bytes = if WIDE { 8 } else { 4 };
        let half = _mm_set1_epi32(0x8001);
        let (zero, one) = (_mm_setzero_pd(), _mm_set1_pd(ONE - 1.0));
        let linear = self.linear.map(|m| [_mm_loadu_pd(m.as_ptr()), _mm_loadu_pd(m.as_ptr().add(2))]);
        for (px, rgb) in px.chunks(BLOCK * bytes).zip(rgb.chunks_mut(BLOCK * 3)) {
            ways.find::<WIDE>(px, turn);
            let n = rgb.len() / 3;
            for i in 0..n {
                let v = [0, 1, 2, 3].map(|k| {
                    let v = _mm_loadu_si128(self.two(ways.at[k][i]).as_ptr().cast());
                    [_mm_cvtepu16_epi32(v), _mm_unpackhi_epi16(v, _mm_setzero_si128())]
                });
                let w = [0, 1, 2, 3].map(|k| _mm_set1_epi32(ways.rest[k][i] as i32));
                let [a, b] = [0, 1].map(|h| {
                    let part = |k: usize| _mm_mullo_epi32(_mm_sub_epi32(v[k + 1][h], v[k][h]), w[k]);
                    let sum = _mm_add_epi32(_mm_add_epi32(part(0), part(1)), _mm_add_epi32(part(2), half));
                    let sum = _mm_srai_epi32::<16>(_mm_add_epi32(sum, _mm_srai_epi32::<16>(sum)));
                    _mm_blend_epi16::<0xAA>(_mm_add_epi32(v[0][h], sum), _mm_setzero_si128())
                });
                let xyz = between(a, b, w[3]);
                let (xy, z) = (_mm_cvtepi32_pd(xyz), _mm_cvtepi32_pd(_mm_unpackhi_epi64(xyz, xyz)));
                let (x, y, z) = (_mm_unpacklo_pd(xy, xy), _mm_unpackhi_pd(xy, xy), _mm_unpacklo_pd(z, z));
                let [rg, b] = [0, 1].map(|h| {
                    let l = _mm_add_pd(_mm_mul_pd(x, linear[0][h]), _mm_mul_pd(y, linear[1][h]));
                    let l = _mm_add_pd(l, _mm_mul_pd(z, linear[2][h]));
                    _mm_cvtpd_epi32(_mm_min_pd(_mm_max_pd(l, zero), one))
                });
                self.put(_mm_unpacklo_epi64(rg, b), i + 1 < n, rgb.as_mut_ptr().add(3 * i));
            }
        }
    }

    /// `sse41`, with the eight numbers in one register.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn avx2<const WIDE: bool>(&self, px: &[u8], turn: u8, rgb: &mut [u8]) {
        use std::arch::x86_64::*;
        let mut ways = Ways::new();
        let bytes = if WIDE { 8 } else { 4 };
        let half = _mm256_set1_epi32(0x8001);
        let (zero, one) = (_mm256_setzero_pd(), _mm256_set1_pd(ONE - 1.0));
        let linear = self.linear.map(|m| _mm256_loadu_pd(m.as_ptr()));
        for (px, rgb) in px.chunks(BLOCK * bytes).zip(rgb.chunks_mut(BLOCK * 3)) {
            ways.find::<WIDE>(px, turn);
            let n = rgb.len() / 3;
            for i in 0..n {
                let v = [0, 1, 2, 3].map(|k| _mm256_cvtepu16_epi32(_mm_loadu_si128(self.two(ways.at[k][i]).as_ptr().cast())));
                let part = |k: usize| {
                    _mm256_mullo_epi32(_mm256_sub_epi32(v[k + 1], v[k]), _mm256_set1_epi32(ways.rest[k][i] as i32))
                };
                let sum = _mm256_add_epi32(_mm256_add_epi32(part(0), part(1)), _mm256_add_epi32(part(2), half));
                let sum = _mm256_srai_epi32::<16>(_mm256_add_epi32(sum, _mm256_srai_epi32::<16>(sum)));
                let ab = _mm256_blend_epi16::<0xAA>(_mm256_add_epi32(v[0], sum), _mm256_setzero_si256());
                let (a, b) = (_mm256_castsi256_si128(ab), _mm256_extracti128_si256::<1>(ab));
                let xyz = _mm256_cvtepi32_pd(between(a, b, _mm_set1_epi32(ways.rest[3][i] as i32)));
                let x = _mm256_mul_pd(_mm256_permute4x64_pd::<0x00>(xyz), linear[0]);
                let y = _mm256_mul_pd(_mm256_permute4x64_pd::<0x55>(xyz), linear[1]);
                let z = _mm256_mul_pd(_mm256_permute4x64_pd::<0xAA>(xyz), linear[2]);
                let l = _mm256_add_pd(_mm256_add_pd(x, y), z);
                let v = _mm256_cvtpd_epi32(_mm256_min_pd(_mm256_max_pd(l, zero), one));
                self.put(v, i + 1 < n, rgb.as_mut_ptr().add(3 * i));
            }
        }
    }

    /// Red, green and blue in parts of `ONE` through the curve to `to`: three
    /// bytes, or where there are `more` behind them four, which is quicker.
    #[cfg(target_arch = "x86_64")]
    #[inline]
    #[target_feature(enable = "sse4.1,ssse3")]
    unsafe fn put(&self, v: std::arch::x86_64::__m128i, more: bool, to: *mut u8) {
        use std::arch::x86_64::*;
        let part = _mm_srli_epi32::<{ REST as i32 }>(v);
        let rest = _mm_and_si128(v, _mm_set1_epi32((1 << REST) - 1));
        let rg = _mm_cvtsi128_si64(part) as u64;
        let look = |part: u64| self.curve[part as usize % PARTS] as i32;
        let held = _mm_cvtsi32_si128(look(rg));
        let held = _mm_insert_epi32::<1>(held, look(rg >> 32));
        let held = _mm_insert_epi32::<2>(held, look(_mm_extract_epi32::<2>(part) as u64));
        let level = _mm_srli_epi32::<{ REST as i32 }>(_mm_add_epi32(held, rest));
        let rgb = _mm_cvtsi128_si32(_mm_shuffle_epi8(level, _mm_set1_epi32(0x0C08_0400))).to_le_bytes();
        if more {
            to.cast::<[u8; 4]>().write(rgb);
        } else {
            to.cast::<[u8; 3]>().write([rgb[0], rgb[1], rgb[2]]);
        }
    }
}

/// `linear_interp` of four numbers of 16 bits.
#[cfg(target_arch = "x86_64")]
#[inline]
#[target_feature(enable = "sse4.1")]
unsafe fn between(
    a: std::arch::x86_64::__m128i,
    b: std::arch::x86_64::__m128i,
    rest: std::arch::x86_64::__m128i,
) -> std::arch::x86_64::__m128i {
    use std::arch::x86_64::*;
    let way = _mm_add_epi32(_mm_mullo_epi32(_mm_sub_epi32(b, a), rest), _mm_set1_epi32(0x8000));
    _mm_blend_epi16::<0xAA>(_mm_add_epi32(a, _mm_srli_epi32::<16>(way)), _mm_setzero_si128())
}

#[cfg(test)]
mod tests {
    use super::super::lcms::to_fixed_domain;
    use super::*;

    #[test]
    fn pillows_rule() {
        // Pillow 13.0.0's own answers.
        assert_eq!(pillow([0; 4]), [255; 3]);
        assert_eq!(pillow([255, 0, 0, 0]), [0, 255, 255]);
        assert_eq!(pillow([10, 20, 30, 255]), [0; 3]);
        assert_eq!(pillow([100, 0, 255, 55]), [122, 200, 0]);
        assert_eq!(pillow([1, 127, 200, 128]), [127, 64, 27]);
    }

    fn levels() -> Vec<Level> {
        #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))]
        let mut all = vec![Level::Plain];
        #[cfg(target_arch = "x86_64")]
        {
            if is_x86_feature_detected!("sse4.1") && is_x86_feature_detected!("ssse3") {
                all.push(Level::Sse41);
            }
            if is_x86_feature_detected!("avx2") {
                all.push(Level::Avx2);
            }
        }
        all
    }

    fn noise(seed: u32) -> impl FnMut() -> u16 {
        let mut seed = seed;
        move || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 15) as u16
        }
    }

    /// Every value through the table of the curve is what the formula gives:
    /// both only ever rise, the table within a part by one level at most, so
    /// it is enough to look at both ends of each part and at the step in it.
    #[test]
    fn the_curve_is_the_formula() {
        let t = curve();
        let by_table = |v: u32| (t[(v >> REST) as usize] + (v & ((1 << REST) - 1))) >> REST;
        let mut last = 0;
        let mut steps = 0;
        for part in 0..PARTS as u32 {
            let first = part << REST;
            let end = first + ((1 << REST) - 1);
            let step = first + (((level(first) + 1) << REST) - t[part as usize]).min((1 << REST) - 1);
            for v in [first, step.saturating_sub(1).max(first), step, end] {
                assert_eq!(by_table(v), level(v), "{v}");
            }
            assert!(level(end) - last <= 1, "two steps before {end}");
            steps += level(end) - last;
            last = level(end);
        }
        assert_eq!((level(0), steps, last), (0, 255, 255));
    }

    /// Where a level begins is found with a few looks at the formula, not by a
    /// search: the table is made while the first picture waits.
    #[test]
    fn a_level_begins_where_the_curve_backwards_says() {
        for n in 1..=255 {
            let v = begins(n);
            assert_eq!((level(v - 1), level(v)), (n - 1, n), "{n}");
            assert!(v.abs_diff(near(n)) <= 2, "{n}: at {v}, looked for from {}", near(n));
        }
    }

    /// The matrix, against the one published for sRGB from XYZ under D50
    /// (Bruce Lindbloom, "RGB/XYZ Matrices", sRGB with the D50 reference
    /// white, whose D65 has a digit more), and white.
    #[test]
    fn xyz_under_d50_to_linear_srgb() {
        let m = to_linear().map(|c| c.map(|v| v / (ONE / 32768.0)));
        let published =
            [[3.1338561, -1.6168667, -0.4906146], [-0.9787684, 1.9161415, 0.0334540], [0.0719453, -0.2289914, 1.4052427]];
        for (c, row) in published.iter().enumerate() {
            for (xyz, want) in row.iter().enumerate() {
                assert!((m[xyz][c] - want).abs() < 0.0015, "{c} {xyz}: {}, not {want}", m[xyz][c]);
            }
            let white: f64 = (0..3).map(|xyz| m[xyz][c] * super::super::lcms::D50[xyz]).sum();
            assert!((white - 1.0).abs() < 1e-9, "{c}: {white}");
        }
    }

    #[test]
    fn every_amount_of_ink_is_where_little_cms_puts_it() {
        for amount in 0..=0xFFFFu32 {
            assert_eq!(place(amount), to_fixed_domain(amount as i32 * 16) as u32, "{amount}");
        }
    }

    /// The colours of `ink` (16-bit samples) the slow way: Little CMS's
    /// between the nodes (`pipe::Clut`), the formulas after it.
    fn slowly(nodes: &[[u16; 4]], ink: &[[u16; 4]]) -> Vec<u8> {
        let clut = pipe::Clut::new(vec![NODES as usize; 4], 3, nodes.iter().flat_map(|n| [n[0], n[1], n[2]]).collect());
        let m = to_linear();
        ink.iter()
            .flat_map(|ink| {
                let mut xyz = [0u16; 3];
                clut.eval(ink, &mut xyz);
                [0, 1, 2].map(|c| {
                    let l: f64 = (0..3).map(|k| xyz[k] as f64 * m[k][c]).sum();
                    level(l.round_ties_even().clamp(0.0, ONE - 1.0) as u32) as u8
                })
            })
            .collect()
    }

    fn bytes16(ink: &[[u16; 4]]) -> Vec<u8> {
        ink.iter().flatten().flat_map(|v| v.to_ne_bytes()).collect()
    }

    /// Every way the loop runs, at 8 and 16 bits, against `slowly`: on the
    /// general profile and on a table of noise (whose sums pass 32 bits), with
    /// inks on nodes, beside them and with equal rests.
    #[test]
    fn colours_as_little_cms_finds_them() {
        let head = lcms_header(CMYK_ICC).unwrap();
        let mut stages = pipe::link_inks(&Icc { data: CMYK_ICC, tags: &head.tags }, head.version, pipe::RELATIVE).unwrap();
        pipe::pre_optimize(&mut stages);
        let mut next = noise(5);
        let wild: Vec<[u16; 4]> = (0..NODES.pow(4))
            .map(|_| {
                let [x, y, z] = [(); 3].map(|_| match next() & 3 {
                    0 => 0,
                    1 => 0xFFFF,
                    _ => next(),
                });
                [x, y, z, 0]
            })
            .collect();
        // (The same nodes, however many threads make them.)
        let [nodes, alone] = [7, 1].map(|workers| pipe::inks16(&stages, workers, &AtomicI32::new(0)).unwrap());
        assert!(nodes == alone);
        assert!(pipe::inks16(&stages, 7, &AtomicI32::new(1)).is_err_and(|e| e.kind == crate::ErrorKind::Cancelled));
        for nodes in [nodes, wild] {
            let table = Table::new(&nodes).unwrap();
            let mut ink: Vec<[u16; 4]> = Vec::new();
            for i in 0..60_000u32 {
                let v = next();
                ink.push(match i % 6 {
                    0 => [v; 4],
                    1 => [next(), v, v, next()],
                    2 => [(); 4].map(|_| (next() % 17) * 4096),
                    3 => [(); 4].map(|_| ((next() % 17) as u32 * 4096).saturating_sub(1).min(0xFFFF) as u16),
                    4 => [(); 4].map(|_| if next() & 1 == 0 { 0 } else { 0xFFFF }),
                    _ => [(); 4].map(|_| next()),
                });
            }
            let want = slowly(&nodes, &ink);
            // (A count that doesn't fill its last block.)
            let eight: Vec<[u8; 4]> = ink.iter().map(|p| p.map(|v| (v >> 8) as u8)).take(50_021).collect();
            let want8 = slowly(&nodes, &eight.iter().map(|p| p.map(|v| v as u16 * 257)).collect::<Vec<_>>());
            for level in levels() {
                let mut got = vec![0u8; want.len()];
                table.run::<true>(level, &bytes16(&ink), 0, &mut got);
                assert!(got == want, "16 bits, {level:?}");
                let mut got = vec![0u8; want8.len()];
                table.run::<false>(level, eight.as_flattened(), 0, &mut got);
                assert!(got == want8, "8 bits, {level:?}");
                let paper: Vec<u8> = eight.as_flattened().iter().map(|v| 255 - v).collect();
                table.run::<false>(level, &paper, 0xFF, &mut got);
                assert!(got == want8, "paper, {level:?}");
            }
        }
    }

    #[test]
    fn paper_is_white_and_ink_is_not() {
        let inks = Inks::new(None).unwrap();
        assert_eq!(inks.said(), None);
        let mut rgb = [1u8; 12];
        inks.rgb8(&[0, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0, 255, 255, 0], false, &mut rgb);
        assert_eq!(rgb[..3], [255; 3]);
        assert!(rgb[3..6].iter().all(|&v| v < 60), "black: {rgb:?}");
        assert!(rgb[6] < 60 && rgb[8] > 150, "cyan: {rgb:?}");
        assert!(rgb[9] > 180 && rgb[11] < 80, "magenta and yellow: {rgb:?}");
    }

    #[test]
    fn a_whole_picture_is_its_pixels() {
        let inks = Inks::new(None).unwrap();
        let mut next = noise(77);
        let n = 2 * PART + 12_345;
        let px: Vec<u8> = (0..n * 4).map(|_| next() as u8).collect();
        let mut want = vec![0u8; n * 3];
        inks.rgb8(&px, true, &mut want);
        for cap in [1, 3] {
            let mut got = vec![0u8; n * 3];
            inks.frame8(&px, true, &mut got, cap, &AtomicI32::new(0)).unwrap();
            assert!(got == want, "{cap} threads");
        }
        inks.frame8(&[], true, &mut [], 4, &AtomicI32::new(0)).unwrap();
        // Nothing is touched once it is cancelled.
        let mut got = vec![7u8; n * 3];
        let err = inks.frame8(&px, true, &mut got, 1, &AtomicI32::new(1)).unwrap_err();
        assert_eq!(err.kind, crate::ErrorKind::Cancelled);
        assert!(got.iter().all(|&v| v == 7));
    }

    /// Which profile a picture is shown by, and what is said of it.
    #[test]
    fn a_profile_that_is_not_for_this_picture() {
        let changed = |at: usize, to: &[u8]| {
            let mut icc = CMYK_ICC.to_vec();
            icc[at..at + to.len()].copy_from_slice(to);
            icc
        };
        let ink = [10u8, 200, 30, 40];
        let colour = |inks: &Inks| {
            let mut rgb = [0u8; 3];
            inks.rgb8(&ink, false, &mut rgb);
            rgb
        };
        let general = colour(&Inks::new(None).unwrap());
        assert_ne!(general, [10, 200, 30]);
        for (icc, said, want) in [
            (vec![], None, general),
            (CMYK_ICC.to_vec(), None, general),
            (b"no profile".to_vec(), Some(UNREADABLE), general),
            (changed(8, &[4, 0x50]), Some(TOO_NEW), general),
            (changed(16, b"RGB "), Some(NOT_INKS), general),
            (changed(16, b"6CLR"), Some(NOT_INKS), general),
            (changed(16, b"4CLR"), None, general),
            (changed(20, b"Luv "), Some(UNREADABLE), general),
            (changed(12, b"link"), Some(NOT_INKS), general),
        ] {
            let inks = Inks::new(Some(&icc)).unwrap();
            assert_eq!((inks.said(), colour(&inks)), (said, want));
        }
    }

    /// A profile whose tables are damaged paints no picture in wild colours.
    #[test]
    fn a_damaged_table_is_not_followed() {
        let of = |tag: &[u8]| {
            let n = u32::from_be_bytes(CMYK_ICC[128..132].try_into().unwrap()) as usize;
            let entry = (0..n).map(|i| &CMYK_ICC[132 + 12 * i..144 + 12 * i]).find(|e| &e[..4] == tag).unwrap();
            let number = |at: usize| u32::from_be_bytes(entry[at..at + 4].try_into().unwrap()) as usize;
            number(4)..number(4) + number(8)
        };
        let table = of(b"A2B1");
        let size = table.len();
        assert!(size > 20_000, "{size}");
        let mut next = noise(5);
        let mut damaged = |part: std::ops::Range<usize>, fill: Option<u8>| {
            let mut icc = CMYK_ICC.to_vec();
            for b in &mut icc[table.start + part.start..table.start + part.end] {
                *b = fill.unwrap_or_else(|| next() as u8);
            }
            Inks::new(Some(&icc)).unwrap().said
        };
        for (what, part, fill) in [
            ("second half zero", size / 2..size, Some(0)),
            ("the colours zero", size / 10..size - size / 10, Some(0)),
            ("the colours ff", size / 10..size - size / 10, Some(0xFF)),
            ("the colours noise", size / 10..size - size / 10, None),
            ("the end zero", size - 256..size, Some(0)),
        ] {
            assert_eq!(damaged(part, fill), Some(UNREADABLE), "{what}");
        }
    }
}
