//! What a page of a PDF is, one photo or a drawing, and the pixels of either.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use hayro::hayro_interpret::font::{FontQuery, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::CidFamily;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageData, ImageDrawProps, InterpreterSettings, InterpreterWarning, Paint, SoftMask};
use hayro::hayro_syntax::dfv::{self, Ended};
use hayro::hayro_syntax::object::{dict::keys, Array, Dict, Name, Object, Stream};
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::Filter;
use hayro::kurbo::{Affine, BezPath, PathEl, Rect, Shape};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::{PixmapMut, RasterizerSettings, RenderContext, RenderMode, Resources, TargetInit};
use hayro::{render_into, Plain, RenderCache, RenderSettings};

use super::doc::{Doc, Held, Out, Part, Work};
use super::no_memory;
use crate::budget::Budget;
use crate::error::Error;
use crate::messages;
use crate::svg::{fonts, on_page};

/// A page at its own size has so many pixels an inch: its small print can be read.
const PPI: f64 = 150.0;
/// The longest a page is drawn.
const LONGEST: Duration = Duration::from_secs(60);
/// The pixels of a part of a page that is drawn at once.
const PART: usize = 4 << 20;
/// What the parts take: one is drawn, one waits and one is taken.
pub(super) const STRIPS: u64 = 3 * 4 * PART as u64;

/// A page.
pub(super) struct Found {
    /// Its size, upright.
    pub paper: [f64; 2],
    /// How many points (1/72 inch) that is in.
    pub unit: f64,
    pub is: Is,
    /// Words that aren't seen, links, notes or layers: there is more to it than its picture.
    pub more: bool,
}

pub(super) enum Is {
    Drawn {
        /// The pixels an inch it is drawn with at its own size.
        ppi: f64,
    },
    Photo(Photo),
}

/// The one photo that a page is.
pub(super) struct Photo {
    /// As it is in the file.
    pub width: u32,
    pub height: u32,
    /// How it is turned to be as on the page (EXIF's 1 to 8).
    pub turn: u8,
    pub ppi: f64,
    /// The numbers of a pixel; 0: hayro is to say.
    pub bands: u8,
    /// The colours that they are. (What hayro turns into sRGB has none.)
    pub icc: Option<Vec<u8>>,
    /// Large numbers are little light.
    pub inverted: bool,
    pub bits: u8,
    pub grey: bool,
    /// Its bytes are its pixels, once unpacked.
    pub plain: bool,
    pub jpeg: Option<Jpeg>,
}

/// Where a JPEG is.
pub(super) enum Jpeg {
    /// These bytes of the file.
    In(Range<usize>),
    Own(Vec<u8>),
}

/// The part of a page to draw: all of it is `sx` and `sy` pixels a unit big, and this
/// begins at `x` and `y` of those.
#[derive(Clone, Copy, Debug)]
pub(super) struct View {
    pub sx: f64,
    pub sy: f64,
    pub x: f64,
    pub y: f64,
    pub width: u32,
    pub height: u32,
}

/// What page `number` is.
pub(super) fn look(doc: &Arc<Doc>, number: u32, budget: Budget) -> Result<Found, Error> {
    let file = doc.bytes().as_ptr() as usize;
    let file = file..file + doc.bytes().len();
    let mut found = None;
    crate::work::with_stop(|stop| {
        let limits = (LONGEST, budget.ram);
        let look: Work = Box::new(|page, cache, held, out| out.give(Part::Found(look_at(page, cache, held, file)?)));
        doc.work(number, limits, stop, look, &|| (), &mut |part| match part {
            Part::Found(f) => found = Some(f),
            _ => {}
        })
    })?;
    found.ok_or_else(|| Error::internal("the page wasn't looked at"))
}

