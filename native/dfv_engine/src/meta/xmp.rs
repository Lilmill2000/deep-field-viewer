//! The XMP packet: RDF in XML. It is changed by a small scanner of its own
//! that walks it once, copying all but what is corrected or left out, so what
//! stays keeps its bytes. It knows elements, attributes, namespaces by what
//! they stand for (not by the prefix a program chose), entities in them, and
//! nothing of document types: a packet with one is left out, as is one that
//! isn't well formed. Its stack is a list of at most [`DEEP`] elements.

use std::borrow::Cow;
use std::ops::Range;

use super::holders::{Source, What};
use super::{copy, put, MAX_BLOCK};
use crate::sniff::Kind;

/// The most elements inside each other, and the most namespaces in reach.
const DEEP: usize = 256;
/// The most bytes that nodes put into another packet may take for namespaces
/// declared anew. (A hundred bytes are usual, for a few nodes.)
const ANEW: usize = 1 << 18;

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const NOTE: &str = "http://ns.adobe.com/xmp/note/";

/// The packet in `data`, a whole file of `kind`, as UTF-8; None when it has
/// none. A JPEG's that is longer than a segment is put together again.
pub fn find(kind: Kind, data: &[u8]) -> Option<Vec<u8>> {
    found(&Source::new(kind, data, None))
}

pub(super) fn found(source: &Source) -> Option<Vec<u8>> {
    let found = source.find(What::Xmp)?;
    // (Longer than before, where it is in UTF-16 or Latin-1; whatever it says, it becomes text.)
    let text = match as_utf8(&found).or_else(|| source.too_long(What::Xmp))? {
        Cow::Borrowed(_) => None,
        Cow::Owned(text) => Some(text.into_bytes()),
    };
    Some(text.unwrap_or(found))
}

/// The packet for a saved picture: orientation and sizes corrected; left out
/// are how the source stored its samples, its small and second pictures, and
/// camera RAW's develop settings, which a program would apply once more; with
/// `no_location` the place too, wherever it stands, comments, and what isn't in
/// the RDF element or around it. Everything else as it was, without the packet's
/// padding. None when it can't be read, or nothing is left.
pub fn for_saving(block: &[u8], width: u32, height: u32, no_location: bool) -> Option<Vec<u8>> {
    let judge = Judge { width, height, no_location };
    let text = as_utf8(block)?;
    let mut walk = Walk::new(&text);
    let mut out = Rewrite::new(&text)?;
    let mut packet = false;
    let around = if no_location { around(&text)? } else { Vec::new() };
    // The element left out or given another value: how deep it is, where it
    // begins, where its text does, and the value.
    let mut changed: Option<(usize, usize, usize, Verdict)> = None;
    let mut kept = false;
    loop {
        match walk.next()? {
            Step::Open(e) => {
                if walk.open.len() == 1 && !packet {
                    out.done = e.from;
                }
                if changed.is_some() {
                    continue;
                }
                if e.place == Place::Outside && no_location && around.get(walk.open.len() - 1) != Some(&e.from) {
                    changed = Some((walk.open.len(), e.from, e.to, Verdict::Drop));
                    continue;
                }
                if matches!(e.place, Place::Node | Place::Property | Place::Inside) {
                    let (space, name) = walk.space(e.name);
                    let verdict = judge.of(space, name, e.place == Place::Property);
                    if verdict != Verdict::Keep {
                        // (A value with qualifiers isn't set, but left out.)
                        let plain = !e.empty && attributes(&text, e.attributes.clone()).all(|a| is_xmlns(a.name));
                        let verdict = if plain { verdict } else { Verdict::Drop };
                        kept |= matches!(verdict, Verdict::Set(_));
                        changed = Some((walk.open.len(), e.from, e.to, verdict));
                        continue;
                    }
                    kept |= e.place == Place::Property;
                }
                for a in attributes(&text, e.attributes) {
                    let (space, name) = walk.space(a.name);
                    if is_xmlns(a.name) || matches!(space, Space::Rdf | Space::Xml) {
                        continue;
                    }
                    match judge.of(space, name, e.place == Place::Node) {
                        Verdict::Keep => kept |= e.place == Place::Node,
                        Verdict::Drop => out.cut(a.from..a.to, None)?,
                        Verdict::Set(v) => {
                            kept = true;
                            out.cut(a.to - 1 - a.value.len()..a.to - 1, Some(v))?;
                        }
                    }
                }
            }
            Step::Close { from, to, .. } => {
                if let Some((_, start, text, verdict)) = changed.take_if(|c| c.0 == walk.open.len() + 1) {
                    match verdict {
                        Verdict::Set(v) => out.cut(text..from, Some(v))?,
                        _ => out.cut(start..to, None)?,
                    }
                }
                if walk.open.is_empty() {
                    without_nul(&text[..to])?;
                    out.keep(to)?;
                    break;
                }
            }
            Step::Aside { from, to, .. } if walk.open.is_empty() && !packet => {
                if text[from..to].starts_with("<?xpacket") {
                    packet = true;
                    out.done = from;
                }
            }
            Step::Aside { from, to, says } => {
                let outside = walk.open.last().is_none_or(|o| matches!(o.place, Place::Outside | Place::Rdf));
                if no_location && changed.is_none() && (says || outside && !text[from..to].trim_ascii().is_empty()) {
                    out.cut(from..to, None)?;
                }
            }
            Step::End => return None,
        }
    }
    if packet {
        put(&mut out.out, b"\n<?xpacket end=\"w\"?>")?;
    }
    kept.then_some(out.out)
}

