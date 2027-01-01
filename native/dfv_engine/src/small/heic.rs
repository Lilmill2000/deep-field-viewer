//! HEIC decoded by this engine with an HEVC decoder (PHASE5_DESIGN 4.2,
//! P5-2b): the coded pictures of the file (the tiles of a `grid`, or one
//! `hvc1`) go to a few decoders at once (`hevc_decoder.rs` says whose), and what
//! comes back is turned into RGB (`nv12.rs`) straight into the picture's own
//! rows.
//!
//! [`plan`] says from the file's boxes whether a picture can be read so; it
//! is asked only for a file whose picture `heif::heic_facts` foresees. What
//! it does not take, and any failure of [`Picture::decode`], is another
//! decoder's or the system's HEIF codec's to read (`heif::HeicWhole`); what no
//! codec of the system reads is `heic_any.rs`'s.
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
use super::heic_strips::Shape;
use super::heif::{Coded, Failed, Nv12};
use super::hevc_decoder::{with_session, Crew, Decoder, Format, Road, Session};
use super::nv12::{blend, Look, Matrix, Rounding, Siting};
use super::place::{crop_start, tiles_under, Canvas, Kept, Place};
use crate::error::Error;
use crate::isobmff::{Heif, Nclx, Property};
use crate::room::{collected, more};
use crate::store::RowsDone;
use crate::work::{spread, spread_apart};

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

pub(super) const START: [u8; 4] = [0, 0, 0, 1];

