//! The HEIC pictures that `heic.rs` leaves out, decoded by this engine
//! (PHASE6_DESIGN 5.1, rules 3, 4 and 12): more than 8 bits, every kind of chroma
//! and none, transparency, a sequence's first picture, colours that only numbers
//! name, and whatever else a system's own codec takes where there is one.
//!
//! `heif.rs` says when it is asked: at once for more than 8 bits and for grey;
//! for all else only when no codec of the system reads the file, so that nothing
//! changes where one does. What is refused is refused in words that name it.
//!
//! The tiles are decoded by whom `hevc_decoder.rs` names, kept as planes, and a row
//! of tiles is turned into RGB across all of them once those below it are there,
//! whose chroma its last pixels need: as `crate::avif` does, with its converter
//! (`avif/yuv.rs`), or by the numbers of the file's colours (`colour/nclx.rs`).

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::heic::{decode_apart, decoders, joined, left_out, nal_units, One, Stopped, START};
use super::heif::{Coded, Failed, Nv12, Samples};
use super::hevc::{self, Sps};
use super::hevc_decoder::{roads, with_session, Crew, Decoder, Format, Road, Session};
use super::nv12::Siting;
use super::place::{crop_start, parted, Canvas, Kept, Place};
use crate::avif::yuv::{self, blend, levels, on_page, reversible, Sample};
use crate::colour::nclx::{self, is_srgb, Light, UNSPECIFIED};
use crate::error::Error;
use crate::isobmff::{self, Colour, Grid, Heif, HvcC, Nclx, Property, ALPHA_URNS};
use crate::messages;
use super::heic_strips::Shape;
use super::heif::NoRows;
use crate::room::{more, places};
use crate::store::RowsDone;
use crate::work::{spread, workers_for_in};

/// Bytes of the file, from the first to the one after the last, in order.
type Pieces = Vec<(usize, usize)>;

/// One coded picture.
#[derive(Clone, Debug)]
struct Tile {
    data: Pieces,
    /// Which of the layer's parameter sets are its own.
    head: usize,
    length_size: usize,
}

/// The coded pictures that make the colours, or the transparency.
#[derive(Clone, Debug)]
struct Layer {
    /// Tiles across and down (1 x 1 for a single picture), and a tile's size.
    grid: (usize, usize),
    tile: (usize, usize),
    /// The size of the picture the tiles make.
    size: (usize, usize),
    format: Format,
    /// What the stream of the first says, where this program can read it.
    sps: Option<Sps>,
    /// Each decoded picture starts at its first column and row.
    from_corner: bool,
    /// Parameter sets, each after a start code.
    heads: Vec<Vec<u8>>,
    /// Row by row.
    tiles: Vec<Tile>,
}

/// How samples become colours.
#[derive(Clone, Debug)]
enum Colours {
    Grey(Vec<u8>),
    /// Green, blue and red as they are.
    Plain(Vec<u8>),
    /// The same in another curve or other primaries; the bits, and full range.
    NamedPlain(Light, u8, bool),
    /// YCgCo-Re.
    Reversible,
    Matrix(yuv::Look),
    /// A curve or primaries that aren't sRGB's, and no profile.
    Named(nclx::Look),
}

/// A HEIC picture as its boxes and its stream's header describe it.
#[derive(Clone, Debug)]
pub(super) struct Picture {
    colour: Layer,
    colours: Colours,
    siting: Siting,
    alpha: Option<Layer>,
    /// The colours are multiplied by the transparency already (`prem`).
    premultiplied: bool,
    place: Place,
    pub icc: Option<Vec<u8>>,
    /// Something is wrong with the file, but not with the picture.
    pub warning: Option<&'static str>,
}

fn name(kind: &[u8; 4]) -> String {
    kind.iter().map(|&b| if b.is_ascii_graphic() || b == b' ' { b as char } else { '?' }).collect()
}

/// Columns and rows of chroma: halved (1) or not.
fn halved(f: Format) -> (usize, usize) {
    (usize::from(matches!(f.chroma, 1 | 2)), usize::from(f.chroma == 1))
}

impl Layer {
    /// Coded pictures alike in kind and size, each with its data and what the file
    /// says of it: its record and its size.
    fn alike(file: &[u8], all: Vec<(Pieces, &HvcC, Option<(u32, u32)>)>) -> Result<Layer, String> {
        let mut layer: Option<Layer> = None;
        let mut tiles = Vec::new();
        more(&mut tiles, all.len()).map_err(|e| e.reason)?;
        for (data, record, size) in all {
            let sets: Vec<&[u8]> = record.nal_units.iter().map(|&(at, len)| &file[at..at + len]).collect();
            let mut head = Vec::new();
            for n in &sets {
                head.extend_from_slice(&START);
                head.extend_from_slice(n);
            }
            let mut tile = Tile { data, head: 0, length_size: record.length_size as usize };
            if let Some(l) = layer.as_mut() {
                if let Some(same) = l.heads.iter().position(|h| *h == head) {
                    tile.head = same;
                    if size.is_none_or(|s| (s.0 as usize, s.1 as usize) == l.tile) {
                        l.tiles.push(tile);
                        continue;
                    }
                }
            }
            let mut spses = sets.iter().filter(|n| n.first().is_some_and(|b| b >> 1 & 63 == 33));
            let sps = match spses.next() {
                // (Else the size would be whatever the file says, however large.)
                Some(n) => Some(hevc::sps(n).ok_or("its parameter sets can't be read")?),
                None => None,
            };
            let shown = sps.map(|s| (s.width - s.left - s.right, s.height - s.top - s.bottom));
            let (w, h) = size.or(shown).ok_or("the file doesn't say how large its picture is")?;
            if w == 0 || h == 0 {
                return Err("the picture has no pixels".to_string());
            }
            if let Some(s) = shown.filter(|&s| s != (w, h) && spses.next().is_none()) {
                return Err(format!("its data makes a picture of {} x {} pixels, not of {w} x {h} as the file says", s.0, s.1));
            }
            let (chroma, bits) = match &sps {
                Some(s) => (s.chroma_format as u8, [s.bit_depth_luma as u8, s.bit_depth_chroma as u8]),
                None => (record.chroma_format, [record.bit_depth_luma, record.bit_depth_chroma]),
            };
            if chroma > 0 && bits[0] != bits[1] {
                return Err(format!("its brightness has {} bits and its colours have {}", bits[0], bits[1]));
            }
            if !(8..=12).contains(&bits[0]) || chroma > 3 {
                return Err(format!("its samples have {} bits", bits[0]));
            }
            let format = Format { chroma, bits: bits[0] };
            let one_set = sets.iter().filter(|n| n.first().is_some_and(|b| b >> 1 & 63 == 33)).count() == 1;
            let from_corner = one_set && sps.is_some_and(|s| (s.left, s.top) == (0, 0));
            let size = (w as usize, h as usize);
            match layer.as_mut() {
                None => {
                    layer = Some(Layer { grid: (1, 1), tile: size, size, format, sps, from_corner, heads: vec![head], tiles: std::mem::take(&mut tiles) });
                    layer.as_mut().expect("just made").tiles.push(tile);
                }
                Some(l) if (l.tile, l.format) == (size, format) => {
                    tile.head = l.heads.len();
                    l.heads.push(head);
                    l.from_corner &= from_corner;
                    l.tiles.push(tile);
                }
                Some(_) => return Err("the pictures of its grid differ in size or kind".to_string()),
            }
        }
        layer.ok_or_else(|| "a grid has no pictures".to_string())
    }