/// XML has no zero bytes, and one would end a GIF's block, with the file's
/// rest taken for something else. (Behind the packet they are common.)
fn without_nul(text: &str) -> Option<()> {
    (!text.as_bytes().contains(&0)).then_some(())
}

/// Whether the packet can be read.
pub fn is_sound(block: &[u8]) -> bool {
    let read = || {
        let text = as_utf8(block)?;
        let mut walk = Walk::new(&text);
        loop {
            match walk.next()? {
                Step::Close { to, .. } if walk.open.is_empty() => return without_nul(&text[..to]),
                Step::End => return None,
                _ => {}
            }
        }
    };
    read().is_some()
}

/// Where the elements around the first RDF element begin, the outermost first.
/// None when there is no such element.
fn around(text: &str) -> Option<Vec<usize>> {
    let mut walk = Walk::new(text);
    let mut starts = Vec::new();
    loop {
        match walk.next()? {
            Step::Open(e) => {
                starts.truncate(walk.open.len() - 1);
                if e.place == Place::Rdf {
                    return Some(starts);
                }
                starts.try_reserve(1).ok()?;
                starts.push(e.from);
            }
            Step::End => return None,
            _ => {}
        }
    }
}

/// The packet `main` with what its extension `more` says put into it.
pub(super) fn joined(main: &[u8], more: &[u8]) -> Option<Vec<u8>> {
    let (main, more) = (as_utf8(main)?, as_utf8(more)?);
    let mut walk = Walk::new(&main);
    let at = loop {
        match walk.next()? {
            Step::Close { from, to, place: Place::Rdf } if from < to => break from,
            Step::End => return None,
            _ => {}
        }
    };
    let mut out = copy(main[..at].as_bytes())?;
    let mut walk = Walk::new(&more);
    let (mut from, mut anew) = (0, ANEW);
    loop {
        match walk.next()? {
            // The namespaces declared around it come along with each node.
            Step::Open(e) if e.place == Place::Node => {
                put(&mut out, more[e.from..e.attributes.start].as_bytes())?;
                walk.declare(walk.outer(), &mut out, &mut anew)?;
                from = e.attributes.start;
            }
            Step::Close { to, place: Place::Node, .. } => put(&mut out, more[from..to].as_bytes())?,
            Step::End => break,
            _ => {}
        }
    }
    put(&mut out, main[at..].as_bytes())?;
    Some(out)
}

