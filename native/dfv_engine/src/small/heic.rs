//! HEIC decoded by this engine with Windows' HEVC decoder (PHASE5_DESIGN
//! 4.2, P5-2b): the coded pictures of the file (the tiles of a `grid`, or
//! one `hvc1`) go to a few decoders at once (`mf.rs`), and what comes back
//! is turned into RGB (`nv12.rs`) straight into the picture's own rows.
//!
//! [`plan`] says from the file's boxes whether a picture can be read so; it
//! is asked only for a file whose picture `wic::heic_facts` foresees. What
//! it does not take, and any failure of [`Picture::decode`], is Windows'
//! HEIF codec's to read, whole (`wic::HeicWhole`).
//!
//! **No seams.** A pixel at a tile's edge is made from chroma samples of the
//! tile beside it, so a tile is turned into RGB when it and every tile
//! around it are decoded: each decoded tile leaves its outermost chroma
//! samples ([`Edges`]) and counts itself off its neighbours, and whichever
//! thread counts a tile's last one off converts it. The pixels are those of
//! one picture converted whole, on any number of threads.
//!
//! **Upright at once.** A crop and the turns only change where a pixel goes
//! ([`Place`]), so there is no second picture to turn, and the bands are
//! marked from the top of the upright picture as its rows of tiles finish.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::hevc::{self, Sps};
use super::mf::{Decoder, Nv12, Session};
use super::nv12::{blend, Look, Matrix, Rounding, Siting};
use super::wic::{in_apartment, Failed};
use crate::isobmff::{Heif, Nclx, Property};
use crate::store::RowsDone;
use crate::work::spread;

/// Where the coded picture's pixels go in the upright one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    /// The part of the coded picture that is shown: left, top, and the
    /// first column and row after it.
    crop: [usize; 4],
    /// The upright picture's size.
    size: (usize, usize),
    /// Its column for the coded pixel (x, y): `col[0] + x * col[1] + y * col[2]`.
    col: [isize; 3],
    /// Its row, likewise.
    row: [isize; 3],
}

impl Place {
    fn whole(w: usize, h: usize) -> Place {
        Place { crop: [0, 0, w, h], size: (w, h), col: [0, 1, 0], row: [0, 0, 1] }
    }

    /// Cropped to `w` x `h` from (`left`, `top`), before any turn.
    fn cropped(self, left: usize, top: usize, w: usize, h: usize) -> Place {
        Place { crop: [left, top, left + w, top + h], size: (w, h), col: [-(left as isize), 1, 0], row: [-(top as isize), 0, 1] }
    }

    /// Turned a quarter anticlockwise.
    fn quarter(self) -> Place {
        let last = self.size.0 as isize - 1;
        Place { crop: self.crop, size: (self.size.1, self.size.0), col: self.row, row: [last - self.col[0], -self.col[1], -self.col[2]] }
    }

    /// Mirrored (`imir`): axis 0 swaps top and bottom, 1 left and right, as
    /// Windows' codec has it (checked 2026-12-21 on copies of photo.heic).
    fn mirrored(mut self, axis: u8) -> Place {
        let (line, n) = if axis == 0 { (&mut self.row, self.size.1) } else { (&mut self.col, self.size.0) };
        *line = [n as isize - 1 - line[0], -line[1], -line[2]];
        self
    }

    fn at(&self, x: usize, y: usize) -> (isize, isize) {
        let of = |l: &[isize; 3]| l[0] + x as isize * l[1] + y as isize * l[2];
        (of(&self.col), of(&self.row))
    }

    /// Neither turned nor mirrored.
    fn upright(&self) -> bool {
        self.col[1] == 1 && self.row[2] == 1
    }
}

/// A HEIC picture this engine decodes, as its boxes describe it.
#[derive(Clone, Debug)]
pub(crate) struct Picture {
    /// Tiles across and down (1 x 1 for a single picture), and a tile's size.
    grid: (usize, usize),
    tile: (usize, usize),
    /// The size of the picture the tiles make.
    coded: (usize, usize),
    place: Place,
    look: Look,
    /// The parameter sets all tiles share, each after a start code.
    head: Vec<u8>,
    /// Bytes of a NAL unit's length in the tiles' data.
    length_size: usize,
    /// Where each tile's data lies in the file, tiles row by row.
    data: Vec<Vec<(usize, usize)>>,
}

const START: [u8; 4] = [0, 0, 0, 1];