    /// Items `tiles` in a grid, or one alone.
    fn of(file: &Heif, tiles: &[u32], grid: Option<Grid>) -> Result<Layer, String> {
        let mut all = Vec::new();
        more(&mut all, tiles.len()).map_err(|e| e.reason)?;
        for &t in tiles {
            let kind = file.item(t).ok_or_else(|| format!("a picture of its grid is missing (item {t})"))?.kind;
            if !matches!(&kind, b"hvc1" | b"hev1") {
                return Err(unknown_kind(&kind));
            }
            let properties = file.properties_of(t);
            known(&properties)?;
            let own = |p: &Property| matches!(p, Property::Clap { .. } | Property::Irot(0..) | Property::Imir(_));
            if grid.is_some() && properties.iter().any(|(p, _)| own(p)) {
                return Err("a picture of its grid is cropped or turned by itself".to_string());
            }
            let record = file.hvcc(t).ok_or("its picture has no HEVC parameter sets")?;
            all.push((file.item_ranges(t).map_err(|e| e.to_string())?, record, file.ispe(t)));
        }
        let mut layer = Layer::alike(file.data(), all)?;
        if let Some(g) = grid {
            let (cols, rows) = (g.columns as usize, g.rows as usize);
            let (w, h) = (g.width as usize, g.height as usize);
            let (tw, th) = layer.tile;
            let fits = |n: usize, tile: usize, whole: usize, halved: usize| n > 0 && (n - 1) * tile < whole && whole <= n * tile && (n == 1 || tile % (1 << halved) == 0);
            let halved = halved(layer.format);
            if tiles.len() != cols * rows || !fits(cols, tw, w, halved.0) || !fits(rows, th, h, halved.1) {
                return Err(format!("a grid of {cols} x {rows} with {} pictures of {tw} x {th} does not make one of {w} x {h}", tiles.len()));
            }
            (layer.grid, layer.size) = ((cols, rows), (w, h));
        }
        Ok(layer)
    }

    /// Item `id` whole, tile by tile if it is a grid.
    fn item(file: &Heif, id: u32) -> Result<Layer, String> {
        match file.grid(id).map_err(|e| e.to_string())? {
            Some(g) => Layer::of(file, &file.references_from(b"dimg", id), Some(g)),
            None => Layer::of(file, &[id], None),
        }
    }

    /// Pixels of a tile as it is decoded, which may be more than are shown.
    fn coded_pixels(&self) -> u64 {
        let sets = self.heads.iter().filter_map(|h| hevc::coded_pixels(h));
        sets.fold(self.tile.0 as u64 * self.tile.1 as u64, u64::max)
    }

    /// Bytes of its decoded tiles.
    fn bytes(&self) -> u128 {
        let (across, down) = halved(self.format);
        let (w, h) = self.tile;
        let chroma = if self.format.chroma == 0 { 0 } else { 2 * w.div_ceil(1 << across) as u128 * h.div_ceil(1 << down) as u128 };
        (w as u128 * h as u128 + chroma) * if self.format.bits > 8 { 2 } else { 1 } * self.tiles.len() as u128
    }
}

fn unknown_kind(kind: &[u8; 4]) -> String {
    match kind {
        b"iovl" => "its picture is made of several laid over each other (iovl), which this program doesn't draw".to_string(),
        k => format!("its picture is of a kind this program doesn't know ({})", name(k)),
    }
}

/// No property that must be understood is unknown.
fn known(properties: &[(&Property, bool)]) -> Result<(), String> {
    match properties.iter().find_map(|(p, essential)| if let (Property::Other(k), true) = (p, essential) { Some(k) } else { None }) {
        Some(k) => Err(format!("its picture must be shown in a way this program doesn't know ({})", name(k))),
        None => Ok(()),
    }
}

impl Picture {
    /// The picture of the file `data`. `profile`: the one that something else than
    /// its boxes tells of (EXIF).
    pub fn read(data: &[u8], profile: Option<&[u8]>) -> Result<Picture, String> {
        Picture::read_if(data, profile, &|_, _| true)
    }

    /// `read`, if one of its upright size is `wanted`: asked before its colours' tables
    /// are made, which take longer than all else here.
    pub fn read_if(data: &[u8], profile: Option<&[u8]>, wanted: &dyn Fn(usize, usize) -> bool) -> Result<Picture, String> {
        let file = Heif::parse(data).map_err(|e| e.to_string());
        let mut p = match &file {
            Ok(f) if f.primary_item().is_some() => Picture::from_items(f, profile, wanted)?,
            // A sequence: no picture stands still.
            _ => Picture::from_track(data, wanted).map_err(|track| match &file {
                Err(e) => format!("{e}; {track}"),
                Ok(_) => track,
            })?,
        };
        p.warning = file.is_ok_and(|f| f.outside_meta.is_some()).then_some(messages::HEIC_ODD_FILE);
        Ok(p)
    }

