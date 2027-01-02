//! What is asked of the server and of the C library, as the query of an address:
//! "width=256&height=256&fit=cover" (ENGINE_DESIGN 3.3). One parser for both, and for
//! the line that the server gives its worker.

use std::path::Path;

use dfv_engine::export::extra::{ready, MORE};
use dfv_engine::export::formats::{self, SaveFormat};
use dfv_engine::export::{keeps, Request};
use dfv_engine::fit::{Mode, Want};
use dfv_engine::kinds::KINDS;
use dfv_engine::meta::Remove;
use dfv_engine::PPI_MAX;

use crate::ask::{Colour, Convert, Subsampling, Testing};
use crate::convert::request;
use crate::service::{Code, Fault};

/// What the picture is for: which options there are, and what those left out mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Info,
    Thumbnail,
    Convert,
}

/// What it is saved as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// PNG if there is transparency in it, else JPEG.
    Auto,
    /// The one it came in, or JPEG if that can't be written: what Imaginary means when it
    /// is told none. (No option of 3.3.)
    Same,
    /// A key of `formats::save`.
    Key(&'static str),
}

/// The options, read.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    pub route: Route,
    /// `width`, `height`, `fit` and `enlarge`; None: the size it has.
    pub want: Option<Want>,
    pub format: Format,
    /// Of `Route::Thumbnail`, and with `own_quality`, passed over where the format has none.
    pub quality: Option<u8>,
    /// `quality` is the encoder's own number, as Imaginary means it. (No option of 3.3.)
    pub own_quality: bool,
    /// Counted from 0.
    pub page: Option<u32>,
    /// `raw=preview`.
    pub raw_preview: bool,
    /// Of `name`, in small letters and without its dot. (Nothing else of it is kept, and
    /// only one that a kind of picture has.)
    pub ext: Option<String>,
    /// Left, top, width and height in pixels of the upright picture.
    pub crop: Option<[f64; 4]>,
    /// Degrees clockwise. Only with `crop`.
    pub angle: f64,
    pub lossless: bool,
    pub subsampling: Option<Subsampling>,
    /// `depth=8`.
    pub eight_bits: bool,
    pub colour: Colour,
    pub ppi: Option<f64>,
    /// `metadata`.
    pub remove: Remove,
}

/// The longest side that can be asked for.
const MOST_SIDE: u32 = 32_768;

/// The options there are, and whether a thumbnail has them and a conversion. Neither: only
/// `to_line` says them. (`Route::Info` has `name` alone.)
const OPTIONS: [(&str, bool, bool); 18] = [
    ("name", true, true),
    ("width", true, true),
    ("height", true, true),
    ("fit", true, true),
    ("format", true, true),
    ("quality", true, true),
    ("page", true, true),
    ("enlarge", false, true),
    ("raw", false, true),
    ("crop", false, true),
    ("angle", false, true),
    ("lossless", false, true),
    ("subsampling", false, true),
    ("depth", false, true),
    ("colour", false, true),
    ("ppi", false, true),
    ("metadata", false, true),
    ("own_quality", false, false),
];

/// What a thumbnail is saved as.
const SMALL: [&str; 4] = ["jpeg", "png", "webp", "avif"];

fn bad(said: impl Into<String>) -> Fault {
    Fault::new(Code::BadRequest, said)
}

/// The options of `query`, whose values are percent-encoded. One that `route` doesn't
/// have, or that is there twice, is refused.
pub fn parse(route: Route, query: &str) -> Result<Ask, Fault> {
    let Given { ask, angle } = read(route, query, false)?;
    let side = |side: fn(Want) -> Option<u32>| ask.want.and_then(side).is_some();
    let (width, height) = (side(|w| w.width), side(|w| w.height));
    match ask.want {
        _ if route == Route::Thumbnail && !(width || height) => return Err(bad("A width or a height is needed.")),
        Some(Want { mode: Mode::Cover, .. }) if !(width && height) => return Err(bad("fit=cover needs a width and a height.")),
        Some(Want { mode: Mode::Stretch, .. }) if !(width && height) => return Err(bad("fit=stretch needs a width and a height.")),
        Some(Want { enlarge: true, .. }) if !(width || height) => return Err(bad("enlarge needs a width or a height.")),
        _ => {}
    }
    if angle && ask.crop.is_none() {
        return Err(bad("angle needs a crop."));
    }
    if route != Route::Convert {
        return Ok(ask);
    }
    let Format::Key(key) = ask.format else { return Err(bad("A format is needed: what the picture is to be saved as.")) };
    let format = formats::save(key).filter(|f| ready(f.key)).ok_or_else(|| cant_save(key))?;
    if ask.subsampling.is_some() && key != "jpeg" {
        return Err(bad("subsampling is for JPEG only."));
    }
    match ask.request(format).no_such_thing() {
        Some(said) => Err(bad(said + ".")),
        None => Ok(ask),
    }
}

