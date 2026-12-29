//! AVIF (PHASE5_DESIGN 4.3, P5-3): the container by `isobmff.rs`, the coded
//! pictures by dav1d (`decode.rs`), and their pixels turned into RGB
//! (`yuv.rs`) on dfv_core's pool, straight into the picture's own rows.
//!
//! At open the boxes and the stream's header are read ([`Picture::read`]);
//! nothing is decoded. What is shown:
//!
//! - the primary item, a single `av01` or a `grid` of them; of a sequence
//!   (`avis`) its first picture (all of them: `frames.rs`);
//! - of a picture in layers the one the file names (`lsel`), or else the
//!   best; a smaller one is made as large as the picture;
//! - its transparency (`auxl`), of the whole or tile by tile, on the page;
//! - cropped and turned by `clap`, `irot` and `imir`, in this order whatever
//!   the order they are listed in (HEIF's rule for AVIF). A crop that is not
//!   on whole pixels is left out, as browsers do;
//! - in the colours the file's `nclx` names, or else the stream: any matrix
//!   but SMPTE 2085's, ICtCp's and YCgCo-Ro's, which are refused. Primaries
//!   other than sRGB's get a profile, and PQ, HLG and other curves are brought
//!   to sRGB by `lit.rs` (`colour::nclx::of_avif`; PHASE6_DESIGN 5.1, F23).
//!
//! **No seams.** A row of a grid is turned into RGB across all its tiles,
//! once those below it, whose chroma its last pixels need, are decoded.

mod decode;
pub(crate) mod frames;
mod lit;
mod rich;
#[doc(hidden)]
pub mod strips;
pub(crate) mod yuv;

use std::borrow::Cow;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::budget::{or_with_fewer, usable_cpus, Budget};
use crate::clib::dav1d::{LAYOUT_I400, LAYOUT_I444};
use crate::colour::nclx::{of_avif, Light};
use crate::error::Error;
use crate::isobmff::{self, At, Colour, Heif, Nclx, Property, Samples, Track, ALPHA_URNS};
use crate::mapped::Mapped;
use crate::messages;
use crate::rich::Got;
use crate::room::{more, places};
use crate::small::nv12::Siting;
use crate::small::place::{crop_start, Canvas, Place};
use crate::small::{fits_room, slurp, Refused};
use crate::sniff::Kind;
use crate::store::{Beside, Header, Opaque, Plan, RowsDone, Whole};
use crate::work::{spread, workers_for_in};
use crate::BAND;
use decode::{Decoder, Failed, Format, Frame, Stream};
use yuv::{blend, levels, on_page, reversible, Look, Matrix, Sample};

/// AVIF is read (`kinds` asks).
pub const READY: bool = true;

/// Bytes of the file, from the first to the one after the last, in order.
type Pieces = Vec<(usize, usize)>;

/// The coded pictures that make the colours, or the transparency.
struct Layer {
    /// Tiles across and down (1 x 1 for a single picture), and a tile's size.
    grid: (usize, usize),
    tile: (usize, usize),
    /// The size of the picture the tiles make.
    size: (usize, usize),
    /// What the first tile's stream says; the others must agree.
    stream: Stream,
    /// The operating point to decode (`a1op`), and of a picture in layers
    /// the one to show (`lsel`).
    point: u8,
    shown: Option<u16>,
    /// Where each tile's data lies, tiles row by row.
    data: Vec<Pieces>,
}

/// How samples become colours.
enum Colours {
    /// (Each sample's byte, and whether their range is full.)
    Grey(Vec<u8>, bool),
    /// Green, blue and red as they are.
    Plain(Vec<u8>, bool),
    /// YCgCo-Re.
    Reversible,
    Matrix(Look),
}

/// An AVIF picture as its boxes and its stream's header describe it.
struct Picture {
    colour: Layer,
    colours: Colours,
    siting: Siting,
    alpha: Option<Layer>,
    /// The colours are multiplied by the transparency already (`prem`).
    premultiplied: bool,
    place: Place,
    /// The file's profile, or one for the primaries it names.
    icc: Option<Vec<u8>>,
    /// What its curve makes of the colours, where that isn't sRGB's (`lit.rs`).
    light: Option<Light>,
    /// It is the first of several.
    moves: bool,
    /// `Header::apart`.
    apart: Option<Beside>,
}

/// Whether a picture of this size is to be read.
type Wanted<'a> = &'a dyn Fn(usize, usize) -> bool;

/// It isn't. (Nobody is told.)
const NOT_WANTED: &str = "not wanted";

/// The kinds of a track's pictures: those a camera films in are among them.
const FILMS: [&isobmff::FourCc; 7] = [b"av01", b"hvc1", b"hev1", b"avc1", b"avc3", b"vp08", b"vp09"];

/// The tracks of a sequence: of its colours, and of its transparency.
struct Tracks {
    main: Track,
    alpha: Option<Track>,
}

impl Layer {
    /// Items `tiles` in a grid, or one alone.
    fn of(file: &Heif, tiles: &[u32], grid: Option<isobmff::Grid>) -> Result<Layer, String> {
        let first = *tiles.first().ok_or("a grid has no pictures")?;
        if let Some(&t) = tiles.iter().find(|&&t| file.item(t).is_none_or(|i| i.kind != *b"av01")) {
            return Err(format!("item {t} is no AV1 picture"));
        }
        let mut data = Vec::new();
        more(&mut data, tiles.len()).map_err(|e| e.reason)?;
        for &t in tiles {
            data.push(file.item_ranges(t).map_err(|e| e.to_string())?);
        }
        let properties: Vec<&Property> = file.properties_of(first).into_iter().map(|(p, _)| p).collect();
        let mut layer = Layer::single(file.data(), data, &properties)?;
        if let Some(g) = grid {
            let (cols, rows) = (g.columns as usize, g.rows as usize);
            let (w, h) = (g.width as usize, g.height as usize);
            let (tw, th) = layer.tile;
            let fits = |n: usize, tile: usize, whole: usize, halved: usize| (n - 1) * tile < whole && whole <= n * tile && (n == 1 || tile % (1 << halved) == 0);
            let halved = layer.stream.format.halved();
            if tiles.len() != cols * rows || !fits(cols, tw, w, halved.0) || !fits(rows, th, h, halved.1) {
                return Err(format!("a grid of {cols} x {rows} pictures of {tw} x {th} does not make one of {w} x {h}"));
            }
            (layer.grid, layer.size) = ((cols, rows), (w, h));
        }
        Ok(layer)
    }