fn look_at<'a>(page: &Page<'a>, cache: &RenderCache<'a>, held: &Held, file: Range<usize>) -> Result<Found, Error> {
    let (w, h) = page.render_dimensions();
    let paper = [w as f64, h as f64];
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return Err(Error::damaged(messages::NO_PIXELS));
    }
    let unit = page.raw().get::<f64>("UserUnit").filter(|u| *u >= 1.0 && *u <= 75_000.0).unwrap_or(1.0);
    let enough = Rc::new(Cell::new(false));
    let mut look = Look { paper, unit, file, photo: None, best: PPI, before: 0, inked: false, unseen: false, shown: vec![], enough: enough.clone() };
    let settings = settings(&Arc::default());
    let asked = enough.clone();
    held.run(move || asked.get(), || {
        let all = Rect::new(0.0, 0.0, paper[0], paper[1]);
        let mut context = Context::new(page.initial_transform(true).to_kurbo(), all, cache.interpreter_cache(), page.xref(), settings);
        interpret_page(page, &mut context, &mut look);
    })?;
    // (Not whether hayro was stopped: it doesn't ask after the last thing on a page.)
    let is = match look.photo {
        Some(photo) if !enough.get() => Is::Photo(photo),
        _ => Is::Drawn { ppi: look.best },
    };
    let notes = || page.raw().get::<Array<'_>>(keys::ANNOTS).is_some_and(|notes| notes.raw_iter().next().is_some());
    let xref = page.xref();
    let layers = || xref.get::<Dict<'_>>(xref.root_id()).is_some_and(|root| root.contains_key(keys::OCPROPERTIES));
    let more = look.unseen || held.run(|| false, || notes() || layers())? == Some(true);
    Ok(Found { paper, unit, is, more })
}

/// Looks through a page whether it is one photo, and gives up at the first thing
/// that says no: at the first word, then, of most pages.
struct Look {
    paper: [f64; 2],
    unit: f64,
    /// Where the file is in memory.
    file: Range<usize>,
    photo: Option<Photo>,
    /// The pixels an inch that show all there is of a photo that isn't alone.
    best: f64,
    /// Shapes drawn by now, which a photo hides.
    before: u32,
    /// One of them isn't white: it is seen where the photo ends before the page does.
    inked: bool,
    /// Words that aren't drawn.
    unseen: bool,
    /// Whether what is drawn in a group is drawn as it is.
    shown: Vec<bool>,
    /// It is not one photo.
    enough: Rc<Cell<bool>>,
}

impl Look {
    fn no(&self) {
        self.enough.set(true);
    }

    /// How far the edge of a photo may be from that of the page: scanners aren't exact.
    fn near(&self) -> [f64; 2] {
        self.paper.map(|side| (side * 0.005).max(1.0))
    }

    /// Whether `r` is the whole page. `inside`: and not more.
    fn is_all(&self, r: Rect, inside: bool) -> bool {
        self.is_all_but(r, inside, self.near())
    }

    /// The same, but for a strip of `near` points at its edges.
    fn is_all_but(&self, r: Rect, inside: bool, near: [f64; 2]) -> bool {
        /// The smallest page there is (as this program writes them): a smaller picture is
        /// in a corner of it.
        const LEAST: f64 = 3.01;
        [(r.x0, r.x1), (r.y0, r.y1)].iter().zip(self.paper).zip(near).all(|(((from, to), side), near)| {
            let covers = *from <= near && *to >= side - near;
            let more = *from < -near || *to > side + near;
            (covers || side <= LEAST) && !(inside && more)
        })
    }