/// The picture of `file`'s primary item, when this engine can decode it:
/// 8-bit 4:2:0 throughout, one set of parameters for all tiles, a matrix
/// and chroma placement `nv12.rs` knows, and colours that need no more than
/// the matrix ([`look`]). (`wic::heic_facts` has said yes to the file: one
/// `hvc1` or a `grid` of equal ones, no alpha, at most one crop, before the
/// turns.) Three things are left to Windows' codec (all 2026-12-21, on copies
/// of photo.heic): a crop that starts at an odd column or row, whose chroma it
/// shifts by half a sample; a mirror before a turn, which it applies after it;
/// and a grid's tile with a crop, turn or mirror of its own, which it applies
/// and nothing here does (the primary item's own are done in [`Place`]).
pub(crate) fn plan(file: &Heif) -> Option<Picture> {
    let item = file.primary_item()?;
    let (tiles, grid, coded) = if item.kind == *b"grid" {
        let g = file.grid(item.id).ok()??;
        let tiles = file.references_from(b"dimg", item.id);
        (tiles, (g.columns as usize, g.rows as usize), Some((g.width as usize, g.height as usize)))
    } else {
        (vec![item.id], (1, 1), None)
    };
    let first = *tiles.first()?;
    let (tw, th) = file.ispe(first)?;
    let config = file.hvcc(first)?;
    let sets = |of: &[(usize, usize)]| -> Vec<&[u8]> { of.iter().map(|&(at, len)| &file.data()[at..at + len]).collect() };
    let nals = sets(&config.nal_units);
    let own = |p: &Property| matches!(p, Property::Clap { .. } | Property::Irot(_) | Property::Imir(_));
    if item.kind == *b"grid" && tiles.iter().any(|&t| file.properties_of(t).iter().any(|(p, _)| own(p))) {
        return None;
    }
    for &t in &tiles[1..] {
        let c = file.hvcc(t)?;
        if c.length_size != config.length_size || (c.nal_units != config.nal_units && sets(&c.nal_units) != nals) {
            return None;
        }
    }
    let kind = |n: &[u8]| n.first().map_or(0, |b| b >> 1 & 63);
    let mut spses = nals.iter().filter(|n| kind(n) == 33);
    let sps = hevc::sps(spses.next()?)?;
    if spses.next().is_some() || !plain_sps(&sps, tw, th) {
        return None;
    }
    let mut head = Vec::new();
    for n in &nals {
        head.extend_from_slice(&START);
        head.extend_from_slice(n);
    }
    let (tw, th) = (tw as usize, th as usize);
    let coded = coded.unwrap_or((tw, th));
    let mut place = Place::whole(coded.0, coded.1);
    let (mut turns, mut mirrors) = (0, 0);
    for (p, _) in file.properties_of(item.id) {
        match p {
            Property::Clap { width, height, horiz_off, vert_off } => {
                let (w, h) = (width.0.checked_div(width.1)? as usize, height.0.checked_div(height.1)? as usize);
                let (left, top) = (crop_start(coded.0, w, *horiz_off)?, crop_start(coded.1, h, *vert_off)?);
                if left % 2 != 0 || top % 2 != 0 {
                    return None;
                }
                place = place.cropped(left, top, w, h);
            }
            Property::Irot(angle) => {
                turns += 1;
                if turns > 1 || mirrors > 0 {
                    return None;
                }
                for _ in 0..angle % 4 {
                    place = place.quarter();
                }
            }
            Property::Imir(axis) => {
                mirrors += 1;
                if mirrors > 1 {
                    return None;
                }
                place = place.mirrored(axis & 1);
            }
            _ => {}
        }
    }
    let data = tiles.iter().map(|&t| file.item_ranges(t).ok()).collect::<Option<Vec<_>>>()?;
    Some(Picture {
        grid,
        tile: (tw, th),
        coded,
        place,
        look: look(file.nclx(item.id), &sps, file.icc(item.id).is_some(), item.kind == *b"grid")?,
        head,
        length_size: config.length_size as usize,
        data,
    })
}

/// 8-bit 4:2:0, and a decoded picture's top left corner is the picture's.
fn plain_sps(s: &Sps, width: u32, height: u32) -> bool {
    let shown = (s.width - s.right, s.height - s.bottom);
    s.chroma_format == 1 && (s.bit_depth_luma, s.bit_depth_chroma) == (8, 8) && (s.left, s.top) == (0, 0) && shown == (width, height)
}

/// How the picture is turned into RGB: by the file's `nclx`, for what it
/// does not say by the stream's own words (the SPS's VUI), and for a matrix
/// neither names by HEIF's default (BT.601's).
///
/// Windows' codec has two converters (found 2026-12-21), and what no one
/// says follows them: a single picture (no `grid`) without a profile is read
/// as BT.709 and rounded to nearest; a grid, or a picture with a profile, as
/// BT.601 and rounded down. (Windows' own HEIF encoder writes BT.709 and does
/// not say so: with the first its pure red is 254, 0, 0, with the second 232,
/// 0, 2.) A single picture without a profile that has no colour description
/// at all is Windows' codec's. A matrix the file names is taken, though
/// Windows' first converter goes by the primaries and knows no other.
///
/// None when neither says the range: HEIF's default is full, a stream that
/// does not say means limited (H.265 E.3.1), and Windows' codec reads it so
/// (about 10 levels apart, 2026-12-21), so it keeps such a picture.
///
/// None also when the colours need more than a matrix: a picture with no ICC
/// profile (`profile`) and a curve that is not known to be sRGB's, or with
/// primaries that are not. Windows' codec changes such a picture's colours to
/// sRGB's (a curve that is not said counts as BT.709's, found 2026-12-21 on a
/// file from a web service), so it keeps it. With a profile the numbers stay
/// as they are, as in Windows.
fn look(nclx: Option<Nclx>, sps: &Sps, profile: bool, grid: bool) -> Option<Look> {
    const BT709: u16 = 1;
    const UNSPECIFIED: u16 = 2;
    const SRGB: u16 = 13;
    let said = |own: Option<u16>, stream: Option<u8>| [own, stream.map(u16::from)].into_iter().flatten().find(|&c| c != UNSPECIFIED);
    let plain = |primaries: u16| matches!(primaries, BT709 | UNSPECIFIED);
    let srgb = || {
        said(nclx.map(|n| n.transfer), sps.transfer) == Some(SRGB)
            && nclx.is_none_or(|n| plain(n.primaries))
            && sps.primaries.is_none_or(|p| plain(p.into()))
    };
    if !profile && !srgb() {
        return None;
    }
    let first = !grid && !profile;
    let matrix = match said(nclx.map(|n| n.matrix), sps.matrix) {
        Some(m) => m,
        None if !first => 6,
        None if sps.primaries.is_some_and(|p| plain(p.into())) => BT709,
        None => return None,
    };
    let full = nclx.map(|n| n.full_range).or(sps.full_range)?;
    let rounding = if first { Rounding::Nearest } else { Rounding::Down };
    Some(Look { matrix: Matrix::new(u8::try_from(matrix).ok()?, full, rounding)?, siting: Siting::new(sps.chroma_loc)? })
}

/// Where a crop of `part` of `whole` pixels starts, its middle `off` from
/// the whole's; None when that is not a whole pixel inside it.
fn crop_start(whole: usize, part: usize, off: (i32, u32)) -> Option<usize> {
    let d = i128::from(off.1);
    let twice = (whole as i128 - part as i128) * d + 2 * i128::from(off.0);
    if d == 0 || twice < 0 || twice % (2 * d) != 0 {
        return None;
    }
    let start = (twice / (2 * d)) as usize;
    (start + part <= whole).then_some(start)
}