    fn from_items(file: &Heif, profile: Option<&[u8]>, wanted: &dyn Fn(usize, usize) -> bool) -> Result<Picture, String> {
        let mut id = file.primary_item().ok_or("the file does not say which picture is the main one")?.id;
        // `iden`: another item's picture, with crops and turns of its own after that one's.
        let mut after: Vec<Vec<&Property>> = Vec::new();
        let (mut nclx, mut icc) = (None, None);
        loop {
            let properties = file.properties_of(id);
            known(&properties)?;
            nclx = nclx.or_else(|| file.nclx(id));
            icc = icc.or_else(|| file.icc(id));
            after.push(properties.into_iter().map(|(p, _)| p).collect());
            if file.item(id).is_none_or(|i| i.kind != *b"iden") {
                break;
            }
            match file.references_from(b"dimg", id)[..] {
                [of] if after.len() < 8 => id = of,
                _ => return Err("it doesn't say which picture it shows (iden)".to_string()),
            }
        }
        let colour = Layer::item(file, id)?;
        let alpha_of = |id: u32| {
            let is_alpha = |p: &Property| matches!(p, Property::AuxC { urn } if ALPHA_URNS.contains(&urn.as_str()));
            file.references_to(b"auxl", id).into_iter().find(|&a| file.properties_of(a).iter().any(|(p, _)| is_alpha(p)))
        };
        let (alpha, premultiplied) = match alpha_of(id) {
            Some(a) => (Some(Layer::item(file, a)?), file.references_from(b"prem", id).contains(&a)),
            // Or one for every tile.
            None => match file.grid(id).map_err(|e| e.to_string())? {
                Some(g) => {
                    let tiles: Option<Vec<u32>> = file.references_from(b"dimg", id).into_iter().map(alpha_of).collect();
                    (tiles.map(|t| Layer::of(file, &t, Some(g))).transpose()?, false)
                }
                None => (None, false),
            },
        };
        let mut place = Place::whole(colour.size.0, colour.size.1);
        for properties in after.iter().rev() {
            place = then(place, properties);
        }
        Picture::new(colour, alpha, premultiplied, place, nclx, icc.or(profile), wanted)
    }

    fn from_track(data: &[u8], wanted: &dyn Fn(usize, usize) -> bool) -> Result<Picture, String> {
        let tracks = isobmff::tracks(data).map_err(|e| e.to_string())?;
        let refers = |t: &isobmff::Track, kind: &[u8; 4], to: u32| t.references.iter().any(|(k, ids)| k == kind && ids.contains(&to));
        let hevc = |t: &isobmff::Track| matches!(&t.kind, b"hvc1" | b"hev1");
        let main = tracks.iter().find(|t| hevc(t) && t.references.iter().all(|(k, _)| k != b"auxl"));
        let main = main.ok_or("the file has no picture in HEVC")?;
        let layer = |t: &isobmff::Track| {
            let record = t.properties.iter().find_map(|p| if let Property::HvcC(c) = p { Some(c) } else { None });
            let record = record.ok_or("its pictures have no HEVC parameter sets")?;
            Layer::alike(data, vec![(vec![t.first], record, Some(t.size))])
        };
        let alpha = tracks.iter().find(|t| hevc(t) && refers(t, b"auxl", main.id));
        let premultiplied = alpha.is_some_and(|a| refers(main, b"prem", a.id));
        let (mut nclx, mut icc) = (None, None);
        for p in &main.properties {
            match p {
                Property::Colr(Colour::Nclx { primaries, transfer, matrix, full_range }) => {
                    nclx = Some(Nclx { primaries: *primaries, transfer: *transfer, matrix: *matrix, full_range: *full_range });
                }
                Property::Colr(Colour::Icc { at, len, .. }) => icc = Some(&data[*at..*at + *len]),
                _ => {}
            }
        }
        let colour = layer(main)?;
        let properties: Vec<&Property> = main.properties.iter().collect();
        let place = then(Place::whole(colour.size.0, colour.size.1), &properties);
        Picture::new(colour, alpha.map(layer).transpose()?, premultiplied, place, nclx, icc, wanted)
    }

    /// The colours: by the file's `nclx`, for what that doesn't say by the stream's
    /// own words, and for what neither says as Windows' codec takes it (`heic::look`).
    #[allow(clippy::too_many_arguments)]
    fn new(colour: Layer, alpha: Option<Layer>, premultiplied: bool, place: Place, nclx: Option<Nclx>, icc: Option<&[u8]>, wanted: &dyn Fn(usize, usize) -> bool) -> Result<Picture, String> {
        if !wanted(place.size.0, place.size.1) {
            return Err(String::new());
        }
        if let Some(a) = alpha.as_ref().filter(|a| a.size != colour.size) {
            return Err(format!("its transparency is {} x {} pixels, the picture {} x {}", a.size.0, a.size.1, colour.size.0, colour.size.1));
        }
        let Format { chroma, bits } = colour.format;
        let sps = colour.sps;
        let said = |own: Option<u16>, stream: Option<u8>| [own, stream.map(u16::from)].into_iter().flatten().find(|&c| c != UNSPECIFIED);
        let primaries = said(nclx.map(|n| n.primaries), sps.and_then(|s| s.primaries)).unwrap_or(UNSPECIFIED);
        let transfer = said(nclx.map(|n| n.transfer), sps.and_then(|s| s.transfer)).unwrap_or(UNSPECIFIED);
        let named = nclx.map(|n| n.matrix).filter(|&m| m != 0 || chroma == 3);
        let matrix = said(named, sps.and_then(|s| s.matrix).filter(|&m| m != 0 || chroma == 3));
        let matrix = matrix.unwrap_or(if icc.is_none() && colour.grid == (1, 1) { 1 } else { 6 });
        let full = nclx.map(|n| n.full_range).or(sps.and_then(|s| s.full_range)).unwrap_or(false);
        let siting = Siting::new(sps.map_or(0, |s| s.chroma_loc)).unwrap_or_else(|| Siting::new(0).expect("the usual place"));
        let light = (icc.is_none() && !is_srgb(primaries, transfer, bits)).then(|| Light::new(primaries, transfer));
        let no_such = || format!("its colours are coded in a way this program does not know (matrix {matrix})");
        let colours = match (matrix, light) {
            (_, None) if chroma == 0 => Colours::Grey(levels(bits, full)),
            (_, Some(l)) if chroma == 0 => Colours::Grey(l.greys(bits, full)),
            (0, None) => Colours::Plain(levels(bits, full)),
            (0, Some(l)) => Colours::NamedPlain(l, bits, full),
            (16, None) if chroma == 3 && full && bits >= 10 => Colours::Reversible,
            (m, light) => {
                let near = match m {
                    // As in `avif::Picture::new`: near enough without constant luminance,
                    // and BT.601's for a number that is none.
                    10 => 9,
                    13 => 12,
                    3 | 15 | 18.. => 6,
                    m => m,
                };
                let halved = halved(colour.format).0 == 1;
                match light {
                    None => Colours::Matrix(yuv::Look::new(yuv::Matrix::new(near, primaries, full, bits).ok_or_else(no_such)?, halved, &siting)),
                    Some(l) => Colours::Named(nclx::Look::new(l, near, primaries, full, bits, halved, &siting).ok_or_else(no_such)?),
                }
            }
        };
        Ok(Picture { colour, colours, siting, alpha, premultiplied, place, icc: icc.map(crate::room::profile), warning: None })
    }

