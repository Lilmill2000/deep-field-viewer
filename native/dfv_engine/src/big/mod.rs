//! Pictures too big for the memory whose readers fill one whole frame
//! (PHASE6_DESIGN 6.3, note of P6-F20a): QOI, TGA, the PNM family, PCX, DDS,
//! Photoshop, OpenEXR, Radiance HDR, GIF, BMP, JPEG-LS, CMYK JPEG, WebP, JPEG XR, JPEG 2000, AVIF, HEIC,
//! JPEG XL and camera RAW, read a few rows at a time. So they are held reduced, saved and looked into as a big TIFF is
//! (`reduced`, `export::reduced`).
//!
//! What a kind gives is `Rows`: these rows of the picture, please. Most of them
//! cut the rows out of the file (`cut`): what the file would be if it held only
//! those is put together in memory and given to the kind's own reader, so the
//! pixels are those of the whole picture. Where a row's place in the file isn't
//! known (run-length packed kinds, QOI, GIF), the file is gone through from its
//! start once, and a mark (`At`) is left at every band: the way back in.
//!
//! The ordinary readers read everything that fits in memory, as before: a planner
//! comes here first only when the picture itself doesn't fit, or when the reader
//! has said that what it needs doesn't.
//!
//! For another kind (F20b): a `Rows` of its own and a line in `find`.

mod avif;
mod cut;
mod exr;
mod gif;
mod heif;
mod inks;
mod jls;
mod jp2;
mod jxl;
mod jxr;
mod packed;
mod raw;
mod webp;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::budget::{usable_cpus, Budget, LevelPlan};
use crate::error::Error;
use crate::jpeg::two_stage::Between;
use crate::mapped::Mapped;
use crate::messages;
use crate::rare::{self, tone, Got};
use crate::rich::More;
use crate::small::{qoi, Refused};
use crate::sink::upright_size;
use crate::sniff::Kind;
use crate::store::{Beside, Fill, Header, Order, Plan};
use crate::sys::spare;
use crate::{BAND, RAM_SHARE};

/// Where a file can be gone on with: all that a reader has to know of what lies
/// before a row.
enum At {
    /// The place in the file, and what the kind makes of the numbers.
    Byte(usize, usize, usize),
    Qoi(Box<qoi::State>),
    Gif(Box<gif::Mark>),
    Jls(Box<crate::jls::Place>),
    Inks(Box<Between>),
    Webp(webp::Mark),
}

impl At {
    /// The same once more. (There are as many as bands, and some have rows.)
    fn copied(&self) -> Result<At, Error> {
        Ok(match self {
            &At::Byte(at, a, b) => At::Byte(at, a, b),
            At::Qoi(at) => At::Qoi(at.clone()),
            At::Gif(at) => At::Gif(at.clone()),
            At::Jls(at) => At::Jls(Box::new(at.copied()?)),
            At::Inks(at) => At::Inks(at.clone()),
            At::Webp(at) => At::Webp(at.clone()),
        })
    }
}