/// A packet for a JPEG, in two when it is longer than `most`: what goes into the
/// first segment, and the rest with the 32 digits that the first names it by.
/// The longest properties go into the rest. None when that isn't enough.
pub(super) fn split(packet: &[u8], most: usize) -> Option<(Vec<u8>, Option<([u8; 32], Vec<u8>)>)> {
    if packet.len() <= most {
        return Some((copy(packet)?, None));
    }
    let text = std::str::from_utf8(packet).ok()?;
    let note = [
        format!("<rdf:Description xmlns:rdf=\"{RDF}\" rdf:about=\"\" xmlns:xmpNote=\"{NOTE}\" xmpNote:HasExtendedXMP=\""),
        "\"/>".to_owned(),
    ];
    // How many bytes the properties of each size have, by powers of two; then
    // from which size on they must go.
    let mut sizes = [0; usize::BITS as usize + 1];
    let class = |n: usize| (usize::BITS - n.leading_zeros()) as usize;
    each_property(text, |_, _, at| {
        sizes[class(at.len())] += at.len();
        Some(())
    })?;
    let mut left = packet.len() + note[0].len() + 32 + note[1].len();
    let from = (0..sizes.len()).rev().find(|&c| {
        left -= sizes[c];
        left <= most
    })?;

    let mut main = Rewrite::new(text)?;
    let mut rest = copy(format!("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"{RDF}\">").as_bytes())?;
    // The node of `rest` that is being written: where it is in `text`, whether
    // its start tag is still open, and its name.
    let mut node: Option<(usize, bool, &str)> = None;
    let mut anew = ANEW;
    let close = |node: &mut Option<(usize, bool, &str)>, rest: &mut Vec<u8>| match node.take() {
        Some((_, true, _)) => put(rest, b"/>"),
        Some((_, false, name)) => [b"</", name.as_bytes(), b">"].iter().try_for_each(|part| put(rest, part)),
        None => Some(()),
    };
    let end = each_property(text, |walk, of, at| {
        if class(at.len()) < from {
            return Some(());
        }
        if node.is_none_or(|n| n.0 != of.from) {
            close(&mut node, &mut rest)?;
            put(&mut rest, b"<")?;
            put(&mut rest, of.name.as_bytes())?;
            walk.declare(walk.names.len(), &mut rest, &mut anew)?;
            for a in attributes(text, of.attributes.clone()) {
                if matches!(walk.space(a.name).0, Space::Rdf | Space::Xml) && !is_xmlns(a.name) {
                    put(&mut rest, text[a.from..a.to].as_bytes())?;
                }
            }
            node = Some((of.from, true, of.name));
        }
        if let Some((_, tag @ true, _)) = &mut node {
            if text[at.clone()].starts_with('<') {
                *tag = false;
                put(&mut rest, b">")?;
            }
        }
        put(&mut rest, text[at.clone()].as_bytes())?;
        main.cut(at, None)
    })?;
    close(&mut node, &mut rest)?;
    put(&mut rest, b"</rdf:RDF></x:xmpmeta>")?;
    let id = md5(&rest).map(|b| format!("{b:02X}")).concat();
    main.keep(end)?;
    for part in [&note[0], &id, &note[1], &text[end..]] {
        put(&mut main.out, part.as_bytes())?;
    }
    (main.out.len() <= most).then_some((main.out, Some((id.into_bytes().try_into().ok()?, rest))))
}

/// Tell `f` of every property in `text`: the walk, the node it belongs to, and
/// where it is, an attribute with the space before it. Answers where the RDF
/// element closes.
fn each_property<'a>(text: &'a str, mut f: impl FnMut(&Walk<'a>, &Element<'a>, Range<usize>) -> Option<()>) -> Option<usize> {
    let mut walk = Walk::new(text);
    let mut node = None;
    let mut start = 0;
    loop {
        match walk.next()? {
            Step::Open(e) if e.place == Place::Node => {
                for a in attributes(text, e.attributes.clone()) {
                    if !is_xmlns(a.name) && !matches!(walk.space(a.name).0, Space::Rdf | Space::Xml) {
                        f(&walk, &e, a.from..a.to)?;
                    }
                }
                node = Some(e);
            }
            Step::Open(e) if e.place == Place::Property => start = e.from,
            Step::Close { to, place: Place::Property, .. } => f(&walk, node.as_ref()?, start..to)?,
            Step::Close { from, to, place: Place::Rdf } => return (from < to).then_some(from),
            Step::End => return None,
            _ => {}
        }
    }
}

/// What is known of a namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Space {
    Other,
    Xml,
    Rdf,
    Tiff,
    Exif,
    Xmp,
    Note,
    Photoshop,
    /// What a phone (Google's) or a drone kept for itself, some of it encrypted.
    Maker,
    /// A picture inside the packet, coded as text, with EXIF of its own.
    Picture,
    /// Coordinates, or a phone network's cell, and nothing else.
    Place,
    /// Of no use in another file: develop settings, and what describes further
    /// pictures (a gain map, a film) behind the one in the source.
    Dropped,
}

const SPACES: [(&str, Space); 15] = [
    (RDF, Space::Rdf),
    ("http://ns.adobe.com/tiff/1.0/", Space::Tiff),
    ("http://ns.adobe.com/exif/1.0/", Space::Exif),
    ("http://ns.adobe.com/xap/1.0/", Space::Xmp),
    (NOTE, Space::Note),
    ("http://ns.adobe.com/photoshop/1.0/", Space::Photoshop),
    ("http://ns.adobe.com/camera-raw-settings/1.0/", Space::Dropped),
    ("http://ns.adobe.com/camera-raw-saved-settings/1.0/", Space::Dropped),
    ("http://ns.adobe.com/camera-raw-defaults/1.0/", Space::Dropped),
    ("http://ns.adobe.com/hdr-gain-map/1.0/", Space::Dropped),
    ("http://ns.apple.com/HDRGainMap/1.0/", Space::Dropped),
    ("http://ns.google.com/photos/1.0/container/", Space::Dropped),
    ("http://ns.google.com/photos/1.0/container/item/", Space::Dropped),
    ("http://ns.google.com/photos/1.0/camera/", Space::Maker),
    ("http://ns.google.com/photos/1.0/image/", Space::Picture),
];