    /// The first of the coded pictures `pieces`, as if it were alone.
    fn single(file: &[u8], pieces: Vec<Pieces>, properties: &[&Property]) -> Result<Layer, String> {
        let stream = joined(file, &pieces[0]).and_then(|d| decode::stream(&d)).ok_or("the picture's AV1 data does not start as it should")?;
        if stream.size.0 == 0 || stream.size.1 == 0 {
            return Err("the picture has no pixels".to_string());
        }
        let point = properties.iter().find_map(|p| if let Property::A1op(n) = p { Some(*n) } else { None }).unwrap_or(0);
        let shown = properties.iter().find_map(|p| if let Property::Lsel(n) = p { Some(*n) } else { None }).filter(|&n| n != 0xFFFF);
        Ok(Layer { grid: (1, 1), tile: stream.size, size: stream.size, stream, point, shown, data: pieces })
    }

    fn bytes(&self) -> u128 {
        self.stream.format.bytes(self.tile.0, self.tile.1) * self.data.len() as u128
    }

    /// Coded picture `i`, decoded: `threads` as [`Decoder::open`] has it. (Stopped by
    /// `cancel` it fails.)
    fn decode<'a>(&self, file: &'a [u8], i: usize, open: &mut Option<Decoder<'a>>, threads: usize, cancel: &AtomicI32) -> Result<Frame, Failed> {
        let d = match open {
            Some(d) => d,
            none => none.insert(Decoder::open(threads, self.tile, self.point, self.shown)?),
        };
        // One that takes long enough to be given up inside.
        let data = joined(file, &self.data[i]).ok_or(Failed::Memory)?;
        let frame = if self.tile.0 * self.tile.1 < 4_000_000 { d.decode(data) } else { d.decode_unless(data, cancel) }?;
        let ((w, h), (tw, th)) = (frame.size(), self.tile);
        if frame.format() == self.stream.format {
            if (w, h) == (tw, th) {
                return Ok(frame);
            }
            // A layer may be smaller than the picture its stream announces.
            if w <= tw && h <= th && joined(file, &self.data[i]).and_then(|d| decode::stream(&d)).is_some_and(|s| s.size == self.tile) {
                return frame.scaled(self.tile);
            }
        }
        Err(Failed::Bad("a picture's data is not what its header says".to_string()))
    }

    /// Item `id` whole, tile by tile if it is a grid.
    fn item(file: &Heif, id: u32) -> Result<Layer, String> {
        match file.grid(id).map_err(|e| e.to_string())? {
            Some(g) => Layer::of(file, &file.references_from(b"dimg", id), Some(g)),
            None => Layer::of(file, &[id], None),
        }
    }
}

/// The data `pieces` of a coded picture; None when there is no memory to join them.
fn joined<'d>(file: &'d [u8], pieces: &Pieces) -> Option<Cow<'d, [u8]>> {
    match pieces[..] {
        [(from, to)] => Some(Cow::Borrowed(&file[from..to])),
        _ => crate::room::or_left_out(crate::room::joined(file, pieces)).map(Cow::Owned),
    }
}

impl Tracks {
    fn find(data: &[u8]) -> Result<Tracks, String> {
        let mut tracks = isobmff::tracks(data).map_err(|e| e.to_string())?;
        let shows = |t: &Track| t.kind == *b"av01" && t.references.iter().all(|(k, _)| k != b"auxl");
        let main = tracks.iter().position(shows).ok_or("the file has no track of AV1 pictures")?;
        let main = tracks.remove(main);
        let alpha = tracks.into_iter().find(|t| t.kind == *b"av01" && t.refers(b"auxl", main.id));
        Ok(Tracks { main, alpha })
    }

    /// The first picture.
    fn picture(&self, data: &[u8], wanted: Wanted) -> Result<Picture, String> {
        let layer = |t: &Track| Layer::single(data, vec![vec![t.first]], &t.properties.iter().collect::<Vec<_>>());
        let Tracks { main, alpha } = self;
        let premultiplied = alpha.as_ref().is_some_and(|a| main.refers(b"prem", a.id));
        let (mut nclx, mut icc) = (None, None);
        for p in &main.properties {
            match p {
                Property::Colr(Colour::Nclx { primaries, transfer, matrix, full_range }) => {
                    nclx = Some(Nclx { primaries: *primaries, transfer: *transfer, matrix: *matrix, full_range: *full_range });
                }
                Property::Colr(Colour::Icc { at, len, .. }) => icc = Some(crate::room::profile(&data[*at..*at + *len])),
                _ => {}
            }
        }
        let alpha = alpha.as_ref().map(layer).transpose()?;
        let p = Picture::new(layer(main)?, alpha, premultiplied, &main.properties.iter().collect::<Vec<_>>(), nclx, icc, wanted)?;
        let two = |t: &Samples| {
            let mut at = At::default();
            (0..2).all(|_| matches!(t.next(data, &mut at), Ok(Some(_))))
        };
        let all = self.samples();
        Ok(Picture { moves: all[0].as_ref().is_some_and(two) && (self.alpha.is_none() || all[1].as_ref().is_some_and(two)), ..p })
    }

    fn samples(&self) -> [Option<Samples>; 2] {
        [Some(&self.main), self.alpha.as_ref()].map(|t| t.and_then(|t| t.samples.clone()))
    }
}