/// The rows of a picture, a few at a time.
trait Rows: Send + Sync {
    /// RGB of rows `y0..y1` into `out`, packed. Where the file is gone through from
    /// its start (`Order`), `at` stands before the first of them that comes in the
    /// file, and is taken past the last.
    fn rows(&self, at: &mut At, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error>;

    /// Take `at` over the next `rows` rows of the file.
    fn pass(&self, at: &mut At, rows: usize, cancel: &AtomicI32) -> Result<(), Error> {
        let _ = (at, rows, cancel);
        Ok(())
    }

    /// Whether `pass` takes about as long as `rows`.
    fn slow(&self) -> bool {
        false
    }

    /// Whether rows are best made by one thread at a time, also where the marks are
    /// known: it goes on from those made last, and not from a mark.
    fn alone(&self) -> bool {
        false
    }

    /// Whether the marks are ways back in: else its rows are only to be had from the
    /// top down, once.
    fn marked(&self) -> bool {
        true
    }

    /// `Fill::holds`.
    fn holds(&self) -> u64 {
        0
    }

    /// `Fill::dear`.
    fn dear(&self) -> bool {
        false
    }

    /// `Fill::warning`.
    fn warning(&self) -> Option<String> {
        None
    }

    /// `Fill::opaque`.
    fn opaque(&self) -> bool {
        false
    }
}

/// A file, to be looked at by the kind's `find`.
struct Source {
    file: PathBuf,
    data: Arc<Mapped>,
    /// The memory there is.
    ram: u64,
    /// The rows are wanted though the picture may fit.
    asked: bool,
    /// For who chooses by them what he takes.
    threads: usize,
    /// Why there is no picture, where the user is to be told that and nothing else.
    no: Cell<Option<Error>>,
    /// What `tiled` has said no to, in words.
    refused: Cell<Option<String>>,
}

impl Source {
    /// Whether a picture of this size is to be read a few rows at a time.
    #[inline(never)]
    fn wants(&self, width: usize, height: usize) -> bool {
        let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else { return false };
        w > 0 && h > 0 && (self.asked || LevelPlan::new(w, h, self.ram, false).top > 0)
    }

    /// Whether the file is long enough for a picture of this size, if two bytes of it
    /// never make more than `most` pixels. None: it isn't, and that is what the user is
    /// told. (A few bytes may claim billions of pixels, and would be worked through
    /// for all of them.)
    #[inline(never)]
    fn holds(&self, width: usize, height: usize, most: usize) -> Option<()> {
        let holds = width as u128 * height as u128 * 2 <= self.data.len() as u128 * most as u128;
        self.no.set((!holds).then(|| Error::damaged(messages::png_size_claim(width as u64, height as u64))));
        holds.then_some(())
    }