/// How those of [`Space::Place`] begin, after their `http://` or `https://`: they
/// are written with and without a `#`, and with versions.
const PLACES: [&str; 5] =
    ["www.w3.org/2003/01/geo", "www.georss.org/georss", "www.opengis.net/gml", "www.opengis.net/kml", "developer.sonyericsson.com/cell"];

impl Space {
    /// The one that `value`, an xmlns attribute's, names.
    fn of(value: &str) -> Space {
        let plain: String;
        let value = if value.contains('&') && value.len() < 1000 {
            plain = unescaped(value).collect();
            &plain
        } else {
            value
        };
        let after = value.split_once("://").map_or(value, |v| v.1);
        match SPACES.iter().find(|s| s.0 == value) {
            Some(s) => s.1,
            None if PLACES.iter().any(|p| starts(after, p)) => Space::Place,
            // (DJI's is www.dji.com/drone-dji/1.0/; Parrot's, Skydio's and Autel's are like it.)
            None if after.contains("drone") => Space::Maker,
            None => Space::Other,
        }
    }
}

/// Whether `text` begins with `with`, in capitals or not.
fn starts(text: &str, with: &str) -> bool {
    text.get(..with.len()).is_some_and(|t| t.eq_ignore_ascii_case(with))
}

/// `value` with its entities as the characters they stand for.
fn unescaped(value: &str) -> impl Iterator<Item = char> + '_ {
    let mut rest = value;
    std::iter::from_fn(move || {
        let entity = rest.strip_prefix('&').and_then(|r| r.split_once(';')).and_then(|(name, after)| {
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let n = name.strip_prefix('#')?;
                    char::from_u32(n.strip_prefix('x').map_or_else(|| n.parse(), |x| u32::from_str_radix(x, 16)).ok()?)?
                }
            };
            Some((c, after))
        });
        let (c, after) = entity.or_else(|| rest.chars().next().map(|c| (c, &rest[c.len_utf8()..])))?;
        rest = after;
        Some(c)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Keep,
    Drop,
    Set(u32),
}

struct Judge {
    width: u32,
    height: u32,
    no_location: bool,
}

impl Judge {
    /// What becomes of the property `name`; `top`: it is one of the picture's,
    /// not a part of another.
    fn of(&self, space: Space, name: &str, top: bool) -> Verdict {
        use Verdict::{Drop, Keep, Set};
        let film = |n: &str| n.starts_with("MotionPhoto") || n.starts_with("MicroVideo");
        match (space, name) {
            (Space::Rdf | Space::Xml, _) => Keep,
            (Space::Dropped, _) => Drop,
            (Space::Xmp, "Thumbnails") | (Space::Note, "HasExtendedXMP") => Drop,
            (Space::Maker, n) if film(n) => Drop,
            (Space::Maker | Space::Picture | Space::Place, _) if self.no_location => Drop,
            _ if self.no_location && names_a_place(name) => Drop,
            _ if !top => Keep,
            (Space::Tiff, "Orientation") => Set(1),
            (Space::Tiff, "ImageWidth") | (Space::Exif, "PixelXDimension") => Set(self.width),
            (Space::Tiff, "ImageLength") | (Space::Exif, "PixelYDimension") => Set(self.height),
            (
                Space::Tiff,
                "Compression" | "BitsPerSample" | "PhotometricInterpretation" | "SamplesPerPixel" | "PlanarConfiguration"
                | "YCbCrSubSampling" | "YCbCrPositioning" | "YCbCrCoefficients" | "ReferenceBlackWhite" | "TransferFunction"
                | "WhitePoint" | "PrimaryChromaticities" | "XResolution" | "YResolution" | "ResolutionUnit" | "NativeDigest",
            ) => Drop,
            (Space::Exif, "ColorSpace" | "NativeDigest") => Drop,
            (Space::Photoshop, "ICCProfile" | "ColorMode") => Drop,
            _ => Keep,
        }
    }
}