/// Whether the file holds a still picture and a film beside each other: where the
/// `film` is shown, that no frame of it is the still one, else that it has another
/// picture than that. (By their data: most sequences name their first frame as the
/// still picture, too. One that is coded anew, if only better, is another.)
fn apart(data: &[u8], film: bool) -> bool {
    // (Most files have no tracks: the boxes are all that is looked at.)
    let Ok(tracks) = isobmff::tracks(data) else { return false };
    let shows = |t: &&Track| FILMS.contains(&&t.kind) && t.references.iter().all(|(k, _)| k != b"auxl");
    let Ok(file) = Heif::parse_avif(data) else { return false };
    let Some(Ok(still)) = file.primary_item().map(|item| file.item_ranges(item.id)) else { return false };
    // What is left to be looked at, in bytes: the frames of a sound file lie one behind
    // another, and all of them together are no longer than it. (A damaged one can name
    // the same bytes a million times.)
    let mut left = data.len();
    let mut same = |(from, to): (usize, usize)| match still[..] {
        [(a, b)] if (a, b) == (from, to) => true,
        [(a, b)] if b - a == to - from && b - a <= left => {
            left -= b - a;
            data[a..b] == data[from..to]
        }
        _ => false,
    };
    // (So are their numbers: none has less than 4 bytes.)
    let mut frames = data.len() / 4;
    for track in tracks.iter().filter(shows) {
        let mut at = At::default();
        let mut only = Some(track.first);
        loop {
            let frame = match &track.samples {
                Some(samples) => samples.next(data, &mut at).map(|s| s.map(|s| s.data)),
                None => Ok(only.take()),
            };
            // (Of one that is damaged, and maybe more behind it, no other can be asked for.)
            let is_still = match frame {
                Ok(Some(frame)) => same(frame),
                Ok(None) => break,
                Err(_) if film => break,
                Err(_) => false,
            };
            if is_still == film {
                return !film;
            }
            frames = frames.saturating_sub(1);
            if frames == 0 {
                return !film || Picture::from_items(data, &|_, _| true).is_ok();
            }
        }
    }
    // (A still picture that can't be opened is none.)
    film && Picture::from_items(data, &|_, _| true).is_ok()
}

impl Picture {
    fn read(data: &[u8]) -> Result<Picture, String> {
        Picture::read_if(data, &|_, _| true)
    }

    /// `read`, if one of its upright size is `wanted`: asked before its colours' tables
    /// are made, which take longer than all else here (HDR: 12 ms).
    fn read_if(data: &[u8], wanted: Wanted) -> Result<Picture, String> {
        // A sequence's own first picture is in its track; some have a still
        // picture beside it, which need not be the same (libavif goes by the
        // brand as well).
        let moving = data.get(8..12) == Some(b"avis");
        let from_track = || Tracks::find(data)?.picture(data, wanted);
        let (p, film) = match moving.then(from_track) {
            Some(Ok(p)) => (p, true),
            // (Not the still picture beside a film that isn't.)
            Some(Err(track)) if track == NOT_WANTED => return Err(track),
            Some(Err(track)) => (Picture::from_items(data, wanted).map_err(|item| format!("{track}; {item}"))?, false),
            None => (Picture::from_items(data, wanted)?, false),
        };
        let beside = if film { Beside::Still } else { Beside::Film };
        Ok(Picture { apart: apart(data, film).then_some(beside), ..p })
    }

    fn from_items(data: &[u8], wanted: Wanted) -> Result<Picture, String> {
        let file = Heif::parse_avif(data).map_err(|e| e.to_string())?;
        let id = file.primary_item().ok_or("the file does not say which picture is the main one")?.id;
        let colour = Layer::item(&file, id)?;
        let alpha_of = |id: u32| {
            let is_alpha = |p: &Property| matches!(p, Property::AuxC { urn } if ALPHA_URNS.contains(&urn.as_str()));
            file.references_to(b"auxl", id).into_iter().find(|&a| file.properties_of(a).iter().any(|(p, _)| is_alpha(p)))
        };
        let (alpha, premultiplied) = match alpha_of(id) {
            Some(a) => (Some(Layer::item(&file, a)?), file.references_from(b"prem", id).contains(&a)),
            // Or one for every tile.
            None => match file.grid(id).map_err(|e| e.to_string())? {
                Some(g) => {
                    let tiles: Option<Vec<u32>> = file.references_from(b"dimg", id).into_iter().map(alpha_of).collect();
                    (tiles.map(|t| Layer::of(&file, &t, Some(g))).transpose()?, false)
                }
                None => (None, false),
            },
        };
        let properties: Vec<&Property> = file.properties_of(id).into_iter().map(|(p, _)| p).collect();
        Picture::new(colour, alpha, premultiplied, &properties, file.nclx(id), file.icc(id).map(crate::room::profile), wanted)
    }

    /// `nclx`: the file's own words on its colours, which come before the
    /// stream's.
    #[allow(clippy::too_many_arguments)]
    fn new(
        colour: Layer,
        alpha: Option<Layer>,
        premultiplied: bool,
        properties: &[&Property],
        nclx: Option<Nclx>,
        icc: Option<Vec<u8>>,
        wanted: Wanted,
    ) -> Result<Picture, String> {
        let place = place(colour.size, properties);
        if !wanted(place.size.0, place.size.1) {
            return Err(NOT_WANTED.to_string());
        }
        if let Some(a) = alpha.as_ref().filter(|a| a.size != colour.size) {
            return Err(format!("its transparency is {} x {} pixels, the picture {} x {}", a.size.0, a.size.1, colour.size.0, colour.size.1));
        }
        let s = colour.stream;
        let Format { layout, bits } = s.format;
        let own = Nclx { primaries: s.primaries, transfer: s.transfer, matrix: s.matrix, full_range: s.full_range };
        let Nclx { primaries, transfer, matrix, full_range: full } = nclx.unwrap_or(own);
        // Green, blue and red have no halved planes: where the file says so
        // of one that has, the stream's own word counts.
        let matrix = if matrix == 0 && s.format.halved().0 == 1 { s.matrix } else { matrix };
        let siting = Siting::new([1, 0, 2][s.chroma_position.clamp(0, 2) as usize]).ok_or("")?;
        let colours = match matrix {
            _ if layout == LAYOUT_I400 => Colours::Grey(levels(bits, full), full),
            0 if layout == LAYOUT_I444 => Colours::Plain(levels(bits, full), full),
            16 if layout == LAYOUT_I444 && full && bits >= 10 => Colours::Reversible,
            _ => {
                let near = match matrix {
                    // Constant luminance: near enough to the same without it,
                    // which is what other readers show.
                    10 => 9,
                    13 => 12,
                    // A file that doesn't say, or names none there is, means
                    // BT.601's, as every reader takes it.
                    0 | 2 | 3 | 15 | 18.. => 6,
                    m => m,
                };
                let m = Matrix::new(near, primaries, full, bits);
                let m = m.ok_or_else(|| format!("its colours are coded in a way this program does not know (matrix {matrix})"))?;
                Colours::Matrix(Look::new(m, s.format.halved().0 == 1, &siting))
            }
        };
        let (icc, light) = if icc.is_some() { (icc, None) } else { of_avif(primaries, transfer, layout == LAYOUT_I400) };
        Ok(Picture { colour, colours, siting, alpha, premultiplied, place, icc, light, moves: false, apart: None })
    }