    /// The rows of a band, those that are read at once, and what that takes besides
    /// the band's RGB, if `unit` rows have to be decoded together and take `bytes`
    /// for a pixel. None: it is more than can be spared. To be asked before the
    /// first rows are read.
    #[inline(never)]
    fn room(&self, width: usize, height: usize, unit: usize, bytes: usize) -> Option<(usize, usize, u128)> {
        let band = unit.next_multiple_of(BAND as usize);
        let takes = |rows: usize, bytes: usize| rows.min(height) as u128 * width as u128 * bytes as u128;
        // (The levels held take up to RAM_SHARE.)
        let spare = (self.ram as f64 * (1.0 - RAM_SHARE)) as u128;
        let spare = spare.checked_sub(takes(band, 3)).filter(|&spare| takes(unit, bytes) <= spare)?;
        // A quarter of a megapixel at a time, so that a cancel is seen soon.
        let most = (spare / (width * bytes) as u128).min((1 << 18) / width as u128) as usize;
        let piece = (most / unit * unit).clamp(unit, band);
        Some((band, piece, takes(piece, bytes)))
    }
}

impl Source {
    /// `Found::bytes` for who takes `takes` in all for rows of which `unit` are decoded
    /// together. None: more than `room` will find that can be spared, which goes by whole
    /// bytes a pixel, and so must who chooses among several ways.
    fn each(&self, (width, height): (usize, usize), unit: usize, takes: u128) -> Option<usize> {
        let bytes = takes.div_ceil((unit.min(height) * width) as u128).max(1) as usize;
        self.room(width, height, unit, bytes).map(|_| bytes)
    }
}

/// The rows that a picture made of tiles is asked for at a time.
const UNIT: usize = 64;

/// What a picture made of tiles is to hold, of `holds(slack)`: with as many rows of
/// tiles more (`Kept::turn_over`) as the threads are apart, if that takes little,
/// or none. None: it is more than there is room for beside the picture held.
/// `kind` and whether it is in one piece: for the words of that.
#[inline(never)]
fn tiled(from: &Source, size: (usize, usize), (kind, one): (&str, bool), holds: &mut dyn FnMut(usize) -> u128) -> Option<u64> {
    // A tile may be named again and again, and a file of 160 KB claim 17 gigapixels, which
    // would take minutes. (16,384 pixels a byte are more than any sound file of ours has.)
    if size.0 as u128 * size.1 as u128 > 1 << 30 {
        from.holds(size.0, size.1, 1 << 15)?;
    }
    let mut levels = LevelPlan::new(size.0 as u32, size.1 as u32, from.ram, false);
    // (Asked for though it may fit: it isn't held then, or was before.)
    levels.top = levels.top.max(1).min(levels.deepest);
    let room = from.ram as u128 / 8;
    let slack = [4, 1].into_iter().find(|&slack| holds(slack) <= room).unwrap_or(0);
    let holds = holds(slack);
    if levels.beside(from.ram, holds) {
        return Some(holds as u64);
    }
    let need = levels.held_bytes() + holds + levels.width as u128 * BAND as u128 * 6;
    from.refused.set(Some(messages::pieces_too_big(kind, size.0 as u64, size.1 as u64, one, need as f64, from.ram as f64 * 0.9)));
    None
}

/// What a kind's `find` found.
struct Found {
    width: usize,
    height: usize,
    order: Order,
    /// Where the first row of the file begins.
    start: At,
    /// Rows that are decoded together: it is asked for a multiple of them.
    unit: usize,
    /// What a pixel takes while its rows are read, but for the RGB made of it.
    bytes: usize,
    rows: Box<dyn Rows>,
    bits: u8,
    grey: bool,
    alpha: bool,
    /// `Header`'s: these are the rows of its first frame.
    moves: bool,
    /// `Header::left_out`.
    more: Option<More>,
    icc: Option<Vec<u8>>,
    how: String,
    /// `Header`'s; the size and the rows are as stored.
    turn: u8,
    ppi: Option<f64>,
    apart: Option<Beside>,
}

impl Found {
    /// A picture that is stored upright, in colours of 8 bits.
    #[inline(never)]
    fn new((width, height): (usize, usize), order: Order, start: At, bytes: usize, rows: Box<dyn Rows>, how: &str) -> Found {
        Found { width, height, order, start, unit: 1, bytes, rows, bits: 8, grey: false, alpha: false, more: None, icc: None, how: how.into(), turn: 1, ppi: None, moves: false, apart: None }
    }
}

/// `Header::left_out` of a picture with these, for a reader that gives them all.
fn left_out(alpha: bool, bits: u8) -> Option<More> {
    let bits = match bits {
        ..=8 => 8,
        9..=16 => 16,
        _ => 32,
    };
    (alpha || bits > 8).then_some(More { alpha, bits, brightened: false, measured: Some(false) })
}

/// The kinds read here.
const KINDS: [Kind; 21] = [
    Kind::Pnm, Kind::Pam, Kind::Pfm, Kind::Bmp, Kind::Dds, Kind::Psd, Kind::Tga, Kind::Pcx, Kind::Rgbe, Kind::Qoi,
    Kind::Exr, Kind::Gif, Kind::JpegLs, Kind::Jpeg, Kind::Webp, Kind::JpegXr,
    Kind::Jpeg2k, Kind::Avif, Kind::Heif, Kind::JpegXl, Kind::Raw,
];

fn find(kind: Kind, from: &Source) -> Option<Found> {
    match kind {
        Kind::Pnm => cut::pnm(from),
        Kind::Pam => cut::pam(from),
        Kind::Pfm => cut::pfm(from),
        Kind::Bmp => cut::bmp(from),
        Kind::Dds => cut::dds(from),
        Kind::Psd => cut::psd(from),
        Kind::Tga => packed::tga(from),
        Kind::Pcx => packed::pcx(from),
        Kind::Rgbe => packed::rgbe(from),
        Kind::Qoi => packed::qoi(from),
        Kind::Exr => exr::find(from),
        Kind::Gif => gif::find(from),
        Kind::JpegLs => jls::find(from),
        Kind::Jpeg => inks::find(from),
        Kind::Webp => webp::find(from),
        Kind::JpegXr => jxr::find(from),
        Kind::Jpeg2k => jp2::find(from),
        Kind::Avif => avif::find(from),
        Kind::Heif => heif::find(from),
        Kind::JpegXl => jxl::find(from),
        Kind::Raw => raw::find(from),
        _ => None,
    }
}

/// A plan for a picture that is too big to be held (or, when `asked`, for any)
/// and whose kind can be read a few rows at a time. None: the ordinary reader is
/// to have it, or to say why not.
pub(crate) fn plan(path: &Path, kind: Kind, budget: Budget, asked: bool) -> Result<Option<(Header, Plan)>, Error> {
    if !KINDS.contains(&kind) {
        return Ok(None);
    }
    let mut header = Header::new(path, kind);
    // A file too short for a picture that doesn't fit isn't opened twice to see that.
    // (One that packs better than 512 to 1 comes here when its own reader has said
    // TooBig. AVIF and HEIC make even areas smaller than that.)
    let most = if matches!(kind, Kind::Avif | Kind::Heif) { 1 << 13 } else { 512 };
    let size = || crate::lent::of(&header.file).map(|data| data.len() as u64).or_else(|| Some(std::fs::metadata(&header.file).ok()?.len()));
    if !asked && size().unwrap_or(0).saturating_mul(most) < budget.ram / 4 {
        return Ok(None);
    }
    let data = match Mapped::open(&header.file, budget.ram, "picture") {
        Ok(data) => data,
        // (The ordinary reader may find room again, and has no rows to give then: P6-L8.)
        Err(e) if asked && e.kind == crate::error::ErrorKind::Memory => return Err(e),
        Err(_) => return Ok(None),
    };
    let len = data.len();
    let from = Source { file: header.file.clone(), data: Arc::new(data), ram: budget.ram, asked, threads: usable_cpus().unwrap_or(1), no: Cell::new(None), refused: Cell::new(None) };
    // (What a kind was refused while it looked is no word about the picture: the ordinary
    // reader would call it too big, or a camera's preview come of it.)
    let before = (spare::times(), crate::room::left_out());
    // (Its look at a few rows is no look at what the whole picture takes.)
    let found = crate::how::go_on(None, || find(kind, &from));
    if found.is_none() && before != (spare::times(), crate::room::left_out()) {
        // (Unless its reader has reckoned that it needs more than there is: that says how much.)
        let too_big = from.refused.take().filter(|_| asked).map(|why| Error::too_big(why).final_());
        return Err(too_big.unwrap_or_else(|| Error::memory(messages::NO_MEMORY_OPEN)));
    }
    if let Some(why) = from.no.take() {
        return Err(why);
    }
    let Some(found) = found else {
        // (Not asked for its rows, its ordinary reader is tried first.)
        return from.refused.take().filter(|_| asked).map_or(Ok(None), |why| Err(Error::too_big(why).final_()));
    };
    let Found { width, height, order, start, unit, bytes, rows, bits, grey, alpha, more, icc, how, turn, ppi, moves, apart } = found;
    let Some((band, piece, scratch)) = from.room(width, height, unit, bytes) else { return Ok(None) };
    (header.width, header.height) = upright_size(turn, width as u32, height as u32);
    (header.bits, header.grey, header.icc, header.how) = (bits, grey, icc, how);
    // (Its rows come on white, and a save says so: `Header::more` stays empty.)
    header.left_out = more;
    (header.turn, header.ppi, header.alpha) = (turn, ppi, alpha);
    (header.moves, header.apart) = (moves, apart);
    header.band_h = band as u32;
    let marks = Marks(len, Arc::new(Mutex::new(vec![start])));
    let fill = Big { rows, order, width, height, band, piece, marks, front: Mutex::new(()) };
    Ok(Some((header, Plan::Bands { fill: Box::new(fill), scratch })))
}

/// The marks a picture's rows are found by, for who reads them again
/// (`Fill::marks`), and how long the file was.
#[derive(Clone)]
pub(crate) struct Marks(usize, Arc<Mutex<Vec<At>>>);

/// `Rows`, band by band.
struct Big {
    rows: Box<dyn Rows>,
    order: Order,
    width: usize,
    height: usize,
    band: usize,
    piece: usize,
    /// The marks left so far: `starts(i)` is the row of the file where the i-th stands.
    marks: Marks,
    /// Held by who takes the file further.
    front: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// An error once `cancel` is set.
fn going_on(cancel: &AtomicI32) -> Result<(), Error> {
    if cancel.load(Relaxed) != 0 { Err(Error::cancelled()) } else { Ok(()) }
}

/// The error of a part that isn't as the file says.
#[cold]
#[inline(never)]
fn damaged() -> Error {
    Error::damaged(messages::DAMAGED_PART)
}

#[cfg(test)]
mod tests;

/// GIF's four passes: the first row and the step.
const LACES: [(usize, usize); 4] = [(0, 8), (4, 8), (2, 4), (1, 2)];

impl Big {
    fn bands(&self) -> usize {
        self.height.div_ceil(self.band)
    }