/// Whether a property's name says that it holds a place: EXIF's GPS ones, those
/// of Photoshop, IPTC core and extension, Dublin Core, Darwin Core, schema.org and
/// film (XMP DM), and what drones and others call theirs, whatever their namespace. It goes
/// by the words a name is made of: `LRFTargetLat` is one, `flatField` isn't.
fn names_a_place(name: &str) -> bool {
    // A name that is one of these; has one in it; has one as a word; ends in one.
    const NAMES: [&str; 6] = ["state", "region", "worldregion", "coverage", "spatial", "spatialcoverage"];
    const PARTS: [&str; 17] = [
        "latitude", "longitude", "altitude", "location", "coordinates", "country", "province", "address", "postalcode", "venue", "landmark",
        "locality", "municipality", "continent", "waterbody", "geography", "gps",
    ];
    const WORDS: [&str; 18] = [
        "lat", "lon", "lng", "latlon", "latlong", "latlng", "easting", "northing", "utm", "mgrs", "place", "placename", "city", "town", "county", "street",
        "island", "wkt",
    ];
    const ENDS: [&str; 3] = ["long", "alt", "elevation"];
    // Not where the picture was taken: where in it its subject is; where its
    // author (IPTC core) and who licenses it (PLUS) can be reached.
    if name.eq_ignore_ascii_case("SubjectLocation") || starts(name, "CiAdr") || starts(name, "Licensor") {
        return false;
    }
    let is = |word: &[u8], of: &[&str]| of.iter().any(|w| word.eq_ignore_ascii_case(w.as_bytes()));
    let has = |part: &str| name.as_bytes().windows(part.len()).any(|w| w.eq_ignore_ascii_case(part.as_bytes()));
    // (Letters beyond ASCII are letters.)
    let letter = |b: &u8| b.is_ascii_alphabetic() || !b.is_ascii();
    let mut words = name
        .as_bytes()
        .chunk_by(|a, b| letter(a) == letter(b) && !(a.is_ascii_lowercase() && b.is_ascii_uppercase()))
        // (Of capitals with a word behind them, the word.)
        .map(|w| w.iter().rposition(u8::is_ascii_uppercase).filter(|&i| i + 1 < w.len()).map_or(w, |i| &w[i..]));
    starts(name, "geo")
        || is(name.as_bytes(), &NAMES)
        || PARTS.into_iter().any(has)
        || words.clone().any(|w| is(w, &WORDS))
        || words.next_back().is_some_and(|w| is(w, &ENDS))
}

/// Where an element stands: outside the RDF element, that one, a node in it, a
/// node's property, or anything in that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Outside,
    Rdf,
    Node,
    Property,
    Inside,
}

/// A start tag.
struct Element<'a> {
    from: usize,
    to: usize,
    name: &'a str,
    /// All between its name and its end.
    attributes: Range<usize>,
    empty: bool,
    place: Place,
}

enum Step<'a> {
    Open(Element<'a>),
    /// (An empty element closes too, with nothing between `from` and `to`.)
    Close { from: usize, to: usize, place: Place },
    /// Text, or what isn't of the picture: `says` when it is a comment or an instruction.
    Aside { from: usize, to: usize, says: bool },
    End,
}

struct Open<'a> {
    name: &'a str,
    place: Place,
    /// How many namespaces were in reach before it.
    outer: usize,
}

/// A namespace's prefix, what is known of it, and its declaration as written.
struct Name<'a> {
    prefix: &'a str,
    /// A number made of the prefix: every name in the packet is looked for here.
    key: u64,
    /// The one before it in its row (`Walk::rows`), counted from 1; 0: none.
    before: u16,
    space: Space,
    written: &'a str,
}

/// A walk through XML, from the start on.
struct Walk<'a> {
    text: &'a str,
    at: usize,
    open: Vec<Open<'a>>,
    names: Vec<Name<'a>>,
    /// Of the namespaces in reach that share the last bits of `key`, the one that
    /// came last, counted from 1: a packet asks for each name, among 256 of them.
    rows: [u16; 64],
    /// The element opened last is empty.
    empty: bool,
}

impl<'a> Walk<'a> {
    fn new(text: &'a str) -> Walk<'a> {
        Walk { text, at: 0, open: Vec::new(), names: Vec::new(), rows: [0; 64], empty: false }
    }

    /// The next piece; None when it isn't well formed.
    fn next(&mut self) -> Option<Step<'a>> {
        let text = self.text;
        let from = self.at;
        if std::mem::take(&mut self.empty) {
            return self.close(from, from);
        }
        let rest = text.get(from..)?;
        let ends = |mark: &str, says| Some(Step::Aside { from, to: from + rest.find(mark)? + mark.len(), says });
        let step = match rest.as_bytes() {
            [] => return self.open.is_empty().then_some(Step::End),
            [b'<', b'?', ..] => ends("?>", true)?,
            [b'<', b'!', b'-', b'-', ..] => ends("-->", true)?,
            [b'<', b'!', b'[', ..] if rest.starts_with("<![CDATA[") => ends("]]>", false)?,
            [b'<', b'!', ..] => return None,
            [b'<', b'/', ..] => {
                let name = &rest[2..2 + rest[2..].find('>')?];
                let to = from + 2 + name.len() + 1;
                if self.open.last()?.name != name.trim_ascii_end() {
                    return None;
                }
                self.at = to;
                return self.close(from, to);
            }
            [b'<', ..] => return self.start(from).map(Step::Open),
            _ => Step::Aside { from, to: from + rest.find('<').unwrap_or(rest.len()), says: false },
        };
        if let Step::Aside { to, .. } = step {
            self.at = to;
        }
        Some(step)
    }