    /// Bits of a colour in the file.
    fn bits(&self) -> u8 {
        self.colour.stream.format.bits - if matches!(self.colours, Colours::Reversible) { 2 } else { 0 }
    }
}

/// Where the pixels go: cropped, turned, then mirrored (MIAF 7.3.6.7).
fn place(size: (usize, usize), properties: &[&Property]) -> Place {
    let first = |f: fn(&Property) -> bool| properties.iter().copied().find(|p| f(p));
    let mut place = Place::whole(size.0, size.1);
    if let Some(Property::Clap { width, height, horiz_off, vert_off }) = first(|p| matches!(p, Property::Clap { .. })) {
        let whole = |(n, d): (u32, u32)| (d != 0 && n % d == 0 && n > 0).then(|| (n / d) as usize);
        let crop = || {
            let (w, h) = (whole(*width)?, whole(*height)?);
            Some((crop_start(size.0, w, *horiz_off)?, crop_start(size.1, h, *vert_off)?, w, h))
        };
        if let Some((left, top, w, h)) = crop() {
            place = place.cropped(left, top, w, h);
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

/// The reader's refusal: what the file is, and why it can't be read.
fn unreadable(why: impl Into<String>) -> Error {
    Error::unreadable(messages::unreadable_kind(Kind::Avif.display_name()), [why.into()]).final_()
}

/// `_plan_array` for AVIF (`formats._read_avif`): its header, and the picture
/// left to be decoded at load.
pub(crate) fn plan(path: &Path, budget: Budget) -> Result<(Header, Plan), Error> {
    let mut header = Header::new(path, Kind::Avif);
    let refused = |r: Refused| match r {
        Refused::Error(e) => e,
        Refused::Said(why) => unreadable(why),
        Refused::Unidentified => unreadable("it is not known"),
    };
    let data = slurp(&header.file, budget, "AVIF", true).map_err(refused)?;
    let p = Picture::read(&data).map_err(unreadable)?;
    let grey = matches!(p.colours, Colours::Grey(..));
    let channels = if grey { 1 } else { 3 } + usize::from(p.alpha.is_some());
    let (w, h) = p.colour.size;
    fits_room(w, h, channels * if p.colour.stream.format.bits > 8 { 2 } else { 1 }, budget, "AVIF").map_err(refused)?;
    (header.width, header.height) = (p.place.size.0 as u32, p.place.size.1 as u32);
    header.bits = p.bits();
    header.grey = grey;
    header.alpha = p.alpha.is_some();
    header.icc = p.icc.as_deref().map(crate::room::profile);
    header.moves = p.moves;
    header.apart = p.apart;
    header.band_h = BAND;
    header.how = "AVIF".to_string();
    // (Of a picture in layers another may be kept beside the one shown.)
    let scratch = [Some(&p.colour), p.alpha.as_ref()].into_iter().flatten().map(|l| l.bytes() * if l.shown.is_some() { 2 } else { 1 }).sum();
    header.more = rich::more(&p);
    let avif = Avif { data, picture: p, scratch: scratch as u64, opaque: header.opaque.clone() };
    Ok((header, Plan::Whole { decode: Box::new(avif), scratch }))
}

/// An AVIF file to be decoded at load.
struct Avif {
    data: Mapped,
    picture: Picture,
    /// Bytes that its planes take.
    scratch: u64,
    opaque: Opaque,
}

/// A load nobody follows.
struct Unheard;

impl RowsDone for Unheard {
    fn rows_done(&self, _: u32) {}
    fn again(&self) {}
}

impl Whole for Avif {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &Unheard)
    }

    /// `cancel` is asked before each coded picture, inside a large one, and between
    /// the rows turned into RGB.
    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        let (w, h) = self.picture.place.size;
        if out.len() != w * h * 3 {
            return Err(Error::internal("the frame and the AVIF picture differ in size"));
        }
        let (p, data) = (&self.picture, &self.data);
        let opaque = if let Some(out) = lit::Lit::<3>::new(p, p.place, out) {
            decoded(p, data, &out, cancel, workers, rows)?;
            out.opaque
        } else {
            let out = Page::new(out, p.place);
            decoded(p, data, &out, cancel, workers, rows)?;
            out.opaque
        };
        if opaque.into_inner() {
            self.opaque.tell();
        }
        Ok(None)
    }

    fn rich(&self, _floats: bool, budget: Budget, cancel: &AtomicI32) -> Option<Result<Got, Error>> {
        rich::more(&self.picture).map(|more| rich::read(self, more, budget, cancel).map(Got::shown))
    }
}