    /// The upright picture's size.
    pub fn size(&self) -> (usize, usize) {
        self.place.size
    }

    /// The size of the coded picture, and where its pixels go.
    #[cfg(target_os = "macos")]
    pub fn coded(&self) -> (usize, usize) {
        self.colour.size
    }

    #[cfg(target_os = "macos")]
    pub fn place(&self) -> Place {
        self.place
    }

    /// Bits of a colour in the file.
    pub fn bits(&self) -> u8 {
        self.colour.format.bits - if matches!(self.colours, Colours::Reversible) { 2 } else { 0 }
    }

    pub fn grey(&self) -> bool {
        self.colour.format.chroma == 0
    }

    pub fn alpha(&self) -> bool {
        self.alpha.is_some()
    }

    fn layers(&self) -> impl Iterator<Item = &Layer> {
        [Some(&self.colour), self.alpha.as_ref()].into_iter().flatten()
    }

    /// The decoded planes, kept beside the picture.
    pub fn planes(&self) -> u128 {
        self.layers().map(Layer::bytes).sum()
    }

    /// Who can decode it, the first one first.
    pub fn roads(&self) -> Vec<Road> {
        let formats: Vec<Format> = self.layers().map(|l| l.format).collect();
        let corner = self.layers().all(|l| l.from_corner);
        roads(&formats).into_iter().filter(|r| corner || r.shows_windows()).collect()
    }

    /// What the first of them takes for it with `workers` threads (`Road::holds`).
    pub fn holds(&self, workers: usize) -> u64 {
        let Some(road) = self.roads().first().copied() else { return 0 };
        self.layers().map(|l| road.holds(l.coded_pixels(), l.format, workers.min(l.tiles.len()))).sum()
    }

    /// Decode the picture of the file `data` into `out` by `road`; all else as
    /// `heic::Picture::decode`.
    pub fn decode(&self, road: Road, data: &[u8], out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<(), Stopped> {
        let (w, h) = self.place.size;
        if out.len() != w * h * 3 {
            return Err(Stopped::Failed(Failed::NotPorted("the frame and the picture differ in size".to_string())));
        }
        let job = Job::new(self, self.place, data, out, cancel, workers, rows).map_err(|_| Stopped::Failed(Failed::Memory))?;
        let (n, threads) = decoders(workers, self.layers().map(|l| l.tiles.len()).sum(), road.most_decoders());
        let (n, each, _room) = road.room(n, self.layers().map(|l| (l.coded_pixels(), l.format)), cancel)?;
        let pixels = self.layers().map(Layer::coded_pixels).sum();
        let crew = Crew { n, apart: false, each, pixels, stop: &|| job.stop.store(true, Ordering::Release), cancel };
        let ran = with_session(road, &crew, &|session| job.tiles_through(session, threads));
        if job.cancelled() {
            return Err(Stopped::Cancelled);
        }
        let done = lock(&job.front).done;
        match ran {
            Err(f) => Err(Stopped::Failed(f)),
            Ok(short) if done != self.colour.size.1 => Err(Stopped::Failed(left_out(short))),
            Ok(_) => Ok(()),
        }
    }
}

/// What [`Picture::strip`] keeps from one call to the next: the tiles of the colours,
/// and of the transparency.
pub(super) type Cells = [Kept<Frame>; 2];

impl Picture {
    /// Nothing decoded yet.
    pub fn cells(&self) -> Result<Cells, Error> {
        let kept = |l: Option<&Layer>| l.map_or(Kept::new((0, 0), (1, 1)), |l| Kept::new(l.grid, l.tile));
        Ok([kept(Some(&self.colour))?, kept(self.alpha.as_ref())?])
    }

    pub fn shape(&self) -> Shape {
        Shape { grid: self.colour.grid, tile: self.colour.tile, coded: self.colour.size, place: self.place }
    }

    /// The bytes of a decoded tile, by layers.
    pub fn each(&self) -> [u128; 2] {
        [Some(&self.colour), self.alpha.as_ref()].map(|l| l.map_or(0, |l| l.bytes() / l.tiles.len() as u128))
    }