/// The refusal of a format there is, but not in this program or on this system.
pub(crate) fn cant_save(key: &str) -> Fault {
    let name = formats::SAVE.iter().chain(&MORE).find(|f| f.key == key).map_or(key, |f| f.name());
    Fault::new(Code::NotAvailable, format!("Pictures can't be saved as {name} here."))
}

/// What `read` found.
struct Given {
    ask: Ask,
    /// There was an angle, be it 0.
    angle: bool,
}

/// The options of `query`, each by itself. `line`: `Ask::to_line` made it, and any may
/// be there.
fn read(route: Route, query: &str, line: bool) -> Result<Given, Fault> {
    let (mut ask, mut angle) = (Ask::new(route), false);
    let mut want = Want { width: None, height: None, mode: Mode::Inside, enlarge: false };
    let mut sized = false;
    let mut seen: Vec<&str> = Vec::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let (key, value) = (decoded(key)?, decoded(value)?);
        let here = |small: bool, convert: bool| match route {
            _ if line => true,
            Route::Info => key == "name",
            Route::Thumbnail => small,
            Route::Convert => convert,
        };
        let Some(&(key, ..)) = OPTIONS.iter().find(|(name, small, convert)| *name == key && here(*small, *convert)) else {
            return Err(bad(format!("There is no option {} here.", shown(&key))));
        };
        if seen.contains(&key) {
            return Err(bad(format!("{key} is there twice.")));
        }
        seen.push(key);
        let v = value.as_str();
        let wrong = |must: &str| bad(format!("{key} must be {must}, not {}.", shown(v)));
        let yes = || match v {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(wrong("true or false")),
        };
        sized |= matches!(key, "width" | "height" | "fit" | "enlarge");
        match key {
            "name" => ask.ext = ext_of(v),
            "width" | "height" => {
                let side = whole(v).filter(|n| (1..=MOST_SIDE).contains(n)).ok_or_else(|| wrong("a whole number from 1 to 32768"))?;
                *(if key == "width" { &mut want.width } else { &mut want.height }) = Some(side);
            }
            "fit" => {
                want.mode = match v {
                    "inside" => Mode::Inside,
                    "cover" => Mode::Cover,
                    "fill" if line => Mode::Fill,
                    "stretch" if line || route == Route::Convert => Mode::Stretch,
                    _ if route == Route::Convert => return Err(wrong("inside, cover or stretch")),
                    _ => return Err(wrong("inside or cover")),
                }
            }
            "enlarge" => want.enlarge = yes()?,
            "format" => ask.format = format_of(route, v, line)?,
            "quality" => {
                let q = whole(v).filter(|q| (1..=100).contains(q)).ok_or_else(|| wrong("a whole number from 1 to 100"))?;
                ask.quality = Some(q as u8);
            }
            "own_quality" => ask.own_quality = yes()?,
            "page" => ask.page = Some(whole(v).and_then(|n| n.checked_sub(1)).ok_or_else(|| wrong("a whole number from 1 on"))?),
            "raw" => {
                ask.raw_preview = match v {
                    "sensor" => false,
                    "preview" => true,
                    _ => return Err(wrong("sensor or preview")),
                }
            }
            "crop" => ask.crop = Some(four(v).ok_or_else(|| wrong("left,top,width,height in pixels, with a width and a height over 0"))?),
            "angle" => (ask.angle, angle) = (number(v).ok_or_else(|| wrong("a number of degrees"))?, true),
            "lossless" => ask.lossless = yes()?,
            "subsampling" => {
                ask.subsampling = Some(match v {
                    "444" => Subsampling::S444,
                    "422" => Subsampling::S422,
                    "420" => Subsampling::S420,
                    _ => return Err(wrong("444, 422 or 420")),
                })
            }
            "depth" if v == "8" => ask.eight_bits = true,
            "depth" => return Err(wrong("8")),
            "colour" => {
                ask.colour = match v {
                    "auto" => Colour::Auto,
                    "srgb" => Colour::Srgb,
                    _ => return Err(wrong("auto or srgb")),
                }
            }
            "ppi" => ask.ppi = Some(number(v).filter(|p| (1.0..=PPI_MAX).contains(p)).ok_or_else(|| wrong("a number from 1 to 25400000"))?),
            "metadata" => {
                ask.remove = match v {
                    "keep" => Remove { location: false, all: false },
                    "no-location" => Remove { location: true, all: false },
                    "none" => Remove { location: false, all: true },
                    _ => return Err(wrong("keep, no-location or none")),
                }
            }
            _ => unreachable!("one of OPTIONS"),
        }
    }
    ask.want = sized.then_some(want);
    Ok(Given { ask, angle })
}