/// Why [`Picture::decode`] gave no picture.
#[derive(Debug)]
pub(crate) enum Stopped {
    Cancelled,
    /// Windows' HEIF codec is to read the file instead.
    Failed(Failed),
}

/// How many decoders a picture of `tiles` tiles gets from `workers` threads,
/// and the threads of its own each has (0: Windows' choice).
fn decoders(workers: usize, tiles: usize) -> (usize, u32) {
    if tiles == 1 {
        return (1, 0);
    }
    let n = workers.clamp(1, MOST_DECODERS);
    (n.min(tiles), if workers > n { 2 } else { 1 })
}

/// More decoders than this gain nothing (measured on photo.heic, 32 CPUs).
const MOST_DECODERS: usize = 8;

impl Picture {
    /// The upright picture's size.
    pub(crate) fn size(&self) -> (usize, usize) {
        self.place.size
    }

    /// Decode the picture of the file `data` into `out` (its rows packed),
    /// on at most `workers` threads, telling `rows` as rows from the top are
    /// done. On a failure `out` holds anything.
    pub(crate) fn decode(&self, data: &[u8], out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<(), Stopped> {
        let (w, h) = self.place.size;
        if out.len() != w * h * 3 {
            return Err(Stopped::Failed(Failed::NotPorted("the frame and the picture differ in size".to_string())));
        }
        let job = Job::new(self, data, out, cancel, rows);
        let (n, threads) = decoders(workers, self.data.len());
        let ran = in_apartment(|_| {
            // SAFETY: this thread is in the multithreaded apartment, and so,
            // while it is, is every pool thread (none enters another).
            let session = unsafe { Session::start() }?;
            spread(n, n, |_| job.work(&session, threads, workers));
            Ok(())
        });
        if job.cancelled() {
            return Err(Stopped::Cancelled);
        }
        let failed = job.failed.into_inner().unwrap_or_else(|p| p.into_inner());
        match (ran, failed) {
            (Err(f), _) | (_, Some(f)) => Err(Stopped::Failed(f)),
            _ if job.done.load(Ordering::Acquire) != self.data.len() => {
                Err(Stopped::Failed(Failed::NotPorted("the HEVC decoder left tiles out".to_string())))
            }
            _ => Ok(()),
        }
    }

    /// The size of the visible part of tile `i`, and where it lies.
    fn part(&self, i: usize) -> Part {
        let (x, y) = (i % self.grid.0 * self.tile.0, i / self.grid.0 * self.tile.1);
        Part { x, y, w: self.tile.0.min(self.coded.0 - x), h: self.tile.1.min(self.coded.1 - y) }
    }
}

/// A tile's visible part in the coded picture.
#[derive(Clone, Copy)]
struct Part {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// A chroma sample: U and V.
type Uv = [u8; 2];

fn uv_at(row: &[u8], x: usize) -> Uv {
    [row[2 * x], row[2 * x + 1]]
}

/// The outermost chroma samples of a decoded tile, which its neighbours'
/// edge pixels are made from.
struct Edges {
    top: Vec<u8>,
    bottom: Vec<u8>,
    left: Vec<Uv>,
    right: Vec<Uv>,
}

/// The chroma samples just around a tile's visible part: the row above it
/// and below it, each from the sample before its first to the one after its
/// last, and those left and right of its own rows.
struct Around {
    above: Vec<u8>,
    below: Vec<u8>,
    left: Vec<Uv>,
    right: Vec<Uv>,
}

/// A decoded tile: luma rows `stride` bytes apart, chroma rows likewise.
#[derive(Clone, Copy)]
struct Pixels<'a> {
    y: &'a [u8],
    uv: &'a [u8],
    stride: usize,
}

struct Tile {
    /// Itself and its neighbours, as far as not yet decoded.
    waiting: AtomicUsize,
    /// Its NV12, packed, from when it is decoded to when it is converted.
    nv12: Mutex<Option<Vec<u8>>>,
    edges: OnceLock<Edges>,
}

/// A row of tiles of the upright picture.
struct Lane {
    /// Its tiles not yet converted.
    left: AtomicUsize,
    /// The upright picture's rows down to its end.
    upto: u32,
}

/// The rows to write: every pixel belongs to one tile, and each tile is
/// converted by one thread.
struct Canvas {
    to: *mut u8,
    len: usize,
}

// SAFETY: see above; `Job` hands out no pixel twice.
unsafe impl Send for Canvas {}
unsafe impl Sync for Canvas {}

/// One picture being decoded.
struct Job<'a> {
    p: &'a Picture,
    data: &'a [u8],
    out: Canvas,
    _out: std::marker::PhantomData<&'a mut [u8]>,
    cancel: &'a AtomicI32,
    rows: &'a dyn RowsDone,
    /// The tiles, from the upright picture's top.
    order: Vec<usize>,
    next: AtomicUsize,
    tiles: Vec<Tile>,
    lanes: Vec<Lane>,
    /// The first lane not finished.
    front: Mutex<usize>,
    /// Buffers of converted tiles, for the next ones.
    spare: Mutex<Vec<Vec<u8>>>,
    /// Tiles converted.
    done: AtomicUsize,
    stop: AtomicBool,
    failed: Mutex<Option<Failed>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Rows of a tile that are turned or cropped at a time: 16 rows of a
/// 512-pixel tile stay in the CPU's first cache.
const BLOCK: usize = 16;

impl<'a> Job<'a> {
    fn new(p: &'a Picture, data: &'a [u8], out: &'a mut [u8], cancel: &'a AtomicI32, rows: &'a dyn RowsDone) -> Job<'a> {
        let (cols, down) = p.grid;
        // A lane is a row of tiles, or a column when the picture lies on its side.
        let side = p.place.row[1] != 0;
        let (n, size, whole, step) =
            if side { (cols, p.tile.0, p.coded.0, p.place.row[1]) } else { (down, p.tile.1, p.coded.1, p.place.row[2]) };
        let height = p.place.size.1;
        let lane_of = |k: usize| if step < 0 { n - 1 - k } else { k };
        let mut lanes: Vec<Lane> = (0..n).map(|_| Lane { left: AtomicUsize::new(cols * down / n), upto: 0 }).collect();
        for k in 0..n {
            let last = if step < 0 { k * size } else { whole.min((k + 1) * size) - 1 };
            lanes[lane_of(k)].upto = (p.place.row[0] + last as isize * step + 1).clamp(0, height as isize) as u32;
        }
        let mut order: Vec<usize> = (0..cols * down).collect();
        order.sort_by_key(|&i| lane_of(if side { i % cols } else { i / cols }));
        let tiles = (0..cols * down)
            .map(|i| Tile { waiting: AtomicUsize::new(neighbours(p.grid, i).count()), nv12: Mutex::new(None), edges: OnceLock::new() })
            .collect();
        Job {
            p,
            data,
            out: Canvas { to: out.as_mut_ptr(), len: out.len() },
            _out: std::marker::PhantomData,
            cancel,
            rows,
            order,
            next: AtomicUsize::new(0),
            tiles,
            lanes,
            front: Mutex::new(0),
            spare: Mutex::new(Vec::new()),
            done: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            failed: Mutex::new(None),
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire) != 0
    }

    /// One decoder's work: tiles, until there are none.
    fn work(&self, session: &Session, threads: u32, workers: usize) {
        if let Err(f) = self.tiles_through(session, threads, workers) {
            self.stop.store(true, Ordering::Release);
            lock(&self.failed).get_or_insert(f);
        }
    }

    fn tiles_through(&self, session: &Session, threads: u32, workers: usize) -> Result<(), Failed> {
        let mut decoder: Option<Decoder> = None;
        let mut mine: Vec<usize> = Vec::new();
        while !self.stop.load(Ordering::Acquire) && !self.cancelled() {
            let Some(&i) = self.order.get(self.next.fetch_add(1, Ordering::Relaxed)) else { break };
            let d = match &mut decoder {
                Some(d) => d,
                // SAFETY: a thread of the apartment (`Picture::decode`).
                none => none.insert(unsafe { session.decoder(self.p.tile.0 as u32, self.p.tile.1 as u32, threads) }?),
            };
            mine.push(i);
            let coded = self.coded(i);
            let nals = annex_b(&coded, self.p.length_size, &self.p.head)?;
            // SAFETY: as above.
            unsafe { d.give(&nals, &mut |k, px| self.decoded(mine[k], px, workers)) }?;
        }
        if let Some(d) = decoder.as_mut().filter(|_| !self.stop.load(Ordering::Acquire) && !self.cancelled()) {
            // SAFETY: as above.
            unsafe { d.finish(&mut |k, px| self.decoded(mine[k], px, workers)) }?;
        }
        Ok(())
    }

    /// Tile `i`'s data (`item_ranges` checked where it lies).
    fn coded(&self, i: usize) -> Cow<'a, [u8]> {
        match &self.p.data[i][..] {
            &[(from, to)] => Cow::Borrowed(&self.data[from..to]),
            parts => Cow::Owned(parts.iter().flat_map(|&(from, to)| &self.data[from..to]).copied().collect()),
        }
    }