    fn photo(&mut self, stream: &Stream<'_>, (width, height): (u32, u32), stencil: bool, t: Affine) -> Option<Photo> {
        let [a, b, c, d, _, _] = t.as_coeffs();
        let (w, h) = (width as f64, height as f64);
        // (A quarter of a point along the whole side.)
        let none = |x: f64, side: f64| (x * side).abs() < 0.25;
        let turn = match (none(b, w) && none(c, h), none(a, w) && none(d, h)) {
            (true, false) => match (a > 0.0, d > 0.0) {
                (true, true) => 1,
                (false, true) => 2,
                (false, false) => 3,
                (true, false) => 4,
            },
            (false, true) => match (b > 0.0, c > 0.0) {
                (true, true) => 5,
                (true, false) => 6,
                (false, false) => 7,
                (false, true) => 8,
            },
            _ => return None,
        };
        let r = t.transform_rect_bbox(Rect::new(0.0, 0.0, w, h));
        // (A twentieth of a point: numbers are rounded.)
        if !self.is_all(r, true) || self.inked && !self.is_all_but(r, false, [0.05; 2]) {
            return None;
        }
        let (across, down) = (a.hypot(b), c.hypot(d));
        let ppi = |each: f64| 72.0 / (each * self.unit);
        self.best = ppi(across.min(down)).clamp(PPI, 4.0 * PPI);
        if (across / down - 1.0).abs() > 0.01 {
            return None; // (Its pixels aren't square: a fax.)
        }
        let dict = stream.dict();
        if [keys::SMASK, keys::MASK, keys::SMASK_IN_DATA].iter().any(|key| dict.contains_key(key)) || stencil && self.before > 0 {
            return None;
        }
        // (The four decimals that a PDF has are a whole number that was divided.)
        let ppi = ppi(across);
        let whole = ppi.round();
        let ppi = if (ppi - whole).abs() <= ppi * 1e-4 / (across * w) + 1e-6 { whole } else { ppi };
        let filters = stream.filters();
        let (bands, icc) = if stencil { (0, None) } else { colours(dict).unwrap_or((0, None)) };
        let decode = dict.get::<Array<'_>>(keys::DECODE).map(|a| a.iter::<f32>().collect::<Vec<_>>());
        let ranges = |range: [f32; 2]| decode.as_ref().is_some_and(|d| d.len() >= bands as usize * 2 && d.chunks(2).all(|r| r == range));
        let (usual, inverted) = (decode.is_none() || ranges([0.0, 1.0]), ranges([1.0, 0.0]));
        let of_pictures = [Filter::DctDecode, Filter::JpxDecode, Filter::Jbig2Decode, Filter::CcittFaxDecode];
        let bits = dict.get::<u8>(keys::BITS_PER_COMPONENT).unwrap_or(if stencil { 1 } else { 8 });
        // What the picture says of its size itself, where that isn't what the PDF says: it is
        // drawn, on the place that the PDF gives it.
        let last = filters.last().filter(|f| of_pictures.contains(f)).copied();
        let data = if last.is_some() { stream.before_last_filter()? } else { Cow::Borrowed(&[][..]) };
        let own = match last {
            Some(Filter::DctDecode) => Stream::jpeg_dimensions(&data),
            Some(Filter::JpxDecode) => size_of_jpx(&data),
            Some(Filter::CcittFaxDecode) => Some((columns_of_fax(dict), height)),
            Some(Filter::Jbig2Decode) => size_of_jbig2(&data).map(|(w, h)| (w, if h == u32::MAX { height } else { h })).or(Some((width, height))),
            _ => Some((width, height)),
        };
        if own != Some((width, height)) {
            return None;
        }
        let is_jpeg = last == Some(Filter::DctDecode) && bands > 0 && (usual || inverted && bands == 4) && !says_its_colours(dict);
        Some(Photo {
            width,
            height,
            turn,
            ppi,
            bands,
            inverted,
            bits,
            grey: bands == 1,
            plain: usual && bits == 8 && matches!(bands, 1 | 3) && !filters.iter().any(|f| of_pictures.contains(f)),
            icc,
            jpeg: is_jpeg.then(|| match data {
                Cow::Borrowed(data) if self.file.contains(&(data.as_ptr() as usize)) => {
                    let start = data.as_ptr() as usize - self.file.start;
                    Jpeg::In(start..start + data.len())
                }
                data => Jpeg::Own(owned(data)),
            }),
        })
    }
}

impl<'a> Device<'a> for Look {
    fn draw_path(&mut self, _: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        /// A page of paper under the photo, and its frame.
        const UNDER: u32 = 8;
        if !matches!(draw_mode, DrawMode::Invisible) {
            self.before += 1;
            self.inked |= !matches!(&props.paint, Paint::Color(c) if c.to_rgba().to_rgba8()[..3] == [255; 3]);
            if self.photo.is_some() || self.before > UNDER {
                self.no();
            }
        }
    }

    fn push_clip_path(&mut self, clip: &ClipPath) {
        // One line around four corners: two may have a hole between them.
        let all = clip.path.bounding_box();
        let lines = clip.path.elements().iter().skip(1).filter(|e| !matches!(e, PathEl::ClosePath));
        let one = lines.clone().count() <= 4 && lines.clone().all(|e| matches!(e, PathEl::LineTo(_)));
        if !one || !self.is_all(all, false) || clip.path.area().abs() < all.area() * 0.99 {
            self.no();
        }
    }

