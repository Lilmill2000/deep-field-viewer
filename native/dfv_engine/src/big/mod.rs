//! Pictures too big for the memory whose readers fill one whole frame
//! (PHASE6_DESIGN 6.3, note of P6-F20a): QOI, TGA, the PNM family, PCX, DDS,
//! Photoshop, OpenEXR, Radiance HDR, GIF, BMP, JPEG-LS, CMYK JPEG, WebP, JPEG XR and JPEG 2000, read a few
//! rows at a time. So they are held reduced, saved and looked into as a big TIFF is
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

mod cut;
mod exr;
mod gif;
mod inks;
mod jls;
mod jp2;
mod jxr;
mod packed;
mod webp;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::budget::{Budget, LevelPlan};
use crate::error::Error;
use crate::jpeg::two_stage::Between;
use crate::mapped::Mapped;
use crate::messages;
use crate::rare::{self, tone, Got};
use crate::rich::More;
use crate::small::{qoi, Refused};
use crate::sink::upright_size;
use crate::sniff::Kind;
use crate::store::{Fill, Header, Order, Plan};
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
}

/// A file, to be looked at by the kind's `find`.
struct Source {
    file: PathBuf,
    data: Arc<Mapped>,
    /// The memory there is.
    ram: u64,
    /// The rows are wanted though the picture may fit.
    asked: bool,
    /// The size that `holds` has said no to.
    short: Cell<Option<(usize, usize)>>,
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
        self.short.set((!holds).then_some((width, height)));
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
    /// `Header::left_out`.
    more: Option<More>,
    icc: Option<Vec<u8>>,
    how: String,
    /// `Header`'s; the size and the rows are as stored.
    turn: u8,
    ppi: Option<f64>,
}

impl Found {
    /// A picture that is stored upright, in colours of 8 bits.
    #[inline(never)]
    fn new((width, height): (usize, usize), order: Order, start: At, bytes: usize, rows: Box<dyn Rows>, how: &str) -> Found {
        Found { width, height, order, start, unit: 1, bytes, rows, bits: 8, grey: false, alpha: false, more: None, icc: None, how: how.into(), turn: 1, ppi: None }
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
const KINDS: [Kind; 17] = [
    Kind::Pnm, Kind::Pam, Kind::Pfm, Kind::Bmp, Kind::Dds, Kind::Psd, Kind::Tga, Kind::Pcx, Kind::Rgbe, Kind::Qoi,
    Kind::Exr, Kind::Gif, Kind::JpegLs, Kind::Jpeg, Kind::Webp, Kind::JpegXr,
    Kind::Jpeg2k,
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
    // TooBig.)
    if !asked && std::fs::metadata(&header.file).map_or(0, |m| m.len()).saturating_mul(512) < budget.ram / 4 {
        return Ok(None);
    }
    let Ok(data) = Mapped::open(&header.file, budget.ram, "picture") else { return Ok(None) };
    let len = data.len();
    let from = Source { file: header.file.clone(), data: Arc::new(data), ram: budget.ram, asked, short: Cell::new(None) };
    // (Its look at a few rows is no look at what the whole picture takes.)
    let found = crate::how::go_on(None, || find(kind, &from));
    if let Some((w, h)) = from.short.get() {
        return Err(Error::damaged(messages::png_size_claim(w as u64, h as u64)));
    }
    let Some(found) = found else { return Ok(None) };
    let Found { width, height, order, start, unit, bytes, rows, bits, grey, alpha, more, icc, how, turn, ppi } = found;
    let Some((band, piece, scratch)) = from.room(width, height, unit, bytes) else { return Ok(None) };
    (header.width, header.height) = upright_size(turn, width as u32, height as u32);
    (header.bits, header.grey, header.icc, header.how) = (bits, grey, icc, how);
    // (Its rows come on white, and a save says so: `Header::more` stays empty.)
    header.left_out = more;
    (header.turn, header.ppi, header.alpha) = (turn, ppi, alpha);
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
        if self.rows.alone() && !self.rows.marked() { 1 } else { cap }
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