    /// Tile `i` is decoded: `px` is read before the decoder writes the next.
    fn decoded(&self, i: usize, px: Nv12, workers: usize) -> Result<(), Failed> {
        let (tw, th) = self.p.tile;
        let from = Pixels { y: &px.bytes[..px.uv], uv: &px.bytes[px.uv..], stride: px.stride };
        let bad = || Failed::NotPorted("the HEVC decoder gave a tile twice".to_string());
        if self.tiles.len() == 1 {
            // One picture: converted out of the decoder's buffer, on the pool.
            self.tiles[i].edges.set(Edges { top: vec![], bottom: vec![], left: vec![], right: vec![] }).map_err(|_| bad())?;
            let part = self.p.part(i);
            let around = self.around(i, from);
            let step = ROWS_A_TASK;
            spread(part.h.div_ceil(step), workers.min(part.h.div_ceil(4 * step)), |k| {
                self.convert(part, from, &around, k * step..part.h.min((k + 1) * step));
            });
            self.converted(i);
            return Ok(());
        }
        let mut own = lock(&self.spare).pop().unwrap_or_default();
        own.clear();
        for y in 0..th {
            own.extend_from_slice(&from.y[y * px.stride..][..tw]);
        }
        for y in 0..th / 2 {
            own.extend_from_slice(&from.uv[y * px.stride..][..tw]);
        }
        let uv = |x: usize, y: usize| uv_at(&own[tw * th + y * tw..], x);
        let edges = Edges {
            top: own[tw * th..][..tw].to_vec(),
            bottom: own[tw * (th + th / 2 - 1)..][..tw].to_vec(),
            left: (0..th / 2).map(|y| uv(0, y)).collect(),
            right: (0..th / 2).map(|y| uv(tw / 2 - 1, y)).collect(),
        };
        self.tiles[i].edges.set(edges).map_err(|_| bad())?;
        *lock(&self.tiles[i].nv12) = Some(own);
        for j in neighbours(self.p.grid, i) {
            if self.tiles[j].waiting.fetch_sub(1, Ordering::AcqRel) > 1 {
                continue;
            }
            let Some(own) = lock(&self.tiles[j].nv12).take() else { return Err(bad()) };
            let (y, uv) = own.split_at(tw * th);
            let px = Pixels { y, uv, stride: tw };
            let part = self.p.part(j);
            self.convert(part, px, &self.around(j, px), 0..part.h);
            lock(&self.spare).push(own);
            self.converted(j);
        }
        Ok(())
    }