    fn close(&mut self, from: usize, to: usize) -> Option<Step<'a>> {
        let last = self.open.pop()?;
        while self.names.len() > last.outer {
            let name = self.names.pop()?;
            self.rows[row(name.key)] = name.before;
        }
        Some(Step::Close { from, to, place: last.place })
    }

    /// The start tag at `from`, with its namespaces put in reach.
    fn start(&mut self, from: usize) -> Option<Element<'a>> {
        let text = self.text;
        let name = name_at(text, from + 1)?;
        let start = from + 1 + name.len();
        let outer = self.names.len();
        let mut at = start;
        while let Some(a) = attribute(text, at)? {
            at = a.to;
            if is_xmlns(a.name) {
                if self.names.len() == DEEP {
                    return None;
                }
                self.names.try_reserve(1).ok()?;
                let prefix = a.name.strip_prefix("xmlns:").unwrap_or("");
                let key = key(prefix);
                let before = self.rows[row(key)];
                self.names.push(Name { prefix, key, before, space: Space::of(a.value), written: &text[a.from..a.to] });
                self.rows[row(key)] = self.names.len() as u16;
            }
        }
        let tail = text[at..].trim_ascii_start();
        let empty = tail.starts_with('/');
        if self.open.len() == DEEP || !(tail.starts_with('>') || tail.starts_with("/>")) {
            return None;
        }
        let to = text.len() - tail.len() + 1 + empty as usize;
        let place = match self.open.last().map_or(Place::Outside, |o| o.place) {
            Place::Outside if self.space(name) == (Space::Rdf, "RDF") => Place::Rdf,
            Place::Outside => Place::Outside,
            Place::Rdf => Place::Node,
            Place::Node => Place::Property,
            Place::Property | Place::Inside => Place::Inside,
        };
        self.open.try_reserve(1).ok()?;
        self.open.push(Open { name, place, outer });
        self.at = to;
        self.empty = empty;
        Some(Element { from, to, name, attributes: start..at, empty, place })
    }

    /// The namespace of a name, and the name in it. An attribute's without a
    /// prefix has none, and those of an element's own kind aren't written so in RDF.
    fn space(&self, name: &'a str) -> (Space, &'a str) {
        let (prefix, local) = name.split_once(':').unwrap_or(("", name));
        if prefix == "xml" {
            return (Space::Xml, local);
        }
        let key = key(prefix);
        let mut at = self.rows[row(key)];
        while at > 0 {
            let name = &self.names[at as usize - 1];
            if name.key == key && name.prefix == prefix {
                return (name.space, local);
            }
            at = name.before;
        }
        (Space::Other, local)
    }

    /// How many namespaces were in reach outside the innermost element.
    fn outer(&self) -> usize {
        self.open.last().map_or(0, |o| o.outer)
    }

    /// Write the declarations of the first `n` namespaces in reach, but not of
    /// those that a later one takes the prefix of. They come off `left`; None
    /// when that isn't enough.
    fn declare(&self, n: usize, out: &mut Vec<u8>, left: &mut usize) -> Option<()> {
        for (i, name) in self.names.iter().enumerate().take(n) {
            if !self.names[i + 1..].iter().any(|later| later.prefix == name.prefix) {
                *left = left.checked_sub(name.written.len())?;
                put(out, name.written.as_bytes())?;
            }
        }
        Some(())
    }
}

fn key(prefix: &str) -> u64 {
    prefix.bytes().fold(0, |key, b| key.wrapping_mul(257).wrapping_add(b as u64 + 1))
}

fn row(key: u64) -> usize {
    // (Prefixes that end alike differ further up.)
    (key ^ key >> 8 ^ key >> 16) as usize % 64
}

/// `name="value"`, with the space before it from `from` on.
struct Attribute<'a> {
    from: usize,
    to: usize,
    name: &'a str,
    value: &'a str,
}