    /// The row of the file where the `i`-th mark stands: where a band's rows begin.
    fn starts(&self, i: usize) -> usize {
        let (h, band, n) = (self.height, self.band, self.bands());
        match self.order {
            Order::Up if i > 0 => h - (n - i) * band,
            Order::Laced => {
                let (pass, b) = (i / n, i % n);
                let before = |p: usize| LACES[..p].iter().map(|&(y, step)| h.saturating_sub(y).div_ceil(step)).sum::<usize>();
                if pass == LACES.len() { h } else { before(pass + 1).min(before(pass) + b * band / LACES[pass].1) }
            }
            _ => h.min(i * band),
        }
    }

    /// The `i`-th mark, the file gone through as far as that if it wasn't yet
    /// (for who holds `front`).
    fn reach(&self, i: usize, cancel: &AtomicI32) -> Result<At, Error> {
        loop {
            let (n, mut at) = {
                let marks = lock(&self.marks.1);
                if let Some(at) = marks.get(i) {
                    return at.copied();
                }
                (marks.len(), marks[marks.len() - 1].copied()?)
            };
            let (mut row, to) = (self.starts(n - 1), self.starts(n));
            while row < to {
                going_on(cancel)?;
                let rows = self.piece.min(to - row);
                self.rows.pass(&mut at, rows, cancel)?;
                row += rows;
            }
            self.leave(n, at);
        }
    }