    /// The chroma around tile `i`, whose own pixels are `px`: its
    /// neighbours', and at the picture's edge the picture's last again
    /// (never what a tile holds beyond it).
    fn around(&self, i: usize, px: Pixels) -> Around {
        let (cols, _) = self.p.grid;
        let (cw, ch) = (self.p.tile.0 / 2, self.p.tile.1 / 2);
        let (all_w, all_h) = (self.p.coded.0.div_ceil(2) as isize, self.p.coded.1.div_ceil(2) as isize);
        let part = self.p.part(i);
        let (x0, y0) = ((part.x / 2) as isize, (part.y / 2) as isize);
        let (w, h) = (part.w.div_ceil(2) as isize, part.h.div_ceil(2) as isize);
        // The sample at (x, y) from the tile's first.
        let at = |x: isize, y: isize| {
            let (x, y) = ((x0 + x).clamp(0, all_w - 1) as usize, (y0 + y).clamp(0, all_h - 1) as usize);
            let (tile, x, y) = (y / ch * cols + x / cw, x % cw, y % ch);
            if tile == i {
                return uv_at(&px.uv[y * px.stride..], x);
            }
            // (Around a tile lie only its neighbours' outermost samples.)
            match self.tiles[tile].edges.get() {
                Some(e) if y == 0 => uv_at(&e.top, x),
                Some(e) if y == ch - 1 => uv_at(&e.bottom, x),
                Some(e) if x == 0 => e.left[y],
                Some(e) => e.right[y],
                None => [128; 2],
            }
        };
        Around {
            above: (-1..=w).flat_map(|x| at(x, -1)).collect(),
            below: (-1..=w).flat_map(|x| at(x, h)).collect(),
            left: (0..h).map(|y| at(-1, y)).collect(),
            right: (0..h).map(|y| at(w, y)).collect(),
        }
    }

    /// Turn rows `rows` of a tile's visible part into RGB in the picture.
    fn convert(&self, part: Part, px: Pixels, around: &Around, rows: std::ops::Range<usize>) {
        let look = &self.p.look;
        let place = &self.p.place;
        let [left, top, right, bottom] = place.crop;
        // The tile's columns and rows that are shown, from its own first.
        let cols = left.max(part.x)..right.min(part.x + part.w);
        let shown = top.max(part.y + rows.start)..bottom.min(part.y + rows.end);
        if cols.is_empty() || shown.is_empty() {
            return;
        }
        let cw = part.w.div_ceil(2);
        let ch = (part.h.div_ceil(2)) as isize;
        // A chroma row's own samples, and those before and after it.
        let chroma = |y: isize| -> (&[u8], Uv, Uv) {
            if y < 0 || y >= ch {
                let r = if y < 0 { &around.above } else { &around.below };
                (&r[2..2 + 2 * cw], uv_at(r, 0), uv_at(r, cw + 1))
            } else {
                let y = y as usize;
                (&px.uv[y * px.stride..][..2 * cw], around.left[y], around.right[y])
            }
        };
        let mut uv = vec![0u16; 2 * (cw + 2)];
        let mut line = |y: usize, out: &mut [u8]| {
            let ((a, wa), (b, wb)) = look.siting.rows(y);
            let (a, b) = (chroma(a), chroma(b));
            blend(a.0, wa, b.0, wb, &mut uv[2..2 + 2 * cw]);
            blend(&a.1, wa, &b.1, wb, &mut uv[..2]);
            blend(&a.2, wa, &b.2, wb, &mut uv[2 + 2 * cw..]);
            look.row(&px.y[y * px.stride..][..part.w], &uv, out);
        };
        let row = 3 * place.size.0;
        // Where the picture's pixel (x, y) goes, checked to be in it.
        let to = |x: usize, y: usize| {
            let (c, r) = place.at(x, y);
            assert!(c >= 0 && r >= 0 && (c as usize) < place.size.0 && (r as usize) < place.size.1);
            let at = r as usize * row + c as usize * 3;
            assert!(at + 3 <= self.out.len);
            at
        };
        let width = 3 * part.w;
        if place.upright() && cols == (part.x..part.x + part.w) {
            for y in shown {
                let (first, _) = (to(part.x, y), to(part.x + part.w - 1, y));
                // SAFETY: the pixels from the first column's to the last's of
                // one row, both checked to lie in the picture; this tile's alone.
                let out = unsafe { std::slice::from_raw_parts_mut(self.out.to.add(first), width) };
                line(y - part.y, out);
            }
            return;
        }
        let mut block = vec![0u8; BLOCK * width];
        let along = |l: [isize; 2]| (l[1] * row as isize) + l[0] * 3;
        let step_x = along([place.col[1], place.row[1]]);
        let step_y = along([place.col[2], place.row[2]]);
        for y0 in shown.clone().step_by(BLOCK) {
            let n = BLOCK.min(shown.end - y0);
            for (k, out) in block.chunks_exact_mut(width).take(n).enumerate() {
                line(y0 + k - part.y, out);
            }
            let first = to(cols.start, y0);
            // (The place of a pixel is linear in x and y: with its corners a
            // rectangle lies in the picture.)
            to(cols.end - 1, y0);
            to(cols.start, y0 + n - 1);
            to(cols.end - 1, y0 + n - 1);
            let x0 = cols.start - part.x;
            let put = |x: usize, k: usize| {
                let from = &block[k * width + (x0 + x) * 3..][..3];
                let at = first as isize + x as isize * step_x + k as isize * step_y;
                // SAFETY: inside the picture (the corners were checked), and
                // this tile's alone.
                unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), self.out.to.offset(at), 3) };
            };
            // Along the picture's rows in the inner loop.
            if step_x.unsigned_abs() == 3 {
                for k in 0..n {
                    for x in 0..cols.len() {
                        put(x, k);
                    }
                }
            } else {
                for x in 0..cols.len() {
                    for k in 0..n {
                        put(x, k);
                    }
                }
            }
        }
    }

    /// Tile `i` is in the picture: tell of the rows now done from the top.
    fn converted(&self, i: usize) {
        self.done.fetch_add(1, Ordering::AcqRel);
        let (cols, _) = self.p.grid;
        let step = if self.p.place.row[1] != 0 { self.p.place.row[1] } else { self.p.place.row[2] };
        let k = if self.p.place.row[1] != 0 { i % cols } else { i / cols };
        let lane = if step < 0 { self.lanes.len() - 1 - k } else { k };
        if self.lanes[lane].left.fetch_sub(1, Ordering::AcqRel) > 1 {
            return;
        }
        let mut front = lock(&self.front);
        let before = *front;
        while self.lanes.get(*front).is_some_and(|l| l.left.load(Ordering::Acquire) == 0) {
            *front += 1;
        }
        if *front > before {
            self.rows.rows_done(self.lanes[*front - 1].upto);
        }
    }
}