    /// `heic::Picture::strip`.
    #[allow(clippy::too_many_arguments)]
    pub fn strip(&self, cells: &mut Cells, slack: usize, road: Road, data: &[u8], y: Range<usize>, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<(), Stopped> {
        let place = self.place.rows(y);
        let mut todo = Vec::new();
        for (layer, (l, cells)) in self.layers().zip(cells.iter_mut()).enumerate() {
            cells.turn_over(place.from_even(), halved(self.colour.format), slack, |i| {
                let t = &l.tiles[i];
                todo.push(One { size: l.tile, format: l.format, head: &l.heads[t.head], pieces: &t.data, length_size: t.length_size, layer, number: i });
            });
        }
        decode_apart(road, data, &todo, cancel, workers, &|one, px| {
            let frame = Frame::of(px, self.layers().nth(one.layer).expect("one of its layers"))?;
            let _ = cells[one.layer].tiles[one.number].set(frame);
            Ok(())
        })?;
        let mut job = Job::new(self, place, data, out, cancel, workers, &NoRows).map_err(|_| Stopped::Failed(Failed::Memory))?;
        let swap = |job: &mut Job, cells: &mut Cells| job.frames.iter_mut().zip(cells).for_each(|(own, cells)| std::mem::swap(own, &mut cells.tiles));
        swap(&mut job, cells);
        parted(&place, 16, workers, &|x, y| job.convert(x, y));
        swap(&mut job, cells);
        Ok(())
    }
}

/// `before`, then cropped, turned and mirrored by `properties` (MIAF 7.3.6.7: in this
/// order whatever the order they are listed in, the first of each). A crop that is
/// not on whole pixels or not inside is left out.
fn then(before: Place, properties: &[&Property]) -> Place {
    let first = |f: fn(&Property) -> bool| properties.iter().copied().find(|p| f(p));
    let mut place = before;
    if let Some(Property::Clap { width, height, horiz_off, vert_off }) = first(|p| matches!(p, Property::Clap { .. })) {
        let whole = |(n, d): (u32, u32)| (d != 0 && n % d == 0 && n > 0).then(|| (n / d) as usize);
        let crop = || {
            let (w, h) = (whole(*width)?, whole(*height)?);
            Some((crop_start(place.size.0, w, *horiz_off)?, crop_start(place.size.1, h, *vert_off)?, w, h))
        };
        if let Some((left, top, w, h)) = crop() {
            place = cropped(place, left, top, w, h);
        }
    }
    if let Some(Property::Irot(angle)) = first(|p| matches!(p, Property::Irot(_))) {
        for _ in 0..angle % 4 {
            place = place.quarter();
        }
    }
    if let Some(Property::Imir(axis)) = first(|p| matches!(p, Property::Imir(_))) {
        place = place.mirrored(axis & 1);
    }
    place
}

/// The part of `w` x `h` from (`left`, `top`) on of a picture that may be turned
/// already.
fn cropped(p: Place, left: usize, top: usize, w: usize, h: usize) -> Place {
    // The coded column or row that lands on upright place `to`, by the line that
    // moves with it.
    let from = |line: [isize; 3], to: usize| ((to as isize - line[0]) * (line[1] + line[2])) as usize;
    let span = |line: [isize; 3], start: usize, n: usize| {
        let (a, b) = (from(line, start), from(line, start + n - 1));
        (a.min(b), a.max(b) + 1)
    };
    let (across, down) = (span(p.col, left, w), span(p.row, top, h));
    let ((x0, x1), (y0, y1)) = if p.col[1] != 0 { (across, down) } else { (down, across) };
    let moved = |line: [isize; 3], by: usize| [line[0] - by as isize, line[1], line[2]];
    Place { crop: [x0, y0, x1, y1], size: (w, h), col: moved(p.col, left), row: moved(p.row, top) }
}

/// A decoded tile: its planes, packed.
pub(super) enum Frame {
    U8([Vec<u8>; 3]),
    U16([Vec<u16>; 3]),
}

/// A sample whose planes a [`Frame`] can hold.
trait Planar: Sample {
    fn planes(frame: &Frame) -> Option<&[Vec<Self>; 3]>;
}

impl Planar for u8 {
    fn planes(frame: &Frame) -> Option<&[Vec<u8>; 3]> {
        if let Frame::U8(p) = frame { Some(p) } else { None }
    }
}

impl Planar for u16 {
    fn planes(frame: &Frame) -> Option<&[Vec<u16>; 3]> {
        if let Frame::U16(p) = frame { Some(p) } else { None }
    }
}

/// `h` rows of `w` values, one after the other.
fn packed<T>(w: usize, h: usize, mut row: impl FnMut(usize, &mut Vec<T>)) -> Result<Vec<T>, Failed> {
    let mut v = Vec::new();
    v.try_reserve_exact(w * h).map_err(|_| Failed::Memory)?;
    (0..h).for_each(|y| row(y, &mut v));
    if v.len() == w * h { Ok(v) } else { Err(cut()) }
}

fn cut() -> Failed {
    Failed::NotPorted("the HEVC decoder gave a picture cut short".to_string())
}

impl Frame {
    fn of(px: Coded, l: &Layer) -> Result<Frame, Failed> {
        let (across, down) = halved(l.format);
        let sizes = [0, 1, 2].map(|p| match p {
            0 => l.tile,
            _ if l.format.chroma == 0 => (0, 0),
            _ => (l.tile.0.div_ceil(1 << across), l.tile.1.div_ceil(1 << down)),
        });
        let other = || Failed::NotPorted("the HEVC decoder gave a picture of another kind".to_string());
        // Three planes, or U and V in pairs, whose samples are `size_of::<T>()` bytes.
        fn split<T>(px: Nv12, sizes: [(usize, usize); 3], one: impl Fn(&[u8]) -> T) -> Result<[Vec<T>; 3], Failed> {
            let wide = size_of::<T>();
            let line = |p: usize, y: usize| {
                let (from, long) = if p == 0 { (px.y, sizes[0].0) } else { (px.uv, 2 * sizes[1].0) };
                from.get(y * px.stride..y * px.stride + long * wide).unwrap_or(&[])
            };
            let [y, u, v] = [0, 1, 2].map(|p| {
                let step = if p == 0 { wide } else { 2 * wide };
                packed(sizes[p].0, sizes[p].1, |y, to| to.extend(line(p, y).chunks_exact(step).map(|s| one(&s[if p == 2 { wide } else { 0 }..][..wide]))))
            });
            Ok([y?, u?, v?])
        }
        match px {
            Coded::Nv12(px) if l.format == Format::PLAIN => split(px, sizes, |s| s[0]).map(Frame::U8),
            // (The value lies in the high bits.)
            Coded::P010(px) if l.format == (Format { chroma: 1, bits: 10 }) => split(px, sizes, |s| u16::from_le_bytes([s[0], s[1]]) >> 6).map(Frame::U16),
            Coded::Nv12(_) | Coded::P010(_) => Err(other()),
            Coded::Planes(planes) => {
                fn all<T: Copy>(planes: [(&[T], usize); 3], sizes: [(usize, usize); 3]) -> Result<[Vec<T>; 3], Failed> {
                    let [y, u, v] = [0, 1, 2].map(|p| {
                        let ((from, stride), (w, h)) = (planes[p], sizes[p]);
                        packed(w, h, |y, to| to.extend_from_slice(from.get(y * stride..y * stride + w).unwrap_or(&[])))
                    });
                    Ok([y?, u?, v?])
                }
                if l.format.bits > 8 {
                    let mut p = [(&[][..], 0); 3];
                    for ((to, from), _) in p.iter_mut().zip(&planes).zip(sizes).filter(|(_, s)| s.0 > 0) {
                        let Samples::U16(v) = from.samples else { return Err(other()) };
                        *to = (v, from.stride);
                    }
                    all(p, sizes).map(Frame::U16)
                } else {
                    let mut p = [(&[][..], 0); 3];
                    for ((to, from), _) in p.iter_mut().zip(&planes).zip(sizes).filter(|(_, s)| s.0 > 0) {
                        let Samples::U8(v) = from.samples else { return Err(other()) };
                        *to = (v, from.stride);
                    }
                    all(p, sizes).map(Frame::U8)
                }
            }
        }
    }
}

/// Rows, or columns where the picture is turned a quarter, that one pool task turns
/// into RGB, and the pixels worth another thread (`crate::avif` has the reasons).
const ROWS_A_TASK: usize = 64;
const COLUMNS_A_TASK: usize = 128;
const PIXELS_A_WORKER: usize = 1 << 17;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// How far a picture has come, in rows of the coded picture.
#[derive(Default)]
struct Front {
    /// Rows of tiles decoded from the top.
    lanes: usize,
    /// Rows given out to be turned into RGB.
    given: usize,
    /// Rows that are RGB from the top, and those further down.
    done: usize,
    later: Vec<Range<usize>>,
}

/// One picture being decoded.
struct Job<'a> {
    p: &'a Picture,
    file: &'a [u8],
    out: Canvas<'a>,
    cancel: &'a AtomicI32,
    workers: usize,
    rows: &'a dyn RowsDone,
    /// The next tile to decode, of all; and the tiles in their order: from the top,
    /// colours and transparency by turns.
    next: AtomicUsize,
    order: Vec<(usize, usize)>,
    /// The tiles decoded, of the colours and the transparency.
    frames: [Vec<OnceLock<Frame>>; 2],
    /// Per row of the colours' tiles: how many are still to be decoded.
    left: Vec<AtomicUsize>,
    front: Mutex<Front>,
    stop: AtomicBool,
}

impl<'a> Job<'a> {
    fn new(p: &'a Picture, place: Place, file: &'a [u8], out: &'a mut [u8], cancel: &'a AtomicI32, workers: usize, rows: &'a dyn RowsDone) -> Result<Job<'a>, Error> {
        let layers = [Some(&p.colour), p.alpha.as_ref()];
        // (The transparency need not be cut into the same tiles.)
        let mut left: Vec<AtomicUsize> = (0..p.colour.grid.1).map(|_| AtomicUsize::new(0)).collect();
        let mut order = Vec::new();
        more(&mut order, layers.iter().flatten().map(|l| l.tiles.len()).sum())?;
        let frames = |l: Option<&Layer>| places(l.map_or(0, |l| l.tiles.len()));
        for (which, l) in layers.into_iter().enumerate().filter_map(|(k, l)| Some((k, l?))) {
            for i in 0..l.tiles.len() {
                let lane = lane(p, l, i);
                *left[lane].get_mut() += 1;
                order.push((lane, i, which));
            }
        }
        order.sort_unstable();
        Ok(Job {
            p,
            file,
            out: Canvas::new(out, place),
            cancel,
            workers,
            rows,
            next: AtomicUsize::new(0),
            order: order.into_iter().map(|(_, i, which)| (which, i)).collect(),
            frames: [frames(layers[0])?, frames(layers[1])?],
            left,
            front: Mutex::default(),
            stop: AtomicBool::new(false),
        })
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire) != 0
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.cancelled()
    }