    /// Leave `at` as the `i`-th mark, if that is the next one.
    fn leave(&self, i: usize, at: At) {
        let mut marks = lock(&self.marks.1);
        if marks.len() == i && self.starts(i) < self.height {
            marks.push(at);
        }
    }

    /// Rows `y0..y1`, which begin at the `i`-th mark, into `out`, packed.
    fn read(&self, i: usize, y0: usize, y1: usize, out: &mut [u8], cancel: &AtomicI32) -> Result<(), Error> {
        let mut _front = self.rows.alone().then(|| lock(&self.front));
        let known = lock(&self.marks.1).get(i).map(At::copied).transpose()?;
        let mut at = match known {
            Some(at) => at,
            None if _front.is_some() => self.reach(i, cancel)?,
            None => {
                let front = lock(&self.front);
                let at = self.reach(i, cancel)?;
                // (Going past them would take as long: who is in front makes them.)
                _front = self.rows.slow().then_some(front);
                at
            }
        };
        let row = self.width * 3;
        for k in (0..y1 - y0).step_by(self.piece) {
            going_on(cancel)?;
            let n = self.piece.min(y1 - y0 - k);
            let y = if self.order == Order::Up { y1 - k - n } else { y0 + k };
            self.rows.rows(&mut at, y, y + n, &mut out[(y - y0) * row..(y - y0 + n) * row], cancel)?;
        }
        if self.order != Order::Any {
            self.leave(i + 1, at);
        }
        Ok(())
    }
}

impl Fill for Big {
    fn fill(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32) -> Result<(), Error> {
        self.fill_or_stop(rows, stride, y0, y1, &AtomicI32::new(0))
    }