    fn push_transparency_group(&mut self, opacity: f32, mask: Option<SoftMask<'a>>, blend: BlendMode, _: bool, _: bool) {
        self.shown.push(opacity >= 1.0 && mask.is_none() && matches!(blend, BlendMode::Normal));
    }

    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, draw_mode: &DrawMode) {
        // (The words that a scanner has read lie under its photo and aren't drawn.)
        match draw_mode {
            DrawMode::Invisible => self.unseen = true,
            _ => self.no(),
        }
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        if self.photo.is_some() || self.shown.contains(&false) {
            return self.no();
        }
        let size = (image.width(), image.height());
        self.photo = match &image {
            Image::Raster(r) if r.is_transferred() => None,
            Image::Raster(r) => self.photo(r.stream(), size, false, props.transform),
            Image::Stencil(s) if matches!(s.paint(), Paint::Pattern(_)) => None,
            Image::Stencil(s) => self.photo(s.stream(), size, true, props.transform),
        };
        if self.photo.is_none() {
            self.no();
        }
    }

    fn pop_clip(&mut self) {}

    fn pop_transparency_group(&mut self) {
        self.shown.pop();
    }
}

/// The numbers that a pixel of a photo has, and the profile that says what they are:
/// grey, RGB or CMYK. None: some other colours.
fn colours(dict: &Dict<'_>) -> Option<(u8, Option<Vec<u8>>)> {
    let device = |name: &Name<'_>| match name.as_ref() {
        b"DeviceGray" | b"G" => Some(1),
        b"DeviceRGB" | b"RGB" => Some(3),
        b"DeviceCMYK" | b"CMYK" => Some(4),
        _ => None,
    };
    match dict.get::<Object<'_>>(keys::COLORSPACE).or_else(|| dict.get(keys::CS))? {
        Object::Name(name) => Some((device(&name)?, None)),
        Object::Array(array) => {
            let mut parts = array.flex_iter();
            let name = parts.next::<Name<'_>>()?;
            if name.as_ref() != b"ICCBased" {
                return device(&name).map(|bands| (bands, None));
            }
            let profile = parts.next::<Stream<'_>>()?;
            let bands = profile.dict().get::<u8>(keys::N)?;
            let of = match bands {
                1 => b"GRAY",
                3 => b"RGB ",
                4 => b"CMYK",
                _ => return None,
            };
            let icc = profile.decoded().ok().filter(|icc| icc.get(16..20) == Some(of)).map(owned);
            Some((bands, icc))
        }
        _ => None,
    }
}

/// `data` for whoever keeps it. (Only while hayro is at work: without the room for it that ends.)
fn owned(data: Cow<'_, [u8]>) -> Vec<u8> {
    if let Cow::Borrowed(data) = data {
        dfv::room(data.len() as u64);
    }
    data.into_owned()
}

/// Whether the PDF says how the colours of a JPEG are to be turned into RGB.
fn says_its_colours(dict: &Dict<'_>) -> bool {
    let of = |parms: Dict<'_>| parms.contains_key("ColorTransform");
    let several = || dict.get::<Array<'_>>(keys::DECODE_PARMS).is_some_and(|a| a.iter::<Dict<'_>>().any(of));
    dict.get::<Dict<'_>>(keys::DECODE_PARMS).map_or_else(several, of)
}

/// The size that a JPEG 2000 says it has.
fn size_of_jpx(data: &[u8]) -> Option<(u32, u32)> {
    let at = data.windows(4).position(|w| w == b"\xFF\x4F\xFF\x51")?;
    let number = |i: usize| data.get(at + 8 + i * 4..)?.first_chunk().map(|b| u32::from_be_bytes(*b));
    Some((number(0)?.checked_sub(number(2)?)?, number(1)?.checked_sub(number(3)?)?))
}

/// The size that a JBIG2 page says it has, if it says so first. (`u32::MAX` high: it doesn't know.)
fn size_of_jbig2(data: &[u8]) -> Option<(u32, u32)> {
    const PAGE: u8 = 48;
    let kind = *data.get(4)?;
    // (Its number, kind and what it refers to: nothing; its page in one byte or in four; its length.)
    let at = 4 + 1 + 1 + if kind & 0x40 == 0 { 1 } else { 4 } + 4;
    let number = |at: usize| data.get(at..)?.first_chunk().map(|b| u32::from_be_bytes(*b));
    (kind & 0x3F == PAGE).then_some(())?;
    Some((number(at)?, number(at + 4)?))
}