/// The attribute at `at`; Some(None) when there is none, None when it is broken.
fn attribute(text: &str, at: usize) -> Option<Option<Attribute<'_>>> {
    let rest = text.get(at..)?.trim_ascii_start();
    let start = text.len() - rest.len();
    if start == at || rest.starts_with(['/', '>']) {
        return Some(None);
    }
    let name = name_at(text, start)?;
    let value = rest[name.len()..].trim_ascii_start().strip_prefix('=')?.trim_ascii_start();
    let quote = value.chars().next().filter(|&c| c == '"' || c == '\'')?;
    let value = &value[1..];
    let len = value.find(quote)?;
    let to = text.len() - value.len() + len + 1;
    // (A `<` can't stand in a value: the quote that ends it is missing.)
    let value = &value[..len];
    (!value.contains('<')).then_some(Some(Attribute { from: at, to, name, value }))
}

/// The attributes in a start tag that has been walked over.
fn attributes(text: &str, within: Range<usize>) -> impl Iterator<Item = Attribute<'_>> {
    let mut at = within.start;
    std::iter::from_fn(move || {
        let a = attribute(text, at).flatten().filter(|_| at < within.end)?;
        at = a.to;
        Some(a)
    })
}

/// The name at `at`.
fn name_at(text: &str, at: usize) -> Option<&str> {
    let rest = text.get(at..)?;
    let end = rest.find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '/' | '>' | '<' | '"' | '\'' | '&'))?;
    (end > 0).then(|| &rest[..end])
}

fn is_xmlns(name: &str) -> bool {
    name == "xmlns" || name.starts_with("xmlns:")
}

/// A copy of `text` as it is made: what comes before `done` is dealt with.
struct Rewrite<'a> {
    text: &'a str,
    out: Vec<u8>,
    done: usize,
}

impl<'a> Rewrite<'a> {
    fn new(text: &'a str) -> Option<Rewrite<'a>> {
        let mut out = Vec::new();
        out.try_reserve_exact((text.len() + 256).min(MAX_BLOCK)).ok()?;
        Some(Rewrite { text, out, done: 0 })
    }

    /// All up to `to` as it is.
    fn keep(&mut self, to: usize) -> Option<()> {
        put(&mut self.out, self.text.get(self.done..to)?.as_bytes())?;
        self.done = to;
        Some(())
    }

    /// `what` left out, or the number `by` in its place.
    fn cut(&mut self, what: Range<usize>, by: Option<u32>) -> Option<()> {
        self.keep(what.start)?;
        self.done = what.end;
        by.map_or(Some(()), |v| put(&mut self.out, v.to_string().as_bytes()))
    }
}

/// `block` as UTF-8: a packet may be UTF-16 or UTF-32 too, and some programs
/// wrote Latin-1 without saying so.
fn as_utf8(block: &[u8]) -> Option<Cow<'_, str>> {
    if block.len() > MAX_BLOCK {
        return None;
    }
    let mut out = Vec::new();
    let mut add = |c: char| put(&mut out, c.encode_utf8(&mut [0; 4]).as_bytes());
    // Bytes a unit, and the first one the greatest.
    let (unit, big) = match block {
        [0, 0, 0xFE, 0xFF, ..] | [0, 0, 0, b'<', ..] => (4, true),
        [0xFF, 0xFE, 0, 0, ..] | [b'<', 0, 0, 0, ..] => (4, false),
        [0xFE, 0xFF, ..] | [0, b'<', ..] => (2, true),
        [0xFF, 0xFE, ..] | [b'<', 0, ..] => (2, false),
        _ => (1, false),
    };
    let unit_of = |b: &[u8]| b.iter().enumerate().fold(0, |v, (i, &b)| v | (b as u32) << (8 * if big { unit - 1 - i } else { i }));
    match unit {
        1 => {
            if let Ok(text) = std::str::from_utf8(block) {
                return Some(Cow::Borrowed(text));
            }
            for part in block.utf8_chunks() {
                put(&mut out, part.valid().as_bytes())?;
                for &b in part.invalid() {
                    put(&mut out, (b as char).encode_utf8(&mut [0; 4]).as_bytes())?;
                }
            }
        }
        2 => char::decode_utf16(block.chunks_exact(2).map(|b| unit_of(b) as u16)).try_for_each(|c| add(c.unwrap_or('\u{FFFD}')))?,
        _ => block.chunks_exact(4).try_for_each(|b| add(char::from_u32(unit_of(b)).unwrap_or('\u{FFFD}')))?,
    }
    String::from_utf8(out).ok().map(Cow::Owned)
}