    fn layer(&self, which: usize) -> &'a Layer {
        match (&self.p.alpha, which) {
            (Some(a), 1) => a,
            _ => &self.p.colour,
        }
    }

    /// One worker's: coded pictures, until there are none. (`heic::Job::tiles_through`.)
    fn tiles_through(&self, session: &Session, threads: u32) -> Result<(), Failed> {
        let mut open: [Option<Decoder>; 2] = [None, None];
        let mut mine: [Vec<usize>; 2] = Default::default();
        while !self.stopped() {
            let Some(&(which, i)) = self.order.get(self.next.fetch_add(1, Ordering::Relaxed)) else { break };
            let l = self.layer(which);
            let d = match &mut open[which] {
                Some(d) => d,
                // SAFETY: a thread of the session (`with_session`).
                none => none.insert(unsafe { session.decoder((l.tile.0 as u32, l.tile.1 as u32), l.format, threads) }?),
            };
            let mine = &mut mine[which];
            mine.push(i);
            let coded = joined(self.file, &l.tiles[i].data)?;
            let nals = nal_units(&coded, l.tiles[i].length_size)?;
            // SAFETY: as above.
            unsafe { d.give(&l.heads[l.tiles[i].head], &nals, &mut |k, px| self.decoded(which, mine[k], px)) }?;
        }
        for (which, d) in open.iter_mut().enumerate() {
            if let Some(d) = d.as_mut().filter(|_| !self.stopped()) {
                // SAFETY: as above.
                unsafe { d.finish(&mut |k, px| self.decoded(which, mine[which][k], px)) }?;
            }
        }
        Ok(())
    }