/// The dots in a row of a fax.
fn columns_of_fax(dict: &Dict<'_>) -> u32 {
    let parms = || dict.get::<Dict<'_>>(keys::DECODE_PARMS).or_else(|| dict.get::<Dict<'_>>(keys::DP));
    let several = || dict.get::<Array<'_>>(keys::DECODE_PARMS).or_else(|| dict.get(keys::DP))?.iter::<Object<'_>>().last()?.into_dict();
    parms().or_else(several).and_then(|parms| parms.get::<u32>(keys::COLUMNS)).unwrap_or(1728)
}

/// The pixels of the photo that page `number` is, `size` big: those of the rows there
/// are, and how many numbers each has, 1 or 3.
pub(super) fn pixels(doc: &Arc<Doc>, number: u32, size: (u32, u32), plain: bool, ram: u64, stop: &AtomicI32) -> Result<(Vec<u8>, usize), Error> {
    let mut found = None;
    let limits = (LONGEST, ram);
    let read: Work = Box::new(move |page, cache, held, out| {
        let (samples, bands) = pixels_of(page, cache, held, size.0, plain)?;
        out.give(Part::Samples(samples, bands))
    });
    doc.work(number, limits, stop, read, &|| (), &mut |part| match part {
        Part::Samples(samples, bands) => found = Some((samples, bands)),
        _ => {}
    })?;
    let (mut samples, bands): (Vec<u8>, usize) = found.ok_or_else(|| Error::internal("no pixels were given"))?;
    let row = size.0 as usize * bands;
    samples.truncate((samples.len() / row).min(size.1 as usize) * row);
    Ok((samples, bands))
}

fn pixels_of<'a>(page: &Page<'a>, cache: &RenderCache<'a>, held: &Held, wide: u32, plain: bool) -> Result<(Vec<u8>, usize), Error> {
    let enough = Rc::new(Cell::new(false));
    let mut take = Take { plain, found: None, enough: enough.clone() };
    let settings = settings(&Arc::default());
    held.run(move || enough.get(), || {
        let mut context = Context::new(Affine::IDENTITY, Rect::new(0.0, 0.0, 1.0, 1.0), cache.interpreter_cache(), page.xref(), settings);
        interpret_page(page, &mut context, &mut take);
    })?;
    let (width, samples, bands) = take.found.ok_or_else(|| Error::damaged(messages::INCOMPLETE))?;
    if width != wide {
        return Err(Error::damaged(messages::INCOMPLETE));
    }
    Ok((samples, bands))
}

/// Takes the pixels of the first picture on a page.
struct Take {
    plain: bool,
    /// The pixels in a row, all their numbers, and how many each has.
    found: Option<(u32, Vec<u8>, usize)>,
    enough: Rc<Cell<bool>>,
}

impl<'a> Device<'a> for Take {
    fn draw_image(&mut self, image: Image<'a, '_>, _: ImageDrawProps<'a>) {
        if self.enough.get() {
            return;
        }
        let width = image.width();
        match image {
            Image::Raster(r) if self.plain => {
                let bands = colours(r.stream().dict()).map_or(3, |(bands, _)| bands as usize);
                self.found = r.stream().decoded().ok().map(|data| (width, owned(data), bands));
            }
            Image::Raster(r) => {
                let found = |data: ImageData, _: Option<_>| {
                    self.found = Some(match data {
                        ImageData::Rgb(rgb) => (rgb.width, rgb.data, 3),
                        ImageData::Luma(grey) => (grey.width, grey.data, 1),
                    })
                };
                match colours(r.stream().dict()) {
                    // (`Photo::icc` says what they are.)
                    Some((bands @ (1 | 3), Some(_))) => r.as_samples(bands == 1).with_rgba(found, None),
                    _ => r.with_rgba(found, None),
                }
            }
            Image::Stencil(s) => s.with_stencil(
                |mut there, paint| {
                    let [r, g, b, _] = match paint {
                        Paint::Color(c) => c.to_rgba().to_rgba8(),
                        Paint::Pattern(_) => return, // (`Look` takes none.)
                    };
                    let on = |colour: u8, there: u8| 255 - ((255 - colour as u32) * there as u32 / 255) as u8;
                    if r == g && g == b {
                        there.data.iter_mut().for_each(|v| *v = on(r, *v));
                        self.found = Some((there.width, there.data, 1));
                    } else {
                        dfv::room(there.data.len() as u64 * 3);
                        let mut rgb = Vec::with_capacity(there.data.len() * 3);
                        rgb.extend(there.data.iter().flat_map(|v| [on(r, *v), on(g, *v), on(b, *v)]));
                        self.found = Some((there.width, rgb, 3));
                    }
                },
                None,
            ),
        }
        // (Last: with this said hayro ends whatever it does.)
        self.enough.set(true);
    }

    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode, _: bool, _: bool) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// What was missing when a page was drawn.