/// All of a picture into `out`.
fn decoded(p: &Picture, data: &[u8], out: &dyn Out, cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<(), Error> {
    or_with_fewer(workers, cancel, |workers| Job::new(p, data, out, cancel, workers, rows)?.run(), || rows.again())
}

/// How many decoders a picture gets from `workers` threads, and how many
/// threads each has: dav1d gains from one more for every million samples, up
/// to 8, and for every 0.5 MB of data (a picture of 5.8 million samples and
/// 0.2 MB is fastest with 6 of 32 CPUs, photo.avif of 27 million and 0.3 MB
/// with 8, DFV's own 4:4:4 export of the same with 16, its lossless one of
/// 16 MB with all; a picture coded in one tile gains nothing, and loses
/// little; measured 2026-12-21).
fn decoders(workers: usize, tiles: usize, samples: u128, bytes: u128) -> (usize, usize) {
    let useful = ((samples as f64 / 1e6).min(8.0) + bytes as f64 / 5e5).ceil() as usize;
    let threads = useful.clamp(1, workers.max(1));
    let n = if tiles == 1 { 1 } else { threads.min(tiles) };
    (n, threads / n)
}

/// dav1d gains as good as nothing from its eighth thread, and on 8 CPUs that one stands
/// in the way of whoever turns the rows into RGB meanwhile: 65.0 ms with it, 63.6
/// without (P6-N4).
fn of_eight(workers: usize, cpus: Option<usize>) -> usize {
    if cpus == Some(8) { workers.min(7) } else { workers }
}

/// Rows one pool task turns into RGB; or columns, where the picture is turned
/// a quarter and they become its rows: so no two tasks are first to write
/// the same pages of memory (photo.avif turned: 45 ms with blocks across
/// each other, 25 so).
const ROWS_A_TASK: usize = 64;
const COLUMNS_A_TASK: usize = 128;

/// Pixels that are worth another thread to turn into RGB.
const PIXELS_A_WORKER: usize = 1 << 18;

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

/// Turns the decoded pictures into pixels, and puts them where they go.
trait Out: Sync {
    /// Columns `x` (from an even one) of rows `y`. (`Job::convert_ready` gives
    /// out each row once, and its tasks part it.)
    fn convert(&self, job: &Job, x: Range<usize>, y: Range<usize>);
}

/// 8-bit RGB, laid on the page.
struct Page<'a> {
    canvas: Canvas<'a>,
    /// Nothing was seen through so far.
    opaque: AtomicBool,
}

/// One picture being decoded.
struct Job<'a> {
    p: &'a Picture,
    file: &'a [u8],
    out: &'a dyn Out,
    cancel: &'a AtomicI32,
    workers: usize,
    decoders: (usize, usize),
    rows: &'a dyn RowsDone,
    /// The next tile to decode: those of the first row, colours then
    /// transparency, those of the second ...
    next: AtomicUsize,
    /// The tiles decoded, of the colours and the transparency.
    frames: [Vec<OnceLock<Frame>>; 2],
    /// Per row of tiles: how many are still to be decoded.
    left: Vec<AtomicUsize>,
    front: Mutex<Front>,
    stop: AtomicBool,
    failed: Mutex<Option<Failed>>,
}