/// The picture of `file`'s primary item, when this engine can decode it:
/// 8-bit 4:2:0 throughout, one set of parameters for all tiles, a matrix
/// and chroma placement `nv12.rs` knows, and colours that need no more than
/// the matrix ([`look`]). (`heif::heic_facts` has said yes to the file: one
/// `hvc1` or a `grid` of equal ones, no alpha, at most one crop, before the
/// turns.) Three things are left to Windows' codec (all 2026-12-21, on copies
/// of photo.heic): a crop that starts at an odd column or row, whose chroma it
/// shifts by half a sample; a mirror before a turn, which it applies after it;
/// and a grid's tile with a crop, turn or mirror of its own, which it applies
/// and nothing here does (the primary item's own are done in [`Place`]).
/// `profile`: something else than its boxes tells of one.
pub(crate) fn plan(file: &Heif, profile: bool) -> Option<Picture> {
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
    let mut data = Vec::new();
    more(&mut data, tiles.len()).ok()?;
    for &t in &tiles {
        data.push(file.item_ranges(t).ok()?);
    }
    Some(Picture {
        grid,
        tile: (tw, th),
        coded,
        place,
        look: look(file.nclx(item.id), &sps, profile || file.icc(item.id).is_some(), item.kind == *b"grid")?,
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

/// Why [`Picture::decode`] gave no picture.
#[derive(Debug)]
pub(crate) enum Stopped {
    Cancelled,
    /// Somebody else is to read the file instead.
    Failed(Failed),
}

/// Not every tile came out of the decoder; `short`: of memory, meanwhile.
pub(super) fn left_out(short: bool) -> Failed {
    if short { Failed::Memory } else { Failed::NotPorted("the HEVC decoder left tiles out".to_string()) }
}

/// How many decoders a picture of `tiles` tiles gets from `workers` threads, of
/// which more than `most` gain nothing (`Road::most_decoders`), and the threads
/// of its own each has (0: Windows' choice).
pub(super) fn decoders(workers: usize, tiles: usize, most: usize) -> (usize, u32) {
    if tiles == 1 {
        return (1, 0);
    }
    let n = workers.clamp(1, most);
    (n.min(tiles), if workers > n { 2 } else { 1 })
}

impl Picture {
    /// The upright picture's size.
    pub(crate) fn size(&self) -> (usize, usize) {
        self.place.size
    }

    /// What `road` takes for it with `workers` threads (`Road::holds`).
    pub(crate) fn holds(&self, road: Road, workers: usize) -> u64 {
        let shown = self.tile.0 as u64 * self.tile.1 as u64;
        road.holds(hevc::coded_pixels(&self.head).map_or(shown, |n| n.max(shown)), Format::PLAIN, workers.clamp(1, self.data.len()))
    }

    /// Decode the picture of the file `data` by `road` into `out` (its rows
    /// packed), on at most `workers` threads, telling `rows` as rows from the top
    /// are done. On a failure `out` holds anything.
    pub(crate) fn decode(&self, road: Road, data: &[u8], out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<(), Stopped> {
        let (w, h) = self.place.size;
        if out.len() != w * h * 3 {
            return Err(Stopped::Failed(Failed::NotPorted("the frame and the picture differ in size".to_string())));
        }
        let job = Job::new(self, data, out, cancel, rows).map_err(|_| Stopped::Failed(Failed::Memory))?;
        let (n, threads) = decoders(workers, self.data.len(), road.most_decoders());
        let pixels = self.tile.0 as u64 * self.tile.1 as u64;
        let (n, each, _room) = road.room(n, [(pixels, Format::PLAIN)], cancel)?;
        let crew = Crew { n, apart: false, each, pixels, stop: &|| job.stop.store(true, Ordering::Release), cancel };
        let ran = with_session(road, &crew, &|session| job.tiles_through(session, threads, workers));
        if job.cancelled() {
            return Err(Stopped::Cancelled);
        }
        match ran {
            Err(f) => Err(Stopped::Failed(f)),
            Ok(short) if job.done.load(Ordering::Acquire) != self.data.len() => Err(Stopped::Failed(left_out(short))),
            Ok(_) => Ok(()),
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

/// One picture being decoded.
struct Job<'a> {
    p: &'a Picture,
    data: &'a [u8],
    out: Canvas<'a>,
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
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl<'a> Job<'a> {
    fn new(p: &'a Picture, data: &'a [u8], out: &'a mut [u8], cancel: &'a AtomicI32, rows: &'a dyn RowsDone) -> Result<Job<'a>, Error> {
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
        let tile = |i| Tile { waiting: AtomicUsize::new(neighbours(p.grid, i).count()), nv12: Mutex::new(None), edges: OnceLock::new() };
        let tiles = collected(cols * down, (0..cols * down).map(tile))?;
        Ok(Job {
            p,
            data,
            out: Canvas::new(out, p.place),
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
        })
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire) != 0
    }

    /// One decoder's work: tiles, until there are none. (An error of the session's is
    /// handed on at once: the thread may have been left, and the job be gone.)
    fn tiles_through(&self, session: &Session, threads: u32, workers: usize) -> Result<(), Failed> {
        let mut decoder: Option<Decoder> = None;
        let mut mine: Vec<usize> = Vec::new();
        let taken = |i: usize, px: Coded| match px {
            Coded::Nv12(px) => self.decoded(i, px, workers),
            _ => Err(Failed::NotPorted("the HEVC decoder gave a picture of another kind".to_string())),
        };
        while !self.stop.load(Ordering::Acquire) && !self.cancelled() {
            let Some(&i) = self.order.get(self.next.fetch_add(1, Ordering::Relaxed)) else { break };
            let d = match &mut decoder {
                Some(d) => d,
                // SAFETY: a thread of the session (`with_session`).
                none => none.insert(unsafe { session.decoder((self.p.tile.0 as u32, self.p.tile.1 as u32), Format::PLAIN, threads) }?),
            };
            mine.push(i);
            let coded = joined(self.data, &self.p.data[i])?;
            let nals = nal_units(&coded, self.p.length_size)?;
            // SAFETY: as above.
            unsafe { d.give(&self.p.head, &nals, &mut |k, px| taken(mine[k], px)) }?;
        }
        if let Some(d) = decoder.as_mut().filter(|_| !self.stop.load(Ordering::Acquire) && !self.cancelled()) {
            // SAFETY: as above.
            unsafe { d.finish(&mut |k, px| taken(mine[k], px)) }?;
        }
        Ok(())
    }

    /// Tile `i` is decoded: `px` is read before the decoder writes the next.
    fn decoded(&self, i: usize, px: Nv12, workers: usize) -> Result<(), Failed> {
        let (tw, th) = self.p.tile;
        let from = Pixels { y: px.y, uv: px.uv, stride: px.stride };
        let bad = || Failed::NotPorted("the HEVC decoder gave a tile twice".to_string());
        if self.tiles.len() == 1 {
            // One picture: converted out of the decoder's buffer, on the pool.
            self.tiles[i].edges.set(Edges { top: vec![], bottom: vec![], left: vec![], right: vec![] }).map_err(|_| bad())?;
            let part = self.p.part(i);
            let around = self.around(i, from);
            let step = ROWS_A_TASK;
            spread(part.h.div_ceil(step), workers.min(part.h.div_ceil(4 * step)), |k| {
                self.p.convert(&self.out, part, from, &around, k * step..part.h.min((k + 1) * step));
            });
            self.converted(i);
            return Ok(());
        }
        let mut own = lock(&self.spare).pop().unwrap_or_default();
        own.clear();
        own.try_reserve_exact(tw * (th + th / 2)).map_err(|_| Failed::Memory)?;
        let edges = kept((tw, th), from, &mut own);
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
            self.p.convert(&self.out, part, px, &self.around(j, px), 0..part.h);
            lock(&self.spare).push(own);
            self.converted(j);
        }
        Ok(())
    }

    /// `Picture::around` a whole tile.
    fn around(&self, i: usize, px: Pixels) -> Around {
        self.p.around(i, self.p.part(i), px, &|tile| self.tiles[tile].edges.get())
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

/// The decoded tile `from` into `own`, packed, and its outermost chroma.
fn kept((tw, th): (usize, usize), from: Pixels, own: &mut Vec<u8>) -> Edges {
    own.clear();
    for y in 0..th {
        own.extend_from_slice(&from.y[y * from.stride..][..tw]);
    }
    for y in 0..th / 2 {
        own.extend_from_slice(&from.uv[y * from.stride..][..tw]);
    }
    let uv = |x: usize, y: usize| uv_at(&own[tw * th + y * tw..], x);
    Edges {
        top: own[tw * th..][..tw].to_vec(),
        bottom: own[tw * (th + th / 2 - 1)..][..tw].to_vec(),
        left: (0..th / 2).map(|y| uv(0, y)).collect(),
        right: (0..th / 2).map(|y| uv(tw / 2 - 1, y)).collect(),
    }
}

impl Picture {
    /// The chroma around `part`, all of tile `i` or some of it from an even column and
    /// row on: the tile's own, whose pixels are `px`, its neighbours' (`edges`), and
    /// at the picture's edge the picture's last again (never what a tile holds beyond
    /// it).
    fn around<'e>(&self, i: usize, part: Part, px: Pixels, edges: &dyn Fn(usize) -> Option<&'e Edges>) -> Around {
        let (cols, _) = self.grid;
        let (cw, ch) = (self.tile.0 / 2, self.tile.1 / 2);
        let (all_w, all_h) = (self.coded.0.div_ceil(2) as isize, self.coded.1.div_ceil(2) as isize);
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
            match edges(tile) {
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

    /// Turn rows `rows` of a tile's `part`, whose first pixels are `px`'s, into RGB in
    /// the picture.
    fn convert(&self, out: &Canvas, part: Part, px: Pixels, around: &Around, rows: std::ops::Range<usize>) {
        let look = &self.look;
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
        let line = |y: usize, out: &mut [u8]| {
            let y = y - part.y;
            let ((a, wa), (b, wb)) = look.siting.rows(y);
            let (a, b) = (chroma(a), chroma(b));
            blend(a.0, wa, b.0, wb, &mut uv[2..2 + 2 * cw]);
            blend(&a.1, wa, &b.1, wb, &mut uv[..2]);
            blend(&a.2, wa, &b.2, wb, &mut uv[2 + 2 * cw..]);
            look.row(&px.y[y * px.stride..][..part.w], &uv, out);
        };
        // SAFETY: every pixel belongs to one tile, and each tile's rows are
        // converted by one thread.
        unsafe { out.put(part.x..part.x + part.w, part.y + rows.start..part.y + rows.end, line) }
    }
}

/// A tile as [`Picture::strip`] keeps it: its NV12, packed, and its outermost chroma.
pub(super) struct Cell(Vec<u8>, Edges);

/// What [`Picture::strip`] keeps from one call to the next.
pub(super) type Cells = Kept<Cell>;

impl Picture {
    /// Nothing decoded yet.
    pub(super) fn cells(&self) -> Result<Cells, Error> {
        Kept::new(self.grid, self.tile)
    }

    pub(super) fn shape(&self) -> Shape {
        Shape { grid: self.grid, tile: self.tile, coded: self.coded, place: self.place }
    }

    /// Rows `y` of the upright picture into `out`, packed, a few of all (`big`), by
    /// the tiles they lie in and the chroma around those: the pixels are `decode`'s.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn strip(&self, cells: &mut Cells, slack: usize, road: Road, data: &[u8], y: std::ops::Range<usize>, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<(), Stopped> {
        let place = self.place.rows(y);
        let mut todo = Vec::new();
        let coded = |i: usize| One { size: self.tile, format: Format::PLAIN, head: &self.head, pieces: &self.data[i], length_size: self.length_size, layer: 0, number: i };
        cells.turn_over(place.crop, (1, 1), slack, |i| todo.push(coded(i)));
        decode_apart(road, data, &todo, cancel, workers, &|one, px| {
            let Coded::Nv12(px) = px else {
                return Err(Failed::NotPorted("the HEVC decoder gave a picture of another kind".to_string()));
            };
            let from = Pixels { y: px.y, uv: px.uv, stride: px.stride };
            let mut own = Vec::new();
            own.try_reserve_exact(self.tile.0 * self.tile.1 * 3 / 2).map_err(|_| Failed::Memory)?;
            let edges = kept(self.tile, from, &mut own);
            let _ = cells.tiles[one.number].set(Cell(own, edges));
            Ok(())
        })?;
        let [left, top, right, bottom] = place.crop;
        let (left, top) = (left & !1, top & !1);
        let [across, down] = tiles_under(self.grid, self.tile, [left, top, right, bottom], (0, 0));
        let out = Canvas::new(out, place);
        let cell = |i: usize| cells.tiles[i].get();
        let n = across.len();
        spread_apart(n * down.len(), workers, &|k| {
            let i = (down.start + k / n) * self.grid.0 + across.start + k % n;
            let (all, Some(Cell(own, _))) = (self.part(i), cell(i)) else { return };
            let (x, y) = (all.x.max(left), all.y.max(top));
            let part = Part { x, y, w: right.min(all.x + all.w) - x, h: bottom.min(all.y + all.h) - y };
            let stride = self.tile.0;
            let (luma, uv) = own.split_at(stride * self.tile.1);
            let around = self.around(i, part, Pixels { y: luma, uv, stride }, &|tile| cell(tile).map(|c| &c.1));
            let (dx, dy) = (x - all.x, y - all.y);
            let px = Pixels { y: &luma[dy * stride + dx..], uv: &uv[dy / 2 * stride + dx..], stride };
            self.convert(&out, part, px, &around, 0..part.h);
        });
        Ok(())
    }
}

/// A coded picture for [`decode_apart`].
pub(super) struct One<'a> {
    pub size: (usize, usize),
    pub format: Format,
    pub head: &'a [u8],
    pub pieces: &'a [(usize, usize)],
    pub length_size: usize,
    /// Of the colours or the transparency, and its number there.
    pub layer: usize,
    pub number: usize,
}

/// Decode `todo`, of at most two sorts, by `road` on threads that are not the pool's:
/// `taken` gets each.
pub(super) fn decode_apart(road: Road, data: &[u8], todo: &[One], cancel: &AtomicI32, workers: usize, taken: &(dyn Fn(&One, Coded) -> Result<(), Failed> + Sync)) -> Result<(), Stopped> {
    if todo.is_empty() {
        return Ok(());
    }
    let (most, threads) = decoders(workers, todo.len(), road.most_decoders());
    let sorts = || (0..2).filter_map(|layer| todo.iter().find(|o| o.layer == layer)).map(|o| (o.size.0 as u64 * o.size.1 as u64, o.format));
    let (n, each, _room) = road.room(most, sorts(), cancel)?;
    let (next, done, stop) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(false));
    let stopped = || cancel.load(Ordering::Acquire) != 0 || stop.load(Ordering::Acquire);
    let through = |session: &Session| -> Result<(), Failed> {
        let mut open: [Option<Decoder>; 2] = [None, None];
        let mut mine: [Vec<Option<&One>>; 2] = Default::default();
        // (Each once: one given twice would stand for one that is missing, and nobody was told.)
        let taken = |one: &mut Option<&One>, px: Coded| {
            let one = one.take().ok_or_else(|| Failed::NotPorted("the HEVC decoder gave a tile twice".to_string()))?;
            taken(one, px).inspect(|()| _ = done.fetch_add(1, Ordering::AcqRel))
        };
        while let Some(one) = todo.get(next.fetch_add(1, Ordering::Relaxed)).filter(|_| !stopped()) {
            let d = match &mut open[one.layer] {
                Some(d) => d,
                // SAFETY: a thread of the session (`with_session`).
                none => none.insert(unsafe { session.decoder((one.size.0 as u32, one.size.1 as u32), one.format, threads) }?),
            };
            let mine = &mut mine[one.layer];
            mine.push(Some(one));
            let coded = joined(data, one.pieces)?;
            // SAFETY: as above.
            unsafe { d.give(one.head, &nal_units(&coded, one.length_size)?, &mut |k, px| taken(&mut mine[k], px)) }?;
        }
        for (d, mine) in open.iter_mut().zip(&mut mine) {
            if let Some(d) = d.as_mut().filter(|_| !stopped()) {
                // SAFETY: as above.
                unsafe { d.finish(&mut |k, px| taken(&mut mine[k], px)) }?;
            }
        }
        Ok(())
    };
    let pixels = sorts().map(|s| s.0).sum();
    let mut again = false;
    loop {
        let n = if again { 1 } else { n };
        let ran = with_session(road, &Crew { n, apart: true, each, pixels, stop: &|| stop.store(true, Ordering::Release), cancel }, &through);
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Stopped::Cancelled);
        }
        let failed = match ran {
            Err(f) => f,
            Ok(short) if done.load(Ordering::Acquire) != todo.len() => left_out(short),
            Ok(_) => return Ok(()),
        };
        // (Memory may have been short for a moment that nobody saw: before the picture is
        // called damaged, one decoder tries once more.)
        if again || road.always_says_why() || matches!(failed, Failed::Memory) {
            return Err(Stopped::Failed(failed));
        }
        again = true;
        (next.store(0, Ordering::Release), done.store(0, Ordering::Release), stop.store(false, Ordering::Release));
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

/// The `pieces` of `file` (`item_ranges` checked where they lie) in one.
pub(super) fn joined<'d>(file: &'d [u8], pieces: &[(usize, usize)]) -> Result<Cow<'d, [u8]>, Failed> {
    if let &[(from, to)] = pieces {
        return Ok(Cow::Borrowed(&file[from..to]));
    }
    let mut all = Vec::new();
    all.try_reserve_exact(pieces.iter().map(|(from, to)| to - from).sum()).map_err(|_| Failed::Memory)?;
    pieces.iter().for_each(|&(from, to)| all.extend_from_slice(&file[from..to]));
    Ok(Cow::Owned(all))
}

/// The NAL units of a coded picture's `data`, each behind its length.
pub(super) fn nal_units(data: &[u8], length_size: usize) -> Result<Vec<&[u8]>, Failed> {
    let mut nals = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let cut = || Failed::NotPorted("a tile's data is cut short".to_string());
        let (len, more) = rest.split_at_checked(length_size).ok_or_else(cut)?;
        let len = len.iter().fold(0usize, |n, &b| n << 8 | usize::from(b));
        let (nal, more) = more.split_at_checked(len).filter(|(n, _)| n.len() > 2).ok_or_else(cut)?;
        nals.try_reserve(1).map_err(|_| Failed::Memory)?;
        nals.push(nal);
        rest = more;
    }
    if nals.is_empty() {
        return Err(Failed::NotPorted("a tile has no data".to_string()));
    }
    Ok(nals)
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
    use super::super::place::tests::{placed, TURNS};
    use super::*;

    struct Random(u32);

    impl Random {
        fn next(&mut self, below: usize) -> usize {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) as usize % below
        }
    }

    #[test]
    fn nal_units_lie_behind_their_lengths() {
        let data = [0, 0, 0, 3, 1, 2, 3, 0, 0, 0, 4, 5, 6, 7, 8];
        assert_eq!(nal_units(&data, 4).unwrap(), [&[1, 2, 3][..], &[5, 6, 7, 8]]);
        assert_eq!(nal_units(&[3, 1, 2, 3], 1).unwrap(), [[1, 2, 3]]);
        assert_eq!(joined(&data, &[(4, 7), (11, 13)]).unwrap()[..], [1, 2, 3, 5, 6]);
        assert!(matches!(joined(&data, &[(4, 7)]).unwrap(), Cow::Borrowed([1, 2, 3])));
        for bad in [&data[..14], &data[..10], &data[..0], &[0, 0, 0, 0], &[0, 0, 0, 1, 7], &[255, 255, 255, 255, 1, 2, 3]] {
            assert!(nal_units(bad, 4).is_err(), "{bad:?}");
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
        assert_eq!(decoders(28, 77, 8), (8, 2));
        assert_eq!(decoders(28, 77, usize::MAX), (28, 1));
        assert_eq!(decoders(28, 3, 8), (3, 2));
        assert_eq!(decoders(7, 77, 8), (7, 1), "a prefetch's quarter of the workers");
        assert_eq!(decoders(2, 77, 8), (2, 1));
        assert_eq!(decoders(0, 77, 8), (1, 1));
        assert_eq!(decoders(28, 1, 8), (1, 0));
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
                let job = Job::new(&p, &[], &mut out, &quiet, &watch).unwrap();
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
                                let (y, uv) = bytes.split_at(step * tile.1);
                                job.decoded(i, Nv12 { y, uv, stride: step }, 4).unwrap();
                            }
                        });
                    }
                });
                assert_eq!(job.done.load(Ordering::Acquire), p.data.len());
                let (y, uv) = (vec![0; tile.0 * tile.1], vec![0; tile.0 * tile.1 / 2]);
                assert!(job.decoded(0, Nv12 { y: &y, uv: &uv, stride: tile.0 }, 1).is_err());
                drop(job);
                let told = watch.told.into_inner().unwrap();
                assert!(told.windows(2).all(|w| w[0] <= w[1]) && told.last() == Some(&(p.place.size.1 as u32)), "{told:?}");
                assert!(out == want, "{coded:?} in {grid:?} tiles, {turn:?}, {crop:?}");
            }
        }
    }
}