/// Rows of a single picture one pool task converts at a time.
const ROWS_A_TASK: usize = 64;

/// Tile `i` of a grid of (columns, rows) and those around it, corners too.
fn neighbours((cols, rows): (usize, usize), i: usize) -> impl Iterator<Item = usize> {
    let (c, r) = (i % cols, i / cols);
    let near = |k: usize, n: usize| k.saturating_sub(1)..n.min(k + 2);
    near(r, rows).flat_map(move |r| near(c, cols).map(move |c| r * cols + c))
}

/// A coded picture as a decoder takes it: the parameter sets `head`, then
/// each NAL unit of `data` with a start code in place of its length.
fn annex_b<'d>(data: &'d [u8], length_size: usize, head: &'d [u8]) -> Result<Vec<&'d [u8]>, Failed> {
    let mut parts = vec![head];
    let mut rest = data;
    while !rest.is_empty() {
        let cut = || Failed::NotPorted("a tile's data is cut short".to_string());
        let (len, more) = rest.split_at_checked(length_size).ok_or_else(cut)?;
        let len = len.iter().fold(0usize, |n, &b| n << 8 | usize::from(b));
        let (nal, more) = more.split_at_checked(len).filter(|(n, _)| n.len() > 2).ok_or_else(cut)?;
        parts.extend([&START, nal]);
        rest = more;
    }
    if parts.len() == 1 {
        return Err(Failed::NotPorted("a tile has no data".to_string()));
    }
    Ok(parts)
}

#[cfg(test)]
impl Picture {
    /// As if tile `i`'s data were other bytes of the file: a decoder fails there.
    pub(crate) fn spoil(&mut self, i: usize) {
        self.data[i] = vec![(0, 64)];
    }

    pub(crate) fn tiles(&self) -> usize {
        self.data.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Random(u32);

    impl Random {
        fn next(&mut self, below: usize) -> usize {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) as usize % below
        }
    }

    /// The turns and mirrors a file can have, as (quarter turns, axis).
    const TURNS: [(u8, Option<u8>); 12] = [
        (0, None),
        (1, None),
        (2, None),
        (3, None),
        (0, Some(0)),
        (0, Some(1)),
        (1, Some(0)),
        (1, Some(1)),
        (2, Some(0)),
        (2, Some(1)),
        (3, Some(0)),
        (3, Some(1)),
    ];

    fn placed(mut p: Place, turn: (u8, Option<u8>)) -> Place {
        for _ in 0..turn.0 {
            p = p.quarter();
        }
        turn.1.map_or(p, |axis| p.mirrored(axis))
    }

    #[test]
    fn pixels_go_where_the_turns_put_them() {
        // Each step done on a picture of numbers, as the words of the
        // standard have it, against the place worked out in one go.
        type Grid = Vec<Vec<usize>>;
        let quarter = |g: Grid| -> Grid { (0..g[0].len()).rev().map(|x| g.iter().map(|r| r[x]).collect()).collect() };
        let picture: Grid = (0..6).map(|y| (0..8).map(|x| 10 * y + x).collect()).collect();
        for crop in [None, Some((2, 1, 5, 4))] {
            for turn in TURNS {
                let mut want = picture.clone();
                let mut place = Place::whole(8, 6);
                if let Some((l, t, w, h)) = crop {
                    want = want[t..t + h].iter().map(|r| r[l..l + w].to_vec()).collect();
                    place = place.cropped(l, t, w, h);
                }
                for _ in 0..turn.0 {
                    want = quarter(want);
                }
                match turn.1 {
                    Some(0) => want.reverse(),
                    Some(_) => want.iter_mut().for_each(|r| r.reverse()),
                    None => {}
                }
                let place = placed(place, turn);
                assert_eq!(place.size, (want[0].len(), want.len()), "{crop:?} {turn:?}");
                let [l, t, r, b] = place.crop;
                for y in t..b {
                    for x in l..r {
                        let (c, row) = place.at(x, y);
                        assert_eq!(want[row as usize][c as usize], picture[y][x], "{crop:?} {turn:?} ({x}, {y})");
                    }
                }
            }
        }
    }

    #[test]
    fn crops_start_on_whole_pixels() {
        assert_eq!(crop_start(5202, 5000, (0, 1)), Some(101));
        assert_eq!(crop_start(100, 41, (0, 1)), None, "half a pixel");
        assert_eq!(crop_start(100, 41, (1, 2)), Some(30));
        assert_eq!(crop_start(100, 41, (-59, 2)), Some(0));
        assert_eq!(crop_start(100, 41, (-61, 2)), None);
        assert_eq!(crop_start(100, 41, (59, 2)), Some(59));
        assert_eq!(crop_start(100, 41, (61, 2)), None);
        assert_eq!(crop_start(100, 40, (1, 0)), None);
        assert_eq!(crop_start(100, 40, (i32::MIN, u32::MAX)), None);
    }