#[derive(Default)]
struct Missing {
    /// A picture that can't be read.
    picture: AtomicBool,
    /// The font for some of its letters.
    font: AtomicBool,
}

fn settings(missing: &Arc<Missing>) -> InterpreterSettings {
    let (told, in_font) = (missing.clone(), missing.clone());
    InterpreterSettings {
        font_resolver: Arc::new(move |query| match query {
            FontQuery::Standard(font) => Some(font.get_font_data()),
            FontQuery::Named(q, letter) => {
                let bold = q.is_bold || q.font_weight >= 600;
                let mut names = [&q.post_script_name, &q.font_name].into_iter().flatten();
                let Some(letter) = letter else { return names.find_map(|name| fonts::by_name(name, bold, q.is_italic)) };
                let says = |word: &str| names.clone().any(|name| name.to_ascii_lowercase().contains(word));
                let family = match (q.is_fixed_pitch || says("courier") || says("mono"), q.is_serif || says("times")) {
                    (true, _) => "couriernew",
                    (_, true) => "timesnewroman",
                    _ => "arial",
                };
                fonts::with_letter(&[family], *letter, bold, q.is_italic)
            }
            FontQuery::Fallback(q) => {
                let family = q.character_collection.as_ref().map(|c| &c.family);
                let (names, letter): (&[&str], char) = match family {
                    Some(CidFamily::AdobeJapan1) => (&["yugothic", "msgothic", "hiragino", "notosansjp", "notosanscjkjp"], '\u{3042}'),
                    Some(CidFamily::AdobeGB1) => (&["microsoftyahei", "simsun", "pingfang", "notosanssc", "notosanscjksc"], '\u{4EEC}'),
                    Some(CidFamily::AdobeCNS1) => (&["microsoftjhenghei", "pingfang", "notosanstc", "notosanscjktc"], '\u{5011}'),
                    Some(CidFamily::AdobeKorea1) => (&["malgungothic", "applesdgothicneo", "notosanskr", "notosanscjkkr"], '\u{D55C}'),
                    _ => return Some(q.pick_standard_font().get_font_data()),
                };
                // (hayro's own fonts have no such letters.)
                let found = fonts::with_letter(names, letter, q.is_bold || q.font_weight >= 600, false);
                if found.is_none() {
                    in_font.font.store(true, Ordering::Relaxed);
                }
                found
            }
        }),
        warning_sink: Arc::new(move |warning| {
            match warning {
                InterpreterWarning::ImageDecodeFailure => told.picture.store(true, Ordering::Relaxed),
                InterpreterWarning::MissingLetter => told.font.store(true, Ordering::Relaxed),
                _ => {}
            }
        }),
        ..InterpreterSettings::default()
    }
}

/// The most rows for which there is memory (tests.rs).
#[cfg(test)]
pub(super) static MOST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);