    fn decoded(&self, which: usize, i: usize, px: Coded) -> Result<(), Failed> {
        let l = self.layer(which);
        let frame = Frame::of(px, l)?;
        self.frames[which][i].set(frame).map_err(|_| Failed::NotPorted("the HEVC decoder gave a tile twice".to_string()))?;
        if self.left[lane(self.p, l, i)].fetch_sub(1, Ordering::AcqRel) == 1 {
            self.convert_ready();
        }
        Ok(())
    }

    /// Turn the rows into RGB that have all they need since the last tile.
    fn convert_ready(&self) {
        let (h, th) = (self.p.colour.size.1, self.p.colour.tile.1);
        let ready = {
            let mut f = lock(&self.front);
            while self.left.get(f.lanes).is_some_and(|l| l.load(Ordering::Acquire) == 0) {
                f.lanes += 1;
            }
            // The last pair of rows waits for the chroma below it.
            let upto = if f.lanes == self.left.len() { h } else { (f.lanes * th).saturating_sub(2 * halved(self.p.colour.format).1) };
            let from = f.given;
            f.given = from.max(upto);
            from..f.given
        };
        let (w, _) = self.p.colour.size;
        let rows_stay = self.p.place.col[1] != 0;
        let (along, step) = if rows_stay { (ready.len(), ROWS_A_TASK) } else { (w, COLUMNS_A_TASK) };
        let workers = workers_for_in(w * ready.len(), PIXELS_A_WORKER, self.workers);
        spread(along.div_ceil(step), workers, |k| {
            if self.stopped() {
                return;
            }
            let part = k * step..along.min((k + 1) * step);
            let (columns, rows) = if rows_stay { (0..w, ready.start + part.start..ready.start + part.end) } else { (part, ready.clone()) };
            self.convert(columns, rows.clone());
            if rows_stay {
                self.converted(rows);
            }
        });
        if !rows_stay && !self.stopped() {
            self.converted(ready);
        }
    }

    /// Rows `rows` of the coded picture are in the upright one: tell of those
    /// done from the top, where they are its rows too.
    fn converted(&self, rows: Range<usize>) {
        let mut f = lock(&self.front);
        f.later.push(rows);
        let before = f.done;
        while let Some(k) = f.later.iter().position(|r| r.start == f.done) {
            f.done = f.later.swap_remove(k).end;
        }
        let place = &self.p.place;
        if f.done > before && place.row[2] == 1 {
            let upto = (place.row[0] + f.done as isize).clamp(0, place.size.1 as isize) as u32;
            if upto > 0 {
                self.rows.rows_done(upto);
            }
        }
    }

    /// Turn columns `x` (from an even one) of rows `y` into RGB.
    fn convert(&self, x: Range<usize>, y: Range<usize>) {
        if self.p.colour.format.bits > 8 {
            self.convert_of::<u16>(x, y);
        } else {
            self.convert_of::<u8>(x, y);
        }
    }

    fn convert_of<T: Planar>(&self, x: Range<usize>, y: Range<usize>) {
        let p = self.p;
        let (mut uv, mut wide) = (Vec::new(), Vec::new());
        // (As much as `Tiles::line` puts there. Without room the picture isn't used.)
        let plain = matches!(p.colours, Colours::Plain(_) | Colours::Reversible | Colours::NamedPlain(..));
        if !crate::room::had(&mut uv, 2 * (x.len() + 4)) || !crate::room::had(&mut wide, if plain { 3 * x.len() } else { 0 }) {
            return;
        }
        let colours = Tiles { layer: &p.colour, frames: &self.frames[0] };
        let alpha = p.alpha.as_ref().map(|a| {
            // (0 is clear and the largest number opaque whatever the stream says of its
            // range: that is of colours, and encoders leave it at "limited" beside a
            // transparency that isn't. libheif takes it so, too.)
            (Tiles { layer: a, frames: &self.frames[1] }, levels(a.format.bits, true))
        });
        let line = |y: usize, out: &mut [u8]| {
            colours.line::<T>(p, x.clone(), y, &mut uv, &mut wide, out);
            match &alpha {
                Some((a, levels)) if a.layer.format.bits > 8 => a.cover::<u16>(levels, x.clone(), y, p.premultiplied, out),
                Some((a, levels)) => a.cover::<u8>(levels, x.clone(), y, p.premultiplied, out),
                None => {}
            }
        };
        // SAFETY: `convert_ready` gives out each row once, and its tasks part it.
        unsafe { self.out.put(x.clone(), y, line) }
    }
}

/// The first row of the colours' tiles that needs coded picture `i` of layer `l`.
fn lane(p: &Picture, l: &Layer, i: usize) -> usize {
    (i / l.grid.0 * l.tile.1 / p.colour.tile.1).min(p.colour.grid.1 - 1)
}

/// A sample by its table; one that is too large as the largest.
fn level(levels: &[u8], number: u16) -> u8 {
    levels[usize::from(number).min(levels.len() - 1)]
}

/// A layer's decoded tiles as one picture.
struct Tiles<'a> {
    layer: &'a Layer,
    frames: &'a [OnceLock<Frame>],
}

impl<'a> Tiles<'a> {
    /// The samples `x` of row `y` of a plane, tile by tile: where each part
    /// starts, from `x`'s first, and its samples.
    fn parts<T: Planar>(&self, plane: usize, x: Range<usize>, y: usize) -> impl Iterator<Item = (usize, &'a [T])> {
        let (across, down) = if plane > 0 { halved(self.layer.format) } else { (0, 0) };
        let (w, h) = (self.layer.tile.0.div_ceil(1 << across), self.layer.tile.1.div_ceil(1 << down));
        let (cols, frames) = (self.layer.grid.0, self.frames);
        (x.start / w..x.end.div_ceil(w)).map(move |c| {
            let planes = frames[y / h * cols + c].get().and_then(T::planes).expect("a row is turned when its tiles are decoded");
            let row = &planes[plane][y % h * w..][..w];
            let (from, to) = (x.start.max(c * w), x.end.min((c + 1) * w));
            (from - x.start, &row[from - c * w..to - c * w])
        })
    }