impl<'a> Job<'a> {
    fn new(p: &'a Picture, file: &'a [u8], out: &'a dyn Out, cancel: &'a AtomicI32, workers: usize, rows: &'a dyn RowsDone) -> Result<Job<'a>, Error> {
        let layers = [Some(&p.colour), p.alpha.as_ref()];
        let bytes: usize = layers.iter().flatten().flat_map(|l| &l.data).flatten().map(|(from, to)| to - from).sum();
        let samples: u128 = layers.iter().flatten().map(|l| l.bytes() / if l.stream.format.bits > 8 { 2 } else { 1 }).sum();
        let lanes = p.colour.grid.1;
        // (The transparency need not be cut into the same tiles.)
        let mut left: Vec<AtomicUsize> = (0..lanes).map(|_| AtomicUsize::new(0)).collect();
        let frames = |l: Option<&Layer>| places(l.map_or(0, |l| l.data.len()));
        for l in layers.into_iter().flatten() {
            for i in 0..l.data.len() {
                *left[lane(p, l, i)].get_mut() += 1;
            }
        }
        Ok(Job {
            p,
            file,
            out,
            cancel,
            workers,
            decoders: decoders(of_eight(workers, usable_cpus()), p.colour.data.len(), samples, bytes as u128),
            rows,
            next: AtomicUsize::new(0),
            frames: [frames(layers[0])?, frames(layers[1])?],
            left,
            front: Mutex::default(),
            stop: AtomicBool::new(false),
            failed: Mutex::new(None),
        })
    }

    /// All of it.
    fn run(self) -> Result<(), Error> {
        let (decoders, _) = self.decoders;
        spread(decoders, decoders, |_| self.work());
        self.ended()
    }

    /// Whether it went well so far, as an answer.
    fn ended(&self) -> Result<(), Error> {
        if self.cancelled() {
            return Err(Error::cancelled());
        }
        match lock(&self.failed).take() {
            Some(Failed::Memory) => Err(Error::memory(messages::NO_MEMORY_TO_READ)),
            Some(Failed::Bad(why)) => Err(unreadable(why)),
            None => Ok(()),
        }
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

    /// Coded picture `n` of all: its layer and its number there. By turns, as
    /// far as both layers have one.
    fn tile(&self, n: usize) -> Option<(usize, usize)> {
        let (c, a) = (self.frames[0].len(), self.frames[1].len());
        let both = 2 * c.min(a);
        match n {
            _ if n < both => Some((n % 2, n / 2)),
            _ if n < c + a => Some((usize::from(a > c), n - c.min(a))),
            _ => None,
        }
    }

    /// One decoder's work: coded pictures, until there are none.
    fn work(&self) {
        let mut open: [Option<Decoder>; 2] = [None, None];
        while let Some((which, i)) = Some(self.next.fetch_add(1, Ordering::Relaxed)).filter(|_| !self.stopped()).and_then(|n| self.tile(n)) {
            if let Err(f) = self.decode(&mut open, which, i) {
                self.fail(f);
            }
        }
    }

    fn fail(&self, why: Failed) {
        self.stop.store(true, Ordering::Release);
        lock(&self.failed).get_or_insert(why);
    }

    fn decode(&self, open: &mut [Option<Decoder<'a>>; 2], which: usize, i: usize) -> Result<(), Failed> {
        let l = self.layer(which);
        let frame = l.decode(self.file, i, &mut open[which], self.decoders.1, self.cancel)?;
        if self.tile(self.next.load(Ordering::Relaxed)).is_none() {
            // The last ones: their decoders' memory is let go before the
            // picture's own is filled.
            *open = [None, None];
        }
        self.landed(which, i, frame);
        Ok(())
    }

    /// Tile `i` of a layer is there.
    fn landed(&self, which: usize, i: usize, frame: Frame) {
        let l = self.layer(which);
        let _ = self.frames[which][i].set(frame);
        if self.left[lane(self.p, l, i)].fetch_sub(1, Ordering::AcqRel) == 1 {
            self.convert_ready();
        }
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
            let halved = self.p.colour.stream.format.halved().1;
            let upto = if f.lanes == self.left.len() { h } else { (f.lanes * th).saturating_sub(2 * halved) };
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
            self.out.convert(self, columns, rows.clone());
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

    /// The tiles of the colours, and of the transparency.
    fn tiles(&self) -> (Tiles<'_>, Option<Tiles<'_>>) {
        let tiles = |layer, k: usize| Tiles { layer, frames: &self.frames[k] };
        (tiles(&self.p.colour, 0), self.p.alpha.as_ref().map(|a| tiles(a, 1)))
    }
}

impl Out for Page<'_> {
    fn convert(&self, job: &Job, x: Range<usize>, y: Range<usize>) {
        if job.p.colour.stream.format.bits > 8 {
            self.of::<u16>(job, x, y)
        } else {
            self.of::<u8>(job, x, y)
        }
    }
}

impl<'a> Page<'a> {
    fn new(out: &'a mut [u8], place: Place) -> Page<'a> {
        Page { canvas: Canvas::new(out, place), opaque: AtomicBool::new(true) }
    }

    fn of<T: Sample>(&self, job: &Job, x: Range<usize>, y: Range<usize>) {
        let p = job.p;
        let mut uv = Vec::new();
        // (As much as `Tiles::chroma` puts there. Without room the picture isn't used.)
        if !crate::room::had(&mut uv, 2 * (x.len() + 4)) {
            return;
        }
        let (colours, alpha) = job.tiles();
        let alpha = alpha.map(|a| (levels(a.layer.stream.format.bits, a.layer.stream.full_range), a));
        let mut opaque = true;
        let line = |y: usize, out: &mut [u8]| {
            colours.line::<T>(p, x.clone(), y, &mut uv, out);
            opaque &= match &alpha {
                Some((levels, a)) if a.layer.stream.format.bits > 8 => a.cover::<u16>(levels, x.clone(), y, p.premultiplied, out),
                Some((levels, a)) => a.cover::<u8>(levels, x.clone(), y, p.premultiplied, out),
                None => true,
            }
        };
        // SAFETY: each row is given out once, and its tasks part it (`Out::convert`).
        unsafe { self.canvas.put(x.clone(), y, line) }
        self.opaque.fetch_and(opaque, Ordering::Relaxed);
    }
}

/// The first row of the colours' tiles that needs coded picture `i` of layer `l`.
fn lane(p: &Picture, l: &Layer, i: usize) -> usize {
    i / l.grid.0 * l.tile.1 / p.colour.tile.1
}

/// A sample by its table; one that is too large (see [`Sample`]) as the largest.
fn level(levels: &[u8], number: u16) -> u8 {
    levels[usize::from(number).min(levels.len() - 1)]
}

/// The chroma of the last pixel of a row of odd width, for a row of that pixel; `uv`
/// is the row's. Its sample was made of this column alone, there being no other: so
/// it isn't blended with the one before, wherever samples lie. (As libyuv has it, by
/// which libavif goes for 8 bits. The last row of an odd height libyuv does blend,
/// and libavif the last column of more bits; so does this.)
fn alone(uv: &[i16]) -> [i16; 6] {
    let [.., u, v, _, _] = *uv else { return [0; 6] };
    [u, v, u, v, u, v]
}

/// A layer's decoded tiles as one picture.
struct Tiles<'a> {
    layer: &'a Layer,
    frames: &'a [OnceLock<Frame>],
}

impl<'a> Tiles<'a> {
    /// The samples `x` of row `y` of a plane, tile by tile: where each part
    /// starts, from `x`'s first, and its samples.
    fn parts<T: Sample>(&self, plane: usize, x: Range<usize>, y: usize) -> impl Iterator<Item = (usize, &'a [T])> {
        let (halved_x, halved_y) = if plane > 0 { self.layer.stream.format.halved() } else { (0, 0) };
        let (w, h) = (self.layer.tile.0.div_ceil(1 << halved_x), self.layer.tile.1.div_ceil(1 << halved_y));
        let (cols, frames) = (self.layer.grid.0, self.frames);
        (x.start / w..x.end.div_ceil(w)).map(move |c| {
            let row = frames[y / h * cols + c].get().expect("a row is turned when its tiles are decoded").row::<T>(plane, y % h);
            let (from, to) = (x.start.max(c * w), x.end.min((c + 1) * w));
            (from - x.start, &row[from - c * w..to - c * w])
        })
    }

    /// The colours of pixels `x` of row `y`, as RGB.
    fn line<T: Sample>(&self, p: &Picture, x: Range<usize>, y: usize, uv: &mut Vec<i16>, out: &mut [u8]) {
        let bits = self.layer.stream.format.bits;
        match &p.colours {
            Colours::Grey(levels, _) => {
                for (at, part) in self.parts::<T>(0, x, y) {
                    for (px, &v) in out[3 * at..].chunks_exact_mut(3).zip(part) {
                        px.fill(level(levels, v.number()));
                    }
                }
            }
            Colours::Plain(..) | Colours::Reversible => {
                let [g, b, r] = [0, 1, 2].map(|plane| self.parts::<T>(plane, x.clone(), y));
                for (((at, g), (_, b)), (_, r)) in g.zip(b).zip(r) {
                    for (((px, &g), &b), &r) in out[3 * at..].chunks_exact_mut(3).zip(g).zip(b).zip(r) {
                        let v = [r, g, b].map(Sample::number);
                        px.copy_from_slice(&match &p.colours {
                            Colours::Plain(levels, _) => v.map(|v| level(levels, v)),
                            _ => reversible(v[1], v[2], v[0], bits),
                        });
                    }
                }
            }
            Colours::Matrix(look) => {
                let (halved, _) = self.layer.stream.format.halved();
                self.chroma::<T>(&p.siting, x.clone(), y, uv);
                for (at, part) in self.parts::<T>(0, x.clone(), y) {
                    look.row(part, &uv[2 * (at >> halved)..], &mut out[3 * at..]);
                }
                if self.ends_alone(&x) {
                    let (at, last) = (x.len() - 1, x.end - 1);
                    if let Some((_, part)) = self.parts::<T>(0, last..x.end, y).next() {
                        look.row(part, &alone(uv), &mut out[3 * at..]);
                    }
                }
            }
        }
    }

    /// Whether the last of the pixels `x` is the picture's last column, with halved
    /// chroma a sample of its own ([`alone`]).
    fn ends_alone(&self, x: &Range<usize>) -> bool {
        let format = self.layer.stream.format;
        format.halved().0 == 1 && format.bits == 8 && x.end == self.layer.size.0 && x.end % 2 == 1 && !x.is_empty()
    }

    /// The chroma of pixels `x` of row `y`, as `Look::row` takes it: blended
    /// from the two rows of samples about it, and where it is halved with a
    /// sample more at either end, the picture's last ones doubled.
    fn chroma<T: Sample>(&self, siting: &Siting, x: Range<usize>, y: usize, uv: &mut Vec<i16>) {
        let (halved_x, halved_y) = self.layer.stream.format.halved();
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
        let middle = 1 << (self.layer.stream.format.bits - 1);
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

    /// The opacity of pixels `x` of row `y`, this being the transparency.
    fn opacity<T: Sample>(&self, levels: &[u8], x: Range<usize>, y: usize, out: &mut [u8]) {
        for (at, part) in self.parts::<T>(0, x, y) {
            out[at..].iter_mut().zip(part).for_each(|(o, &a)| *o = level(levels, a.number()));
        }
    }

    /// Lay the RGB pixels `x` of row `y` on the page, by this transparency.
    /// Whether there was nothing to do.
    fn cover<T: Sample>(&self, levels: &[u8], x: Range<usize>, y: usize, premultiplied: bool, out: &mut [u8]) -> bool {
        let mut opaque = true;
        for (at, part) in self.parts::<T>(0, x, y) {
            if part.iter().all(|&a| level(levels, a.number()) == 255) {
                continue;
            }
            opaque = false;
            for (px, &a) in out[3 * at..].chunks_exact_mut(3).zip(part) {
                on_page(px, level(levels, a.number()), premultiplied);
            }
        }
        opaque
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::small::place::tests::{placed, TURNS};

    pub(super) fn fixture(name: &str) -> Vec<u8> {
        let dir = std::env::var_os("DFV_FIXTURES").map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("target").join("fixtures"),
            std::path::PathBuf::from,
        );
        std::fs::read(dir.join(name)).unwrap_or_else(|e| panic!("{name} ({e}): run make.py"))
    }

    fn decoded(p: &Picture, file: &[u8], workers: usize, rows: &dyn RowsDone, out: &mut [u8]) {
        let quiet = AtomicI32::new(0);
        let out = Page { canvas: Canvas::new(out, p.place), opaque: AtomicBool::new(true) };
        let job = Job::new(p, file, &out, &quiet, workers, rows).unwrap();
        let n = job.decoders.0;
        spread(n, n, |_| job.work());
        assert!(lock(&job.failed).is_none());
        assert_eq!(lock(&job.front).done, p.colour.size.1);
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

    #[test]
    fn rows_told_are_final_whatever_the_turn() {
        // Every turn and a crop of a grid, by several threads: the picture
        // turned as a whole, its rows told from the top as they come.
        for name in ["avif_grid.avif", "avif_grid_10.avif", "avif_grid_alpha.avif", "avif_grid_tile_alpha.avif", "avif_422.avif"] {
            let file = fixture(name);
            let mut p = Picture::read(&file).unwrap();
            let (w, h) = p.colour.size;
            let mut whole = vec![0; w * h * 3];
            decoded(&p, &file, 1, &Unheard, &mut whole);
            for turn in TURNS {
                for crop in [None, Some((31, 17, 101, 99))] {
                    let mut place = Place::whole(w, h);
                    if let Some((x, y, w, h)) = crop {
                        place = place.cropped(x, y, w, h);
                    }
                    p.place = placed(place, turn);
                    let mut want = vec![0; p.place.size.0 * p.place.size.1 * 3];
                    let [left, top, right, bottom] = p.place.crop;
                    for y in top..bottom {
                        for x in left..right {
                            let (c, r) = p.place.at(x, y);
                            let to = (r as usize * p.place.size.0 + c as usize) * 3;
                            want[to..to + 3].copy_from_slice(&whole[(y * w + x) * 3..][..3]);
                        }
                    }
                    for workers in [1, 2, 7] {
                        let mut out = vec![0; want.len()];
                        let watch = Watch { out: out.as_ptr(), want: &want, row: p.place.size.0 * 3, told: Mutex::default() };
                        decoded(&p, &file, workers, &watch, &mut out);
                        assert!(out == want, "{name}, turn {turn:?}, crop {crop:?}, {workers} workers");
                        let told = lock(&watch.told).clone();
                        if p.place.row[2] == 1 {
                            assert_eq!(told.last(), Some(&(p.place.size.1 as u32)), "{name}: {told:?}");
                        } else {
                            assert!(told.is_empty(), "{name}: {told:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_matrix_but_a_few_opens() {
        // avif_444.avif (matrix 6) saying another in its `nclx`.
        let file = fixture("avif_444.avif");
        let at = file.windows(8).position(|w| w == b"colrnclx").unwrap() + 8;
        let look = |primaries: u8, matrix: u8| {
            let mut f = file.clone();
            (f[at + 1], f[at + 5]) = (primaries, matrix);
            Picture::read(&f).map(|p| match p.colours {
                Colours::Matrix(look) => Some(look),
                _ => None,
            })
        };
        for (like, codes) in [(6, &[2, 3, 5, 15, 18, 200][..]), (9, &[10]), (12, &[13])] {
            for &code in codes {
                assert_eq!(look(9, code).unwrap(), look(9, like).unwrap(), "{code}");
            }
        }
        assert_eq!(look(1, 0).unwrap(), None, "green, blue and red as they are");
        assert_eq!(look(250, 12).unwrap(), look(1, 1).unwrap(), "primaries nobody knows");
        for code in [11, 14, 16, 17] {
            let why = look(1, code).err().unwrap();
            assert!(why.contains(&format!("matrix {code}")), "{why}");
        }
    }

    #[test]
    fn halved_planes_are_never_green_blue_and_red() {
        // Matrix 0 in the `nclx` of a picture that can't have it: its
        // stream's, or BT.601 where that names none.
        for name in ["avif_420.avif", "avif_422.avif"] {
            let file = fixture(name);
            let at = file.windows(8).position(|w| w == b"colrnclx").unwrap() + 8;
            let look = |matrix: u8, stream: u16| {
                let mut f = file.clone();
                f[at + 5] = matrix;
                let Picture { mut colour, .. } = Picture::read(&f).unwrap();
                colour.stream.matrix = stream;
                let nclx = Some(Nclx { primaries: 1, transfer: 13, matrix: u16::from(matrix), full_range: true });
                match Picture::new(colour, None, false, &[], nclx, None, &|_, _| true).unwrap().colours {
                    Colours::Matrix(look) => look,
                    _ => panic!("{name}: no matrix"),
                }
            };
            assert_eq!(look(0, 6), look(6, 6), "{name}");
            assert_eq!(look(0, 1), look(1, 6), "{name}");
            assert_eq!(look(0, 0), look(6, 6), "{name}");
            assert_ne!(look(0, 1), look(6, 6), "{name}");
        }
    }

    #[test]
    fn the_layer_the_file_names() {
        let file = fixture("avif_layer0.avif");
        let at = file.windows(4).position(|w| w == b"lsel").unwrap() + 4;
        let shown = |layer: u16| {
            let mut f = file.clone();
            f[at..at + 2].copy_from_slice(&layer.to_be_bytes());
            let p = Picture::read(&f).unwrap();
            assert_eq!(p.colour.size, (90, 66));
            let mut px = vec![0; 90 * 66 * 3];
            decoded(&p, &f, 3, &Unheard, &mut px);
            (p.colour.shown, px)
        };
        let [first, second, third, any] = [0, 1, 2, 0xFFFF].map(shown);
        assert_eq!([first.0, second.0, third.0, any.0], [Some(0), Some(1), Some(2), None]);
        assert!(first.1 != second.1 && second.1 != third.1 && first.1 != third.1);
        assert!(any.1 == third.1, "none named: the best");
    }

    #[test]
    fn the_stream_says_where_the_chroma_lies() {
        // avif_420.avif with each bit of its stream's header turned round:
        // one makes the chroma lie on the left, the next in the corner.
        let file = fixture("avif_420.avif");
        let p = Picture::read(&file).unwrap();
        let same = |s: &Stream, position| *s == Stream { chroma_position: position, ..p.colour.stream };
        assert!(same(&p.colour.stream, 0) && p.siting == Siting::new(1).unwrap());
        let (from, _) = p.colour.data[0][0];
        let mut found = Vec::new();
        for bit in 0..200 {
            let mut f = file.clone();
            f[from + bit / 8] ^= 0x80 >> (bit % 8);
            let Ok(q) = Picture::read(&f) else { continue };
            for (position, loc) in [(1, 0), (2, 2)] {
                if same(&q.colour.stream, position) {
                    assert!(q.siting == Siting::new(loc).unwrap());
                    found.push(position);
                }
            }
        }
        found.sort_unstable();
        assert_eq!(found, [1, 2]);
    }

    #[test]
    fn threads_follow_the_picture() {
        let one = |workers, megasamples: f64, bytes| decoders(workers, 1, (megasamples * 1e6) as u128, bytes);
        assert_eq!(one(28, 0.05, 9_000), (1, 1), "a small picture");
        assert_eq!(one(28, 27.03, 331_000), (1, 9), "photo.avif");
        assert_eq!(one(28, 5.76, 163_000), (1, 7));
        assert_eq!(one(28, 54.06, 3_500_000), (1, 15), "DFV's own export of it");
        assert_eq!(one(28, 54.06, 16_000_000), (1, 28), "and its lossless one");
        assert_eq!(one(2, 27.03, 331_000), (1, 2));
        assert_eq!(one(0, 27.03, 331_000), (1, 1));
        assert_eq!(decoders(28, 6, 27_000_000, 331_000), (6, 1), "tiles, a decoder each");
        assert_eq!(decoders(28, 2, 27_000_000, 331_000), (2, 4));
        assert_eq!(decoders(3, 6, 27_000_000, 331_000), (3, 1));
        assert_eq!([(8, Some(8)), (8, Some(9)), (4, Some(4)), (1, Some(8))].map(|(n, cpus)| of_eight(n, cpus)), [7, 8, 4, 1]);
    }

    #[test]
    fn cropped_then_turned_then_mirrored() {
        let clap = |w: (u32, u32), h: (u32, u32), x: (i32, u32), y: (i32, u32)| Property::Clap { width: w, height: h, horiz_off: x, vert_off: y };
        let shown = |list: &[&Property]| place((200, 100), list);
        let crop = clap((101, 1), (50, 1), (1, 2), (-3, 1));
        let (irot, imir) = (Property::Irot(1), Property::Imir(1));
        let want = Place::whole(200, 100).cropped(50, 22, 101, 50).quarter().mirrored(1);
        // whatever the order they are listed in
        assert_eq!(shown(&[&crop, &irot, &imir]), want);
        assert_eq!(shown(&[&imir, &crop, &irot]), want);
        assert_eq!(want.size, (50, 101));
        // Of two, the first; none that is not on whole pixels, outside, empty or by nothing.
        assert_eq!(shown(&[&crop, &clap((10, 1), (10, 1), (0, 1), (0, 1))]).size, (101, 50));
        for bad in [
            clap((101, 1), (50, 1), (0, 1), (0, 1)),
            clap((201, 2), (50, 1), (0, 1), (0, 1)),
            clap((202, 1), (50, 1), (0, 1), (0, 1)),
            clap((100, 1), (50, 1), (60, 1), (0, 1)),
            clap((0, 1), (50, 1), (0, 1), (0, 1)),
            clap((100, 0), (50, 1), (0, 1), (0, 1)),
            clap((100, 1), (50, 1), (0, 0), (0, 1)),
        ] {
            assert_eq!(shown(&[&bad]), Place::whole(200, 100), "{bad:?}");
        }
    }
}