/// A value as it is told of: cut short, and with nothing in it that can't be seen.
fn shown(v: &str) -> String {
    let short: String = v.chars().take(40).map(|c| if c.is_control() { '?' } else { c }).collect();
    format!("'{short}{}'", if v.chars().nth(40).is_some() { "..." } else { "" })
}

/// Percent-encoded text. (A blank may be a plus, as forms have it.)
fn decoded(v: &str) -> Result<String, Fault> {
    let wrong = || bad(format!("{} isn't percent-encoded text.", shown(v)));
    let mut out = Vec::with_capacity(v.len());
    let mut bytes = v.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let mut digit = || bytes.next().and_then(|d| char::from(d).to_digit(16)).ok_or_else(wrong);
                (digit()? * 16 + digit()?) as u8
            }
            b => b,
        });
    }
    String::from_utf8(out).map_err(|_| wrong())
}

/// A whole number, of digits alone.
fn whole(v: &str) -> Option<u32> {
    v.parse().ok().filter(|_| v.bytes().all(|b| b.is_ascii_digit()))
}

fn number(v: &str) -> Option<f64> {
    v.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// Left, top, width and height.
fn four(v: &str) -> Option<[f64; 4]> {
    let all: Vec<f64> = v.split(',').map(number).collect::<Option<_>>()?;
    let [x, y, w, h] = all[..] else { return None };
    // (Its far corner is a number, too.)
    (w > 0.0 && h > 0.0 && (x + w).is_finite() && (y + h).is_finite()).then_some([x, y, w, h])
}

/// The ending of a file's name, if it is one that pictures have: nothing else of what a
/// stranger calls a file becomes part of the name of one.
pub fn ext_of(name: &str) -> Option<String> {
    let ext = format!(".{}", name.rsplit_once('.')?.1.to_lowercase());
    KINDS.iter().flat_map(|k| k.exts).find(|e| **e == ext).map(|e| e[1..].to_string())
}

fn format_of(route: Route, v: &str, line: bool) -> Result<Format, Fault> {
    match v {
        "same" if line => return Ok(Format::Same),
        "auto" if line || route == Route::Thumbnail => return Ok(Format::Auto),
        _ if route == Route::Thumbnail && !line && !SMALL.contains(&v) => {
            return Err(bad(format!("format must be auto, jpeg, png, webp or avif, not {}.", shown(v))));
        }
        _ => {}
    }
    // (Raw pixels are for later: ENGINE_DESIGN 14.)
    let known = formats::SAVE.iter().chain(&MORE).find(|f| f.key == v && (line || f.key != "pam"));
    known.map(|f| Format::Key(f.key)).ok_or_else(|| bad(format!("There is no format {}. The list of formats has their names.", shown(v))))
}

impl Ask {
    /// What `route` does when nothing is asked of it. (`parse` wants a size for a thumbnail
    /// and a format for a conversion.)
    pub fn new(route: Route) -> Ask {
        let small = route == Route::Thumbnail;
        Ask {
            route,
            want: None,
            format: if small { Format::Auto } else { Format::Same },
            quality: small.then_some(80),
            own_quality: false,
            page: small.then_some(0),
            raw_preview: false,
            ext: None,
            crop: None,
            angle: 0.0,
            lossless: false,
            subsampling: small.then_some(Subsampling::S420),
            eight_bits: small,
            colour: if small { Colour::Srgb } else { Colour::Auto },
            ppi: None,
            remove: Remove { location: false, all: small },
        }
    }

    /// What goes to a worker, on one line: all of it, also the route and what `parse`
    /// takes from nobody (`Format::Same`, `own_quality`).
    pub fn to_line(&self) -> String {
        let route = match self.route {
            Route::Info => "info",
            Route::Thumbnail => "thumbnail",
            Route::Convert => "convert",
        };
        let format = match self.format {
            Format::Auto => "auto",
            Format::Same => "same",
            Format::Key(key) => key,
        };
        let mut line = format!("{route}?format={format}");
        let mut put = |key: &str, value: Option<&dyn std::fmt::Display>| {
            if let Some(value) = value {
                line += &format!("&{key}={value}");
            }
        };
        if let Some(Want { width, height, mode, enlarge }) = &self.want {
            put("width", width.as_ref().map(|n| n as _));
            put("height", height.as_ref().map(|n| n as _));
            let mode = match mode {
                Mode::Inside => "inside",
                Mode::Cover => "cover",
                Mode::Fill => "fill",
                Mode::Stretch => "stretch",
            };
            put("fit", Some(&mode));
            put("enlarge", Some(enlarge));
        }
        put("quality", self.quality.as_ref().map(|q| q as _));
        put("own_quality", Some(&self.own_quality));
        if let Some(page) = self.page {
            put("page", Some(&(u64::from(page) + 1)));
        }
        put("raw", Some(if self.raw_preview { &"preview" } else { &"sensor" }));
        if let Some(ext) = &self.ext {
            put("name", Some(&format!("x.{ext}")));
        }
        // (Rust writes a number so that the same one is read again.)
        if let Some([x, y, w, h]) = self.crop {
            put("crop", Some(&format!("{x},{y},{w},{h}")));
        }
        put("angle", Some(&self.angle));
        put("lossless", Some(&self.lossless));
        if let Some(s) = self.subsampling {
            let s = match s {
                Subsampling::S444 => "444",
                Subsampling::S422 => "422",
                Subsampling::S420 => "420",
            };
            put("subsampling", Some(&s));
        }
        put("depth", if self.eight_bits { Some(&8) } else { None });
        put("colour", Some(if self.colour == Colour::Srgb { &"srgb" } else { &"auto" }));
        put("ppi", self.ppi.as_ref().map(|p| p as _));
        let keep = match self.remove {
            Remove { all: true, .. } => "none",
            Remove { location: true, .. } => "no-location",
            _ => "keep",
        };
        put("metadata", Some(&keep));
        line
    }

    /// What `to_line` made.
    pub fn from_line(line: &str) -> Result<Ask, Fault> {
        let (route, query) = line.split_once('?').unwrap_or((line, ""));
        let route = match route {
            "info" => Route::Info,
            "thumbnail" => Route::Thumbnail,
            "convert" => Route::Convert,
            _ => return Err(bad("This is no line of ours.")),
        };
        let mut ask = read(route, query, true)?.ask;
        // (What isn't there was nothing, and not what `new` has.)
        let there = |key: &str| query.split('&').any(|pair| pair.split('=').next() == Some(key));
        ask.quality = ask.quality.filter(|_| there("quality"));
        ask.page = ask.page.filter(|_| there("page"));
        ask.subsampling = ask.subsampling.filter(|_| there("subsampling"));
        ask.eight_bits = there("depth");
        Ok(ask)
    }

    /// Whether what the format hasn't is passed over and not refused: nobody chose the
    /// two for each other.
    fn lenient(&self) -> bool {
        self.route == Route::Thumbnail || self.own_quality || !matches!(self.format, Format::Key(_))
    }

    /// This as the engine is asked for it: `input`, saved in `format`. (The output, and
    /// what it is given of the machine, are left to the caller.)
    pub(crate) fn convert(&self, input: &Path, format: &'static SaveFormat) -> Convert {
        let all = !self.lenient();
        Convert {
            input: input.into(),
            output: Default::default(),
            format: format.key,
            quality: self.quality.filter(|_| all || format.quality != 0).map(u32::from),
            own_quality: self.own_quality,
            lossless: self.lossless && (all || format.lossless),
            subsampling: self.subsampling.filter(|_| all || format.key == "jpeg").unwrap_or(Subsampling::S444),
            size: None,
            fit: self.want,
            box_: self.crop.map(|[x, y, w, h]| [x + w / 2.0, y + h / 2.0, w, h]),
            angle: if self.crop.is_some() { self.angle } else { 0.0 },
            ppi: self.ppi.filter(|_| all || keeps(format.key).is_some_and(|k| k.ppi)),
            linear: false,
            colour: self.colour,
            tag: self.route != Route::Thumbnail,
            eight_bits: self.eight_bits,
            page: self.page,
            raw_preview: self.raw_preview,
            remove: self.remove,
            limits: None,
            trace: false,
            testing: Testing::default(),
        }
    }

    fn request(&self, format: &'static SaveFormat) -> Request {
        request(&self.convert(Path::new(""), format), format, 1, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(route: Route, query: &str) -> String {
        match parse(route, query) {
            Ok(ask) => panic!("{route:?} {query} is taken: {ask:?}"),
            Err(fault) => {
                assert_eq!(fault.code, Code::BadRequest, "{query}: {}", fault.message);
                fault.message
            }
        }
    }

    const WANT: Want = Want { width: Some(256), height: None, mode: Mode::Inside, enlarge: false };

    #[test]
    fn what_is_meant_when_nothing_is_said() {
        let small = parse(Route::Thumbnail, "width=256").unwrap();
        let want = Ask {
            route: Route::Thumbnail,
            want: Some(WANT),
            format: Format::Auto,
            quality: Some(80),
            own_quality: false,
            page: Some(0),
            raw_preview: false,
            ext: None,
            crop: None,
            angle: 0.0,
            lossless: false,
            subsampling: Some(Subsampling::S420),
            eight_bits: true,
            colour: Colour::Srgb,
            ppi: None,
            remove: Remove { location: false, all: true },
        };
        assert_eq!(small, want);
        let whole = parse(Route::Convert, "format=png").unwrap();
        let plain = Ask {
            route: Route::Convert,
            want: None,
            format: Format::Key("png"),
            quality: None,
            page: None,
            subsampling: None,
            eight_bits: false,
            colour: Colour::Auto,
            remove: Remove { location: false, all: false },
            ..want
        };
        assert_eq!(whole, plain);
        assert_eq!(parse(Route::Info, "").unwrap(), Ask::new(Route::Info));
    }

    /// Each option of the design's table: what is read, and what is refused.
    #[test]
    fn every_option() {
        type Is = fn(&Ask) -> bool;
        let good: &[(Route, &str, Is)] = &[
            (Route::Thumbnail, "width=1", |a| a.want.unwrap().width == Some(1) && a.want.unwrap().height.is_none()),
            (Route::Thumbnail, "height=32768", |a| a.want.unwrap().height == Some(32768)),
            (Route::Thumbnail, "width=9&height=8&fit=cover", |a| a.want == Some(Want { width: Some(9), height: Some(8), mode: Mode::Cover, enlarge: false })),
            (Route::Thumbnail, "width=9&fit=inside", |a| a.want.unwrap().mode == Mode::Inside),
            (Route::Thumbnail, "width=9&format=auto", |a| a.format == Format::Auto),
            (Route::Thumbnail, "width=9&format=png&quality=70", |a| a.format == Format::Key("png") && a.quality == Some(70)),
            (Route::Thumbnail, "width=9&format=webp", |a| a.format == Format::Key("webp")),
            (Route::Thumbnail, "width=9&format=avif", |a| a.format == Format::Key("avif")),
            (Route::Thumbnail, "width=9&page=3", |a| a.page == Some(2)),
            (Route::Thumbnail, "width=9&name=a%2Fb%20c.TGA", |a| a.ext.as_deref() == Some("tga")),
            (Route::Thumbnail, "width=9&name=..%2F..%2Fetc%2Fpasswd", |a| a.ext.is_none()),
            (Route::Thumbnail, "&&width=9&", |a| a.want.is_some()),
            (Route::Info, "name=x.cr2", |a| a.ext.as_deref() == Some("cr2")),
            (Route::Convert, "format=jpeg&quality=100", |a| a.quality == Some(100)),
            (Route::Convert, "format=tiff&width=9&height=8&fit=stretch", |a| a.want.unwrap().mode == Mode::Stretch),
            (Route::Convert, "format=tiff&height=8&enlarge=true", |a| a.want.unwrap().enlarge),
            (Route::Convert, "format=tiff&enlarge=false&fit=inside", |a| a.want.unwrap() == Want { width: None, ..WANT }),
            (Route::Convert, "format=png&raw=preview", |a| a.raw_preview),
            (Route::Convert, "format=png&raw=sensor", |a| !a.raw_preview),
            (Route::Convert, "format=png&crop=-1.5%2C2,30,4e1", |a| a.crop == Some([-1.5, 2.0, 30.0, 40.0])),
            (Route::Convert, "format=png&crop=1,2,30,40&angle=-12.5", |a| a.angle == -12.5),
            (Route::Convert, "format=webp&lossless=true", |a| a.lossless),
            (Route::Convert, "format=webp&lossless=false&quality=5", |a| !a.lossless),
            (Route::Convert, "format=jpeg&subsampling=444", |a| a.subsampling == Some(Subsampling::S444)),
            (Route::Convert, "format=jpeg&subsampling=422", |a| a.subsampling == Some(Subsampling::S422)),
            (Route::Convert, "format=jpeg&subsampling=420", |a| a.subsampling == Some(Subsampling::S420)),
            (Route::Convert, "format=png&depth=8", |a| a.eight_bits),
            (Route::Convert, "format=png&colour=srgb", |a| a.colour == Colour::Srgb),
            (Route::Convert, "format=png&colour=auto", |a| a.colour == Colour::Auto),
            (Route::Convert, "format=png&ppi=299.5", |a| a.ppi == Some(299.5)),
            (Route::Convert, "format=png&metadata=keep", |a| a.remove == Remove { location: false, all: false }),
            (Route::Convert, "format=png&metadata=no-location", |a| a.remove == Remove { location: true, all: false }),
            (Route::Convert, "format=png&metadata=none", |a| a.remove.all),
            (Route::Convert, "format=png&page=1", |a| a.page == Some(0)),
        ];
        for (route, query, is) in good {
            let ask = parse(*route, query).unwrap_or_else(|f| panic!("{query}: {}", f.message));
            assert!(is(&ask), "{query}: {ask:?}");
            assert_eq!(Ask::from_line(&ask.to_line()).unwrap(), ask, "{}", ask.to_line());
        }
        let (small, whole) = (Route::Thumbnail, Route::Convert);
        for (route, query, words) in [
            (small, "", "A width or a height is needed."),
            (small, "fit=inside", "A width or a height is needed."),
            (small, "width=0", "width must be a whole number from 1 to 32768, not '0'."),
            (small, "width=32769", "width must be"),
            (small, "width=+9", "width must be a whole number from 1 to 32768, not ' 9'."),
            (small, "width=%2B9", "width must be"),
            (small, "width=-9", "width must be"),
            (small, "height=1.5", "height must be"),
            (small, "height", "height must be a whole number from 1 to 32768, not ''."),
            (small, "width=9&width=9", "width is there twice."),
            (small, "width=9&fit=cover", "fit=cover needs a width and a height."),
            (small, "width=9&height=9&fit=stretch", "fit must be inside or cover, not 'stretch'."),
            (small, "width=9&format=tiff", "format must be auto, jpeg, png, webp or avif, not 'tiff'."),
            (small, "width=9&format=pam", "format must be"),
            (Route::Convert, "format=pam", "There is no format"),
            (small, "width=9&format=same", "format must be"),
            (small, "width=9&quality=0", "quality must be a whole number from 1 to 100, not '0'."),
            (small, "width=9&quality=101", "quality must be"),
            (small, "width=9&page=0", "page must be a whole number from 1 on, not '0'."),
            (small, "width=9&enlarge=true", "There is no option 'enlarge' here."),
            (small, "width=9&crop=0,0,1,1", "There is no option 'crop' here."),
            (small, "width=9&metadata=keep", "There is no option 'metadata' here."),
            (small, "width=9&own_quality=true", "There is no option 'own_quality' here."),
            (small, "Width=9", "There is no option 'Width' here."),
            (small, "width=9&name=%zz", "'%zz' isn't percent-encoded text."),
            (small, "width=9&name=%ff.jpg", "'%ff.jpg' isn't percent-encoded text."),
            (small, "width=9&name=%4", "'%4' isn't percent-encoded text."),
            (Route::Info, "width=9", "There is no option 'width' here."),
            (whole, "width=9", "A format is needed: what the picture is to be saved as."),
            (whole, "format=same", "There is no format 'same'. The list of formats has their names."),
            (whole, "format=auto", "There is no format 'auto'."),
            (whole, "format=bmpp", "There is no format 'bmpp'."),
            (whole, "format=png&own_quality=true", "There is no option 'own_quality' here."),
            (whole, "format=png&quality=80", "PNG has no quality to choose."),
            (whole, "format=jpeg&lossless=true", "JPEG can't be saved without loss."),
            (whole, "format=jpeg&lossless=yes", "lossless must be true or false, not 'yes'."),
            (whole, "format=png&subsampling=444", "subsampling is for JPEG only."),
            (whole, "format=jpeg&subsampling=411", "subsampling must be 444, 422 or 420, not '411'."),
            (whole, "format=qoi&ppi=300", "QOI can't hold a resolution (PPI)."),
            (whole, "format=png&ppi=0", "ppi must be a number from 1 to 25400000, not '0'."),
            (whole, "format=png&ppi=NaN", "ppi must be"),
            (whole, "format=png&depth=16", "depth must be 8, not '16'."),
            (whole, "format=png&colour=p3", "colour must be auto or srgb, not 'p3'."),
            (whole, "format=png&metadata=all", "metadata must be keep, no-location or none, not 'all'."),
            (whole, "format=png&raw=jpeg", "raw must be sensor or preview, not 'jpeg'."),
            (whole, "format=png&fit=fill", "fit must be inside, cover or stretch, not 'fill'."),
            (whole, "format=png&width=9&fit=stretch", "fit=stretch needs a width and a height."),
            (whole, "format=png&enlarge=true", "enlarge needs a width or a height."),
            (whole, "format=png&enlarge=1&width=9", "enlarge must be true or false, not '1'."),
            (whole, "format=png&angle=5", "angle needs a crop."),
            (whole, "format=png&angle=0", "angle needs a crop."),
            (whole, "format=png&crop=0,0,9,9&angle=inf", "angle must be a number of degrees, not 'inf'."),
            (whole, "format=png&crop=0,0,9", "crop must be left,top,width,height in pixels, with a width and a height over 0, not '0,0,9'."),
            (whole, "format=png&crop=0,0,0,9", "crop must be"),
            (whole, "format=png&crop=0,0,1e308,9,1", "crop must be"),
            (whole, "format=png&crop=1e308,0,1e308,9", "crop must be"),
        ] {
            let said = said(route, query);
            assert!(said.starts_with(words), "{query}: {said}");
        }
    }

    /// What a stranger wrote is told of in short, and with no line of its own.
    #[test]
    fn a_wrong_value_is_told_of() {
        let long = said(Route::Thumbnail, &format!("width={}", "9".repeat(5000)));
        assert!(long.ends_with(&format!("not '{}...'.", "9".repeat(40))), "{long}");
        assert!(said(Route::Thumbnail, "%0d%0aX-Evil%3a=1").contains("'??X-Evil:'"));
    }

    /// A worker is told all of it, also what `parse` takes from nobody.
    #[test]
    fn a_line_says_it_all() {
        let all = Ask {
            route: Route::Convert,
            want: Some(Want { width: None, height: Some(7), mode: Mode::Stretch, enlarge: true }),
            format: Format::Same,
            quality: Some(1),
            own_quality: true,
            page: Some(41),
            raw_preview: true,
            ext: Some("jpg".into()),
            crop: Some([0.1, -2.0 / 3.0, 1e-300, 123456789.123]),
            angle: 1.0 / 3.0,
            lossless: true,
            subsampling: Some(Subsampling::S422),
            eight_bits: true,
            colour: Colour::Srgb,
            ppi: Some(72.1),
            remove: Remove { location: true, all: false },
        };
        let none = Ask { quality: None, page: None, subsampling: None, eight_bits: false, ..Ask::new(Route::Thumbnail) };
        for ask in [all, none, Ask::new(Route::Info), Ask::new(Route::Thumbnail), Ask::new(Route::Convert)] {
            let line = ask.to_line();
            assert!(line.len() < 1000 && line.bytes().all(|b| b.is_ascii_graphic()), "{line}");
            assert_eq!(Ask::from_line(&line).unwrap(), ask, "{line}");
        }
        for line in ["", "pictures?width=1", "convert?what=1", "thumbnail?width=0"] {
            assert!(Ask::from_line(line).is_err(), "{line}");
        }
    }
}