    /// The colours of pixels `x` of row `y`, as RGB.
    fn line<T: Planar>(&self, p: &Picture, x: Range<usize>, y: usize, uv: &mut Vec<i16>, wide: &mut Vec<u16>, out: &mut [u8]) {
        let bits = self.layer.format.bits;
        match &p.colours {
            Colours::Grey(levels) => {
                for (at, part) in self.parts::<T>(0, x, y) {
                    for (px, &v) in out[3 * at..].chunks_exact_mut(3).zip(part) {
                        px.fill(level(levels, v.number()));
                    }
                }
            }
            Colours::Plain(_) | Colours::Reversible | Colours::NamedPlain(..) => {
                wide.resize(3 * x.len(), 0);
                for (plane, to) in [(0, 1), (1, 2), (2, 0)] {
                    for (at, part) in self.parts::<T>(plane, x.clone(), y) {
                        wide[3 * at + to..].iter_mut().step_by(3).zip(part).for_each(|(o, v)| *o = v.number());
                    }
                }
                match &p.colours {
                    Colours::NamedPlain(light, bits, full) => {
                        let (black, span) = if *full { (0, (1u32 << bits) - 1) } else { (16 << (bits - 8), 219 << (bits - 8)) };
                        wide.iter_mut().for_each(|v| *v = (u32::from(*v).saturating_sub(black) * 65535 / span).min(65535) as u16);
                        light.rgb(wide, 3, out);
                    }
                    Colours::Plain(levels) => out.iter_mut().zip(&*wide).for_each(|(o, &v)| *o = level(levels, v)),
                    _ => out.chunks_exact_mut(3).zip(wide.chunks_exact(3)).for_each(|(px, v)| px.copy_from_slice(&reversible(v[1], v[2], v[0], bits))),
                }
            }
            Colours::Matrix(_) | Colours::Named(_) => {
                let (across, _) = halved(self.layer.format);
                self.chroma::<T>(&p.siting, x.clone(), y, uv);
                for (at, part) in self.parts::<T>(0, x, y) {
                    let (uv, out) = (&uv[2 * (at >> across)..], &mut out[3 * at..]);
                    match &p.colours {
                        Colours::Named(look) => look.row(part, uv, out),
                        Colours::Matrix(look) => look.row(part, uv, out),
                        _ => {}
                    }
                }
            }
        }
    }

    /// The chroma of pixels `x` of row `y`, as `yuv::Look::row` takes it: blended
    /// from the two rows of samples about it, and where it is halved with a
    /// sample more at either end, the picture's last ones doubled.
    fn chroma<T: Planar>(&self, siting: &Siting, x: Range<usize>, y: usize, uv: &mut Vec<i16>) {
        let (halved_x, halved_y) = halved(self.layer.format);
        let (w, h) = (self.layer.size.0.div_ceil(1 << halved_x), self.layer.size.1.div_ceil(1 << halved_y));
        let ((a, wa), (b, wb)) = if halved_y == 1 { siting.rows(y) } else { ((y as isize, 4), (y as isize, 0)) };
        let [a, b] = [a, b].map(|r| r.clamp(0, h as isize - 1) as usize);
        // Of the samples wanted, those there are.
        let wanted = if halved_x == 1 { (x.start / 2) as isize - 1..x.end.div_ceil(2) as isize + 1 } else { x.start as isize..x.end as isize };
        let have = wanted.start.max(0) as usize..w.min(wanted.end as usize);
        let before = (have.start as isize - wanted.start) as usize;
        uv.resize(2 * wanted.len(), 0);
        let own = &mut uv[2 * before..][..2 * have.len()];
        let [ua, ub, va, vb] = [(1, a), (1, b), (2, a), (2, b)].map(|(plane, row)| self.parts::<T>(plane, have.clone(), row));
        let middle = 1 << (self.layer.format.bits - 1);
        for ((((at, ua), (_, ub)), (_, va)), (_, vb)) in ua.zip(ub).zip(va).zip(vb) {
            blend([ua, ub], [va, vb], [wa, wb], middle, &mut own[2 * at..][..2 * ua.len()]);
        }
        if before > 0 {
            uv.copy_within(2..4, 0);
        }
        let end = 2 * (before + have.len());
        if end < uv.len() {
            uv.copy_within(end - 2..end, end);
        }
    }

    /// Lay the RGB pixels `x` of row `y` on the page, by this transparency.
    fn cover<T: Planar>(&self, levels: &[u8], x: Range<usize>, y: usize, premultiplied: bool, out: &mut [u8]) {
        for (at, part) in self.parts::<T>(0, x, y) {
            for (px, &a) in out[3 * at..].chunks_exact_mut(3).zip(part) {
                on_page(px, level(levels, a.number()), premultiplied);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::place::tests::{placed, TURNS};
    use super::*;

    #[test]
    fn a_crop_after_a_turn_is_of_the_turned_picture() {
        for turn in TURNS {
            for first in [None, Some((3, 5, 40, 30))] {
                let mut p = Place::whole(50, 41);
                if let Some((l, t, w, h)) = first {
                    p = p.cropped(l, t, w, h);
                }
                let p = placed(p, turn);
                let (left, top, w, h) = (4, 2, 21, 17);
                let c = cropped(p, left, top, w, h);
                let mut seen = 0;
                for y in p.crop[1]..p.crop[3] {
                    for x in p.crop[0]..p.crop[2] {
                        let (col, row) = p.at(x, y);
                        let (col, row) = (col - left as isize, row - top as isize);
                        let inside = (0..w as isize).contains(&col) && (0..h as isize).contains(&row);
                        let shown = (c.crop[0]..c.crop[2]).contains(&x) && (c.crop[1]..c.crop[3]).contains(&y);
                        assert_eq!(inside, shown, "{turn:?} {first:?} {x} {y}");
                        if inside {
                            assert_eq!(c.at(x, y), (col, row));
                            seen += 1;
                        }
                    }
                }
                assert_eq!((seen, c.size), (w * h, (w, h)));
            }
        }
    }
}