/// Draws `view` of page `number` into `rgb`, telling `done` how many rows are. Gives the
/// warning to show, if any.
pub(super) fn draw(doc: &Arc<Doc>, number: u32, view: View, ram: u64, rgb: &mut [u8], stop: &AtomicI32, done: &dyn Fn(u32)) -> Result<Option<String>, Error> {
    /// Rows, and pixels, between two looks whether to stop.
    const ROWS: usize = 64;
    let missing = Arc::new(Missing::default());
    // (Room for a part, used again for the next.)
    let spare = Arc::new(Mutex::new(Vec::new()));
    let (by, back) = (missing.clone(), spare.clone());
    let row = view.width as usize * 3;
    let stopped = || stop.load(Ordering::Relaxed) != 0;
    let page = RefCell::new(rgb);
    // The paper, while the page is read: most has nothing on it.
    let paper = || {
        let rgb = &mut *page.borrow_mut();
        rgb.chunks_mut(ROWS * row).take_while(|_| !stopped()).for_each(|rows| rows.fill(255));
    };
    let mut on_it = None;
    // (Rows until this one are done.)
    let mut y = 0;
    let mut take = |part| {
        let rgb = &mut *page.borrow_mut();
        let to = match part {
            Part::Plain(top, to, plain) => {
                on_it = Some((top, plain));
                to
            }
            Part::Rows([left, top, wide], rgba, to) => {
                let rows = rgb[top as usize * row..].chunks_exact_mut(row);
                for (rgba, rgb) in rgba.chunks_exact(wide as usize * 4).zip(rows) {
                    on_page(rgba, &mut rgb[left as usize * 3..][..wide as usize * 3]);
                }
                back.lock().unwrap_or_else(PoisonError::into_inner).push(rgba);
                to
            }
            _ => return,
        };
        let Some((top, plain)) = &on_it else { return };
        let rows = &mut rgb[y as usize * row..to as usize * row];
        for (i, rows) in rows.chunks_mut(ROWS * row).enumerate().take_while(|_| !stopped()) {
            plain.draw((y - top) as usize + i * ROWS, rows);
        }
        y = to;
        done(to);
    };
    let draw: Work = Box::new(move |page, cache, held, out| {
        let strips = Strips { page, cache, held, view, settings: settings(&by), spare: &spare, out };
        strips.draw((0, view.height), 0, view.height)
    });
    doc.work(number, (LONGEST, ram), stop, draw, &paper, &mut take)?;
    if missing.picture.load(Ordering::Relaxed) {
        return Ok(Some(messages::DAMAGED_PART.to_string()));
    }
    Ok(missing.font.load(Ordering::Relaxed).then(|| messages::PDF_NO_FONT.to_string()))
}

struct Strips<'p, 'a> {
    page: &'p Page<'a>,
    cache: &'p RenderCache<'a>,
    held: &'p Held,
    view: View,
    settings: InterpreterSettings,
    spare: &'p Mutex<Vec<Vec<u8>>>,
    out: &'p Out,
}

impl Strips<'_, '_> {
    /// Rows `y0..y1` of the view, in a scene that is made for the rows `of`.
    ///
    /// A shape that is put down in coordinates which begin at another row comes out a little
    /// otherwise: its numbers are rounded there. So what doesn't fit into the memory there is now is
    /// put down for half of the rows, in the scene of all of them, and is the same as with enough
    /// (P6-L11). Only a page with one path of too many edges for any (`path_in_bounds`) has scenes of
    /// their own for its halves, and that is found out in the same way however much memory there is.
    fn draw(&self, of: (u32, u32), y0: u32, y1: u32) -> Result<(), Error> {
        /// Not in halves any more.
        const FEW: u32 = 256;
        let middle = |y0: u32, y1: u32| y0 + ((y1 - y0) / 2).next_multiple_of(64);
        match self.scene(of, y0, y1)? {
            Err(Ended::NoRoom | Ended::Full) if y1 - y0 > FEW => {
                let middle = middle(y0, y1);
                self.draw(of, y0, middle)?;
                self.draw(of, middle, y1)
            }
            Err(Ended::TooMuch) if of.1 - of.0 > FEW => {
                let middle = middle(of.0, of.1);
                // (All of the rows may lie in one of them.)
                for of in [(of.0, middle), (middle, of.1)] {
                    let (y0, y1) = (y0.max(of.0), y1.min(of.1));
                    if y0 < y1 {
                        self.draw(of, y0, y1)?;
                    }
                }
                Ok(())
            }
            Err(ended) => Err(self.held.in_words(ended)),
            Ok((scene, plain)) => {
                let plain = Arc::new(plain);
                let first = plain.below(y0 - of.0, 1, y1 - of.0);
                self.out.give(Part::Plain(of.0, first.map_or(y1, |[_, top, ..]| of.0 + top), plain.clone()))?;
                self.rows(&scene, &plain, of.0, y0, y1)
            }
        }
    }