    fn fill_or_stop(&self, rows: &mut [u8], stride: usize, y0: u32, y1: u32, cancel: &AtomicI32) -> Result<(), Error> {
        let (y0, y1, row, n) = (y0 as usize, y1 as usize, self.width * 3, self.bands());
        let b = y0 / self.band;
        if self.order == Order::Laced {
            for (pass, (first, step)) in LACES.into_iter().enumerate() {
                let i = pass * n + b;
                let (from, to) = (self.starts(i), self.starts(i + 1));
                if from == to {
                    continue;
                }
                let mut buf = rare::zeroed::<u8>((to - from) * row).map_err(said)?;
                self.read(i, from, to, &mut buf, cancel)?;
                for (k, line) in buf.chunks_exact(row).enumerate() {
                    let y = first + k * step;
                    rows[y * stride..y * stride + row].copy_from_slice(line);
                }
            }
            return Ok(());
        }
        if stride != row {
            return Err(Error::internal("rows to decode into are not packed"));
        }
        let i = match self.order {
            Order::Any => 0,
            Order::Up => n - 1 - b,
            _ => b,
        };
        self.read(i, y0, y1, &mut rows[..(y1 - y0) * row], cancel)
    }

    fn workers(&self, cap: usize) -> usize {
        // (Another band first would have the decoder begin again.)
        if self.rows.alone() && (!self.rows.marked() || self.rows.dear()) { 1 } else { cap }
    }

    fn unit(&self, band_h: u32) -> u32 {
        // (A power of two, so that they make up a band.)
        if self.order == Order::Any { ((self.piece as u32 + 1).next_power_of_two() / 2).min(band_h) } else { band_h }
    }

    fn order(&self) -> Order {
        self.order
    }

    fn holds(&self) -> u64 {
        self.rows.holds()
    }

    fn dear(&self) -> bool {
        self.rows.dear()
    }

    fn warning(&self) -> Option<String> {
        self.rows.warning()
    }

    fn opaque(&self) -> bool {
        self.rows.opaque()
    }

    fn marks(&self) -> Option<Marks> {
        (self.order != Order::Any && self.rows.marked()).then(|| self.marks.clone())
    }

    fn go_by(&mut self, marks: &Marks) {
        // (A file of another length isn't the one they were left in.)
        if marks.0 == self.marks.0 {
            self.marks = marks.clone();
        }
    }
}

/// A reader's refusal of some rows, as the error of reading them.
fn said(why: Refused) -> Error {
    match why {
        Refused::Error(e) => e,
        Refused::Said(_) | Refused::Unidentified => damaged(),
    }
}

/// The rows of `got` from `skip` on, as RGB into `out`.
fn show(got: &Got, skip: usize, width: usize, out: &mut [u8]) -> Result<(), Error> {
    let a = &got.array;
    if a.width != width || (a.height.saturating_sub(skip)) * width * 3 < out.len() {
        return Err(damaged());
    }
    tone::rows_to_rgb8(a, got.tone, skip, out, width * 3);
    Ok(())
}

/// The memory a reader is told of when only a file's header is looked at.
pub(crate) const ROOM: Budget = Budget { ram: u64::MAX >> 1, workers: 1 };