    #[test]
    fn length_prefixes_become_start_codes() {
        let head = [9u8; 3];
        let data = [0, 0, 0, 3, 1, 2, 3, 0, 0, 0, 4, 5, 6, 7, 8];
        let parts = annex_b(&data, 4, &head).unwrap();
        assert_eq!(parts.concat(), [9, 9, 9, 0, 0, 0, 1, 1, 2, 3, 0, 0, 0, 1, 5, 6, 7, 8]);
        assert_eq!(annex_b(&[3, 1, 2, 3], 1, &head).unwrap().len(), 3);
        for bad in [&data[..14], &data[..10], &data[..0], &[0, 0, 0, 0], &[0, 0, 0, 1, 7], &[255, 255, 255, 255, 1, 2, 3]] {
            assert!(annex_b(bad, 4, &head).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn colours_are_what_the_file_says_first() {
        let sps = |full_range, transfer: Option<u8>, matrix| Sps {
            chroma_format: 1,
            width: 64,
            height: 64,
            left: 0,
            right: 0,
            top: 0,
            bottom: 0,
            bit_depth_luma: 8,
            bit_depth_chroma: 8,
            full_range,
            primaries: transfer.map(|_| 1),
            transfer,
            matrix,
            chroma_loc: 0,
        };
        let look = |nclx, sps: &Sps, profile| super::look(nclx, sps, profile, true);
        let made = |matrix, full, rounding| Some(Look { matrix: Matrix::new(matrix, full, rounding).unwrap(), siting: Siting::new(0).unwrap() });
        let is = |matrix, full| made(matrix, full, Rounding::Down);
        let nclx = |transfer, matrix, full_range| Some(Nclx { primaries: 1, transfer, matrix, full_range });
        let silent = sps(None, None, None);
        // The nclx, then the stream, then HEIF's matrix.
        assert_eq!(look(nclx(13, 1, false), &sps(Some(true), Some(13), Some(6)), false), is(1, false));
        assert_eq!(look(nclx(13, 2, true), &sps(Some(false), Some(13), Some(9)), false), is(9, true));
        assert_eq!(look(None, &sps(Some(false), Some(13), Some(1)), false), is(1, false));
        assert_eq!(look(None, &sps(Some(true), None, None), true), is(6, true));
        assert_eq!(look(None, &sps(Some(false), None, None), true), is(6, false));
        assert_eq!(look(nclx(2, 2, true), &sps(Some(true), Some(2), Some(2)), true), is(6, true));
        // A range nobody says: Windows' codec's, whatever else is said.
        assert_eq!(look(None, &silent, true), None);
        assert_eq!(look(None, &sps(None, Some(13), Some(6)), true), None);
        assert_eq!(look(None, &sps(None, Some(13), Some(6)), false), None);
        assert_eq!(look(nclx(2, 2, true), &silent, true), is(6, true));
        // A curve that is not sRGB's, or not said: Windows' codec's, but for a profile.
        assert_eq!(look(None, &silent, false), None);
        for curve in [1, 2, 6, 16, 18] {
            assert_eq!(look(None, &sps(Some(true), Some(curve), Some(6)), false), None);
            assert_eq!(look(None, &sps(Some(true), Some(curve), Some(6)), true), is(6, true));
            assert_eq!(look(nclx(u16::from(curve), 6, true), &silent, false), None);
        }
        assert_eq!(look(nclx(1, 6, true), &sps(Some(true), Some(13), Some(6)), false), None);
        assert_eq!(look(nclx(2, 6, true), &sps(Some(true), Some(13), Some(6)), false), is(6, true));
        // Primaries that are not sRGB's: likewise.
        let wide = Sps { primaries: Some(12), ..sps(Some(true), Some(13), Some(6)) };
        assert_eq!(look(None, &wide, false), None);
        assert_eq!(look(nclx(13, 6, true), &wide, false), None);
        assert_eq!(look(None, &wide, true), is(6, true));
        let p3 = Some(Nclx { primaries: 12, transfer: 13, matrix: 6, full_range: true });
        assert_eq!(look(p3, &silent, false), None);
        assert_eq!(look(p3, &silent, true), is(6, true));
        // A single picture without a profile whose matrix nobody names:
        // BT.709 with a colour description, else Windows' codec's.
        let single = |nclx, sps: &Sps, profile| super::look(nclx, sps, profile, false);
        let one = |matrix| made(matrix, true, Rounding::Nearest);
        let windows = sps(Some(true), Some(13), Some(2));
        assert_eq!(single(None, &windows, false), one(1));
        assert_eq!(single(None, &windows, true), is(6, true));
        assert_eq!(look(None, &windows, false), is(6, true));
        assert_eq!(single(None, &Sps { primaries: Some(2), ..windows }, false), one(1));
        assert_eq!(single(None, &Sps { primaries: Some(12), ..windows }, false), None);
        assert_eq!(single(None, &sps(Some(true), None, None), true), is(6, true));
        assert_eq!(single(None, &silent, true), None);
        assert_eq!(single(Some(Nclx { primaries: 1, transfer: 13, matrix: 2, full_range: true }), &silent, false), None);
        assert_eq!(single(nclx(13, 6, true), &windows, false), one(6));
        assert_eq!(single(None, &sps(Some(true), Some(13), Some(6)), false), one(6));
        // Matrices and places nv12.rs does not know.
        assert_eq!(look(nclx(13, 0, true), &silent, false), None);
        assert_eq!(look(nclx(13, 300, true), &silent, false), None);
        assert_eq!(look(nclx(13, 6, true), &Sps { chroma_loc: 6, ..silent }, false), None);
    }

    #[test]
    fn decoders_follow_the_workers() {
        assert_eq!(decoders(28, 77), (MOST_DECODERS, 2));
        assert_eq!(decoders(28, 3), (3, 2));
        assert_eq!(decoders(7, 77), (7, 1), "a prefetch's quarter of the workers");
        assert_eq!(decoders(2, 77), (2, 1));
        assert_eq!(decoders(0, 77), (1, 1));
        assert_eq!(decoders(28, 1), (1, 0));
    }

    /// The rows told of, checked to be final when they are.
    struct Watch<'a> {
        out: *const u8,
        want: &'a [u8],
        row: usize,
        told: Mutex<Vec<u32>>,
    }

    // SAFETY: only rows told to be done are read, which nobody writes any more.
    unsafe impl Sync for Watch<'_> {}

    impl RowsDone for Watch<'_> {
        fn rows_done(&self, upto: u32) {
            // SAFETY: as above.
            let got = unsafe { std::slice::from_raw_parts(self.out, upto as usize * self.row) };
            assert!(got == &self.want[..got.len()], "rows 0..{upto} are not final");
            lock(&self.told).push(upto);
        }

        fn again(&self) {
            unreachable!();
        }
    }

    /// A made-up decoded picture of `coded` pixels in tiles of `tile`: its
    /// NV12 (rows of whole tiles, what lies beyond the picture at odds with it).
    fn made_up(coded: (usize, usize), grid: (usize, usize), tile: (usize, usize), random: &mut Random) -> (Vec<u8>, Vec<u8>) {
        let (w, h) = (grid.0 * tile.0, grid.1 * tile.1);
        let mut y = vec![0u8; w * h];
        let mut uv = vec![0u8; w * h / 2];
        for (i, v) in y.iter_mut().enumerate() {
            *v = if i % w < coded.0 && i / w < coded.1 { random.next(256) as u8 } else { 255 };
        }
        for (i, v) in uv.iter_mut().enumerate() {
            let inside = i % w / 2 < coded.0.div_ceil(2) && i / w < coded.1.div_ceil(2);
            *v = if inside { random.next(256) as u8 } else { 1 };
        }
        (y, uv)
    }

    /// The picture as the plainest code gives it: converted whole, a pixel
    /// at a time from chroma samples held inside the picture, then placed.
    fn plainly(p: &Picture, y: &[u8], uv: &[u8], stride: usize) -> Vec<u8> {
        let (cw, ch) = (p.coded.0.div_ceil(2) as isize, p.coded.1.div_ceil(2) as isize);
        let mut out = vec![0u8; p.place.size.0 * p.place.size.1 * 3];
        let [left, top, right, bottom] = p.place.crop;
        for py in top..bottom {
            let ((a, wa), (b, wb)) = p.look.siting.rows(py);
            for px in (left & !1..right).step_by(2) {
                let at = |x: isize, y: isize, i: usize| {
                    u16::from(uv[y.clamp(0, ch - 1) as usize * stride + 2 * x.clamp(0, cw - 1) as usize + i])
                };
                let own = (px / 2) as isize;
                let blended: Vec<u16> =
                    (own - 1..=own + 1).flat_map(|x| [0, 1].map(|i| at(x, a, i) * wa + at(x, b, i) * wb)).collect();
                let n = 2.min(p.coded.0 - px);
                let mut two = [0u8; 6];
                p.look.row(&y[py * stride + px..][..n], &blended, &mut two);
                for x in left.max(px)..right.min(px + n) {
                    let (c, r) = p.place.at(x, py);
                    let to = (r as usize * p.place.size.0 + c as usize) * 3;
                    out[to..to + 3].copy_from_slice(&two[(x - px) * 3..][..3]);
                }
            }
        }
        out
    }

    #[test]
    fn tiles_join_without_seams() {
        // Tiles handed over in any order by several threads give, to the
        // pixel, the picture converted whole; every turn, crops too; and the
        // rows are told from the top, each when it is final.
        let mut random = Random(7);
        let quiet = AtomicI32::new(0);
        let cases = [
            ((190, 121), (3, 2), (64, 64)),
            ((131, 130), (3, 3), (64, 64)),
            ((64, 200), (1, 4), (64, 64)),
            ((200, 50), (4, 1), (64, 64)),
            ((97, 75), (1, 1), (128, 96)),
        ];
        for (n, (coded, grid, tile)) in cases.into_iter().enumerate() {
            let (y, uv) = made_up(coded, grid, tile, &mut random);
            let stride = grid.0 * tile.0;
            for (k, turn) in TURNS.into_iter().enumerate() {
                let crop = [None, Some((2, 4, 57, 41)), Some((30, 10, 34, 33))][(k + n) % 3];
                let mut place = Place::whole(coded.0, coded.1);
                if let Some((l, t, w, h)) = crop {
                    place = place.cropped(l, t, w, h);
                }
                let p = Picture {
                    grid,
                    tile,
                    coded,
                    place: placed(place, turn),
                    look: Look { matrix: Matrix::new(6, true, Rounding::Down).unwrap(), siting: Siting::new((k % 6) as u32).unwrap() },
                    head: vec![],
                    length_size: 4,
                    data: vec![vec![]; grid.0 * grid.1],
                };
                let want = plainly(&p, &y, &uv, stride);
                let mut out = vec![0u8; want.len()];
                let watch = Watch { out: out.as_ptr(), want: &want, row: p.place.size.0 * 3, told: Mutex::new(vec![]) };
                let job = Job::new(&p, &[], &mut out, &quiet, &watch);
                let mut order: Vec<usize> = (0..p.data.len()).collect();
                for i in (1..order.len()).rev() {
                    order.swap(i, random.next(i + 1));
                }
                let next = AtomicUsize::new(0);
                std::thread::scope(|s| {
                    for _ in 0..3 {
                        s.spawn(|| {
                            while let Some(&i) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                                // As a decoder gives it: a stride of its own.
                                let step = tile.0 + 32;
                                let (x0, y0) = (i % grid.0 * tile.0, i / grid.0 * tile.1);
                                let mut bytes = vec![9u8; step * tile.1 * 3 / 2];
                                for r in 0..tile.1 {
                                    bytes[r * step..][..tile.0].copy_from_slice(&y[(y0 + r) * stride + x0..][..tile.0]);
                                }
                                for r in 0..tile.1 / 2 {
                                    bytes[(tile.1 + r) * step..][..tile.0].copy_from_slice(&uv[(y0 / 2 + r) * stride + x0..][..tile.0]);
                                }
                                job.decoded(i, Nv12 { bytes: &bytes, stride: step, uv: step * tile.1 }, 4).unwrap();
                            }
                        });
                    }
                });
                assert_eq!(job.done.load(Ordering::Acquire), p.data.len());
                assert!(job.decoded(0, Nv12 { bytes: &vec![0; tile.0 * tile.1 * 3 / 2], stride: tile.0, uv: tile.0 * tile.1 }, 1).is_err());
                drop(job);
                let told = watch.told.into_inner().unwrap();
                assert!(told.windows(2).all(|w| w[0] <= w[1]) && told.last() == Some(&(p.place.size.1 as u32)), "{told:?}");
                assert!(out == want, "{coded:?} in {grid:?} tiles, {turn:?}, {crop:?}");
            }
        }
    }
}