    /// All that is drawn into these rows, put down.
    fn scene(&self, of: (u32, u32), y0: u32, y1: u32) -> Result<Result<(RenderContext, Plain), Ended>, Error> {
        let View { sx, sy, x, y, width, .. } = self.view;
        #[cfg(test)]
        if y1 - y0 > MOST.load(Ordering::Relaxed) {
            return Ok(Err(Ended::NoRoom));
        }
        let side = |n: u32| u16::try_from(n).map_err(|_| Error::internal("a page of more pixels than are drawn"));
        let mut scene = RenderContext::new(side(width)?, side(of.1 - of.0)?);
        let rows = side(y0 - of.0)?..side(y1 - of.0)?;
        let rows = ((y0, y1) != of).then_some(rows);
        let to_view = Affine::translate((-x, -y - of.0 as f64)) * Affine::scale_non_uniform(sx, sy) * self.page.initial_transform(true).to_kurbo();
        let plain = Plain::new(scene.width(), scene.height());
        let plain = self.held.held(|| false, || {
            let plain = render_into(self.page, self.cache, &self.settings, &RenderSettings::default(), &mut scene, to_view, Some(plain), rows);
            scene.flush();
            plain
        });
        let plain = match plain {
            Ok(plain) => plain.ok_or_else(|| Error::internal("nothing was given back"))?,
            Err(ended) => return Ok(Err(ended)),
        };
        Ok(Ok((scene, plain)))
    }

    /// What vello has to draw of them; the scene begins at row `of`.
    fn rows(&self, scene: &RenderContext, plain: &Plain, of: u32, y0: u32, y1: u32) -> Result<(), Error> {
        /// The pixels drawn at once at first: they stay in the processor's cache.
        const FEW: u32 = 1 << 18;
        /// Rows that take longer than from here on aren't all pixels: each time all shapes
        /// are sorted into their rows. More rows at once then, so that it is less often.
        const SLOW: Duration = Duration::from_millis(2);
        const SOON: Duration = Duration::from_millis(8);
        /// But nothing stops them half-way: no more than take this long.
        const LATE: Duration = Duration::from_millis(24);
        const LEAST: u32 = 32;
        let mut each = f64::MAX;
        let width = self.view.width;
        let most = (PART as u32 / width).next_multiple_of(LEAST);
        let mut rows = (FEW / width).next_multiple_of(LEAST);
        let mut resources = Resources::default();
        let end = y1 - of;
        let mut next = plain.below(y0 - of, rows, end);
        while let Some([left, top, right, bottom]) = next {
            let (wide, high) = (right - left, bottom - top);
            let mut rgba = self.spare.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or_default();
            let bytes = wide as usize * high as usize * 4;
            rgba.truncate(bytes);
            rgba.try_reserve_exact(bytes - rgba.len()).map_err(|_| no_memory())?;
            rgba.resize(bytes, 0);
            let from = Instant::now();
            let part = PixmapMut::new(wide as u16, high as u16, &mut rgba).ok_or_else(|| Error::internal("a part of another size"))?;
            let how = RasterizerSettings {
                render_mode: RenderMode::OptimizeSpeed,
                target_init: TargetInit::Clear(WHITE),
                offset: (-(left as i32), -(top as i32)),
                ..RasterizerSettings::default()
            };
            self.held.run(|| false, || scene.render_with(part, &mut resources, how))?;
            let took = from.elapsed();
            let before = std::mem::replace(&mut each, took.as_secs_f64() / high as f64);
            if (SLOW..SOON).contains(&took) || each > before * 1.4 {
                rows = (rows * 2).min(most);
            } else if took > LATE {
                rows = (rows / 2).next_multiple_of(LEAST).max(LEAST);
            }
            next = plain.below(bottom, rows, end);
            let to = next.map_or(y1, |[_, top, ..]| of + top);
            self.out.give(Part::Rows([left, of + top, wide], rgba, to))?;
        }
        Ok(())
    }
}