/// The MD5 of `data` (RFC 1321). XMP names an extension by it; it guards nothing.
fn md5(data: &[u8]) -> [u8; 16] {
    const TURNS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let factors: [u32; 64] = std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32);
    let mut state = [0x6745_2301u32, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476];
    let mut block = |b: &[u8]| {
        let word = |i: usize| b[4 * i..4 * i + 4].iter().rev().fold(0u32, |v, &b| v << 8 | b as u32);
        let [mut a, mut b, mut c, mut d] = state;
        for (i, factor) in factors.iter().enumerate() {
            let (f, w) = match i / 16 {
                0 => (b & c | !b & d, i),
                1 => (d & b | !d & c, 5 * i + 1),
                2 => (b ^ c ^ d, 3 * i + 5),
                _ => (c ^ (b | !d), 7 * i),
            };
            let sum = a.wrapping_add(f).wrapping_add(*factor).wrapping_add(word(w % 16));
            (a, d, c, b) = (d, c, b, b.wrapping_add(sum.rotate_left(TURNS[i / 16][i % 4])));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    };
    let whole = data.chunks_exact(64);
    let mut last = [0u8; 128];
    let rest = whole.remainder();
    last[..rest.len()].copy_from_slice(rest);
    last[rest.len()] = 0x80;
    let end = if rest.len() < 56 { 64 } else { 128 };
    last[end - 8..end].copy_from_slice(&(data.len() as u64 * 8).to_le_bytes());
    whole.for_each(&mut block);
    last[..end].chunks_exact(64).for_each(block);
    let mut out = [0; 16];
    out.chunks_exact_mut(4).zip(state).for_each(|(to, v)| to.copy_from_slice(&v.to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_places() {
        // DJI's (the rangefinder's too), Parrot's, Skydio's; geo, Dublin Core, schema.org, IPTC, film.
        let places = "GpsLatitude GpsLongtitude AbsoluteAltitude RelativeAltitude LRFTargetLat LRFTargetLon LRFTargetAlt LRFTargetAbsAlt TakeoffLat TargetLong \
            HomeLatE7 home_lat RTKLat TARGET_LON lat long lng alt Lat LatLng latlon UTMEasting spatial spatialCoverage coverage contentLocation Location \
            LocationCreated LocationShown LocationAreaCode locationName Sublocation shotLocation address streetAddress addressLocality postalCode venue \
            City LocationCity State Province ProvinceState Country CountryCode CountryName WorldRegion region Landmark geohash GeoURI GPSDestBearingRef \
            PlaceName birthPlace county coordinates locality verbatimLocality municipality continent island islandGroup waterBody higherGeography \
            footprintWKT verbatimElevation ExifGPS CameraGPSInfo camera_gps_info";
        for name in places.split_whitespace() {
            assert!(names_a_place(name), "{name}");
        }
        // And properties of the same standards that aren't.
        let others = "SpatialFrequencyResponse SubjectLocation SubjectArea ExposureTime CameraElevationAngle LensModel LateralChromaticAberrationCorrectionAlreadyApplied \
            AltTextAccessibility altTapeName altTimecode longDescription LongExposureNoiseReduction flatField weightedFlatSubject hierarchicalSubject placedXResolution \
            CiAdrCity CiAdrCtry CiAdrRegion LicensorCity LicensorStreetAddress LicensorCountry opacity velocity Statement CaptureState RegionList Regions \
            RegionAppliedToDimensions colon Plat title creator description CreatorTool AuthorsPosition TransmissionReference DocumentID when changed \
            relativePeakAudioFilePath PoseHeadingDegrees Event Rating Label \u{e9}t\u{e9}Lat\u{e9}ral x";
        for name in others.split_whitespace() {
            assert!(!names_a_place(name), "{name}");
        }
        assert!(!names_a_place(""));
    }

    #[test]
    fn namespaces_of_places() {
        for value in [
            "http://www.w3.org/2003/01/geo/wgs84_pos#", "http://www.w3.org/2003/01/geo/wgs84_pos", "https://www.w3.org/2003/01/geo/wgs84_pos#",
            "http://www.w3.org/2003/01/geo/wgs84&#x5F;pos#", "http://www.georss.org/georss", "http://www.georss.org/georss/10", "http://www.opengis.net/gml/3.2",
            "http://developer.sonyericsson.com/cell/1.0/",
        ] {
            assert_eq!(Space::of(value), Space::Place, "{value}");
        }
        for value in ["http://www.dji.com/drone-dji/1.0/", "http://www.parrot.com/drone-parrot/1.0/", "https://www.skydio.com/drone-skydio/1.0/", "http://ns.google.com/photos/1.0/camera/"] {
            assert_eq!(Space::of(value), Space::Maker, "{value}");
        }
        for value in ["", "http://", "http://example.com/", "http://www.w3.org/2003/", "&", "&#x110000;", "https://ns.adobe.com/tiff/1.0/"] {
            assert_eq!(Space::of(value), Space::Other, "{value}");
        }
        assert_eq!(Space::of("http://ns.adobe.com/tiff&#47;1.0/"), Space::Tiff);
    }
}
