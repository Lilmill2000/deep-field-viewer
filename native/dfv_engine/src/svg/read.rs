//! An SVG file as a tree to draw: its bytes unpacked, its text put into
//! UTF-8, and usvg's parse of that, held to what a drawing can need: a file of
//! a few kB can ask for gigabytes or for years (PHASE6_DESIGN 5.3, F7).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use libz_rs_sys as z;
use usvg::{roxmltree, ImageHrefResolver, ImageKind, Options, Resolvers, Tree};

use super::draw::{on_a_deep_stack, there_is};
use super::fonts;
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::first_look::{open_failed, read_failed};
use crate::messages;
use crate::room::{self, Room};
use crate::tiff::strips::Inflater;

/// The most text a drawing has.
const MOST_TEXT: u64 = 256 << 20;
/// Elements that any thread has the stack for, however they lie in each other
/// and use each other.
const FEW: u64 = 100;

const XLINK_SPACE: &str = "http://www.w3.org/1999/xlink";

/// The drawing in the file at `path`, and `then` of it, on a thread that has
/// room for it.
pub(super) fn tree<T: Send>(path: &Path, budget: Budget, then: impl FnOnce(Tree) -> Result<T, Error> + Send) -> Result<T, Error> {
    let mut text = text(path)?;
    let sizes = Sizes::of(&text).ok_or_else(too_much)?;
    let work = move || {
        let mut left = 4;
        let parsed = loop {
            match parse(&text, &sizes, budget) {
                Ok(tree) => break tree,
                Err(Failed(usvg::Error::ParsingFailed(e))) if left > 0 => {
                    text = mended(&text, &e).ok_or_else(|| in_words(usvg::Error::ParsingFailed(e), &text))?;
                    left -= 1;
                }
                Err(Failed(e)) => return Err(in_words(e, &text)),
                Err(NoMemory) => return Err(Error::memory(messages::NO_MEMORY_TO_READ)),
            }
        };
        drop(text);
        then(parsed)
    };
    if sizes.elements <= FEW {
        work()
    } else {
        on_a_deep_stack((sizes.elements * 2).min(usvg::DEFAULT_MAX_DEPTH as u64) as usize, work)?
    }
}

fn too_much() -> Error {
    Error::too_big(messages::SVG_TOO_MUCH).final_()
}

enum Unparsed {
    Failed(usvg::Error),
    NoMemory,
}
use Unparsed::{Failed, NoMemory};

/// What usvg makes of an element and what an unpacked entity costs, in bytes.
const ELEMENT: u64 = 1500;

/// A drawing takes milliseconds to read; one that isn't read after this and a
/// second for each MB is given up.
const LONGEST: Duration = Duration::from_secs(20);

/// What a drawing leaves open is as browsers have it: `1em` is 16.
pub fn options() -> Options {
    Options { font_size: 16.0, ..Options::default() }
}

thread_local! {
    /// The memory that the reading of the XML was promised: it can't ask by
    /// itself.
    static PROMISED: Cell<Option<Room>> = const { Cell::new(None) };
}

fn parse(text: &str, sizes: &Sizes, budget: Budget) -> Result<Tree, Unparsed> {
    if sizes.need() > budget.ram {
        return Err(NoMemory);
    }
    // (The unit of `limited` is a microsecond, or an element made. The end is
    // for what they don't count: nobody can cancel an open.)
    let units = (200_000 + sizes.letters / 2).min(budget.ram / ELEMENT);
    let end = Instant::now() + LONGEST + Duration::from_secs(sizes.letters >> 20);
    /// Once usvg asks, what it has read is there, and what it needs is asked
    /// for step by step.
    fn room(bytes: u64) -> bool {
        PROMISED.take();
        there_is(bytes).is_ok()
    }
    let fonts = fonts::System::default();
    let parsed = usvg::dfv::limited(units, end, room, || from_text(text, sizes, &options(), 0, &fonts));
    PROMISED.take();
    parsed.map_err(|_| NoMemory)?.map_err(Failed)
}

/// The tree of a text on its own or inside another one.
fn from_text(text: &str, sizes: &Sizes, options: &Options, level: u32, fonts: &fonts::System) -> Result<Tree, usvg::Error> {
    if !usvg::dfv::takes(sizes.need()) {
        return Err(usvg::Error::ElementsLimitReached);
    }
    PROMISED.set(there_is(sizes.need()).ok());
    // (The letters of a text are gathered in one go.)
    let _letters = there_is(sizes.letters * 4);
    Tree::from_str(text, options, &resolvers(level, fonts))
}

/// `read`, of a drawing in another one, which is drawn without it if it can't be read; not if
/// that was for want of memory (P6-L11).
fn had<T>(read: Result<T, Error>) -> Option<T> {
    match &read {
        Err(e) if e.kind == ErrorKind::Memory => room::leave_out(),
        Err(_) => crate::work::next_reader(),
        Ok(_) => {}
    }
    read.ok()
}

/// Fonts one by one; pictures from `data:` addresses only.
fn resolvers(level: u32, fonts: &fonts::System) -> Resolvers<'_> {
    /// Drawings inside drawings.
    const DEEPEST: u32 = 4;
    let resolve_data = move |_: &str, data: Arc<Vec<u8>>, options: &Options, _: &Resolvers| {
        // (What it is says the file, not its name for itself.)
        Some(match &data[..] {
            [0xFF, 0xD8, 0xFF, ..] => ImageKind::JPEG(data),
            [0x89, b'P', b'N', b'G', ..] => ImageKind::PNG(data),
            [b'G', b'I', b'F', b'8', ..] => ImageKind::GIF(data),
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => ImageKind::WEBP(data),
            _ if level < DEEPEST => {
                let text = had(room::copied(&data).and_then(unpacked).and_then(in_utf8))?;
                let sizes = Sizes::of(&text)?;
                if !usvg::dfv::spend(text.len() as u64 / 50) {
                    return None;
                }
                ImageKind::SVG(from_text(&text, &sizes, options, level + 1, fonts).ok()?)
            }
            _ => return None,
        })
    };
    Resolvers {
        image_href: ImageHrefResolver {
            resolve_data: Box::new(resolve_data),
            // A file or a web address: never looked at.
            resolve_string: Box::new(|_, _, _| None),
        },
        font: fonts,
    }
}

/// A drawing that lacks only the declaration of a name space (taken from a web
/// page, or edited by hand), with it; None: another fault.
fn mended(text: &str, e: &roxmltree::Error) -> Option<String> {
    let (prefix, space) = match e {
        roxmltree::Error::UnknownNamespace(prefix, _) if prefix == "xlink" => (":xlink", XLINK_SPACE),
        roxmltree::Error::UnknownNamespace(prefix, _) => (&*format!(":{prefix}"), "about:blank"),
        _ => return None,
    };
    let at = text.find("<svg")? + 4;
    if !text[at..].starts_with(|c: char| c.is_ascii_whitespace() || c == '>' || c == '/') {
        return None;
    }
    Some(format!("{} xmlns{prefix}=\"{space}\"{}", &text[..at], &text[at..]))
}

fn in_words(e: usvg::Error, text: &str) -> Error {
    match e {
        usvg::Error::InvalidSize => Error::damaged(messages::NO_PIXELS),
        usvg::Error::ElementsLimitReached => too_much(),
        usvg::Error::ParsingFailed(roxmltree::Error::NodesLimitReached | roxmltree::Error::EntityReferenceLoop(_)) => too_much(),
        // Another kind of file that has the word in it: a web page.
        _ if !text.contains("</svg") && !text.contains("/>") => Error::damaged(messages::INCOMPLETE),
        usvg::Error::ParsingFailed(roxmltree::Error::NoRootNode) => Error::unreadable(messages::NOT_A_PICTURE, Vec::<String>::new()).final_(),
        e => Error::damaged(messages::damaged_said(&e.to_string())),
    }
}

/// The file's text.
fn text(path: &Path) -> Result<String, Error> {
    let mut file = File::open(path).map_err(|e| open_failed(&e, path))?;
    let long = file.metadata().map_err(|e| open_failed(&e, path))?.len();
    if long > MOST_TEXT {
        return Err(Error::too_big(messages::svg_too_long(MOST_TEXT)).final_());
    }
    let mut data = Vec::new();
    data.try_reserve_exact(long as usize + 1).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    match (&mut file).take(MOST_TEXT).read_to_end(&mut data) {
        Ok(_) => {}
        Err(e) => match read_failed(&e, path) {
            Some(e) => return Err(e),
            None => return Err(Error::damaged(messages::INCOMPLETE)),
        },
    }
    in_utf8(unpacked(data)?)
}

/// An .svgz unpacked; other data as it is.
fn unpacked(data: Vec<u8>) -> Result<Vec<u8>, Error> {
    if !data.starts_with(b"\x1f\x8b") {
        return Ok(data);
    }
    let damaged = |said: String| Error::damaged(messages::damaged_said(&said));
    let mut stream = Inflater::with_bits(47).map_err(damaged)?;
    let (mut used, mut made) = (0, 0);
    let mut out: Vec<u8> = Vec::new();
    loop {
        if made == out.len() {
            if made as u64 >= MOST_TEXT {
                return Err(Error::too_big(messages::svg_too_long(MOST_TEXT)).final_());
            }
            let more = (data.len() * 4).max(4096).max(out.len()).min(MOST_TEXT as usize - made);
            out.try_reserve_exact(more).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
            out.resize(made + more, 0);
        }
        let before = (used, made);
        match stream.step(&data, &mut used, &mut out, &mut made) {
            z::Z_STREAM_END => break,
            z::Z_OK | z::Z_BUF_ERROR if (used, made) != before => {}
            z::Z_OK | z::Z_BUF_ERROR => return Err(Error::damaged(messages::INCOMPLETE)),
            _ => return Err(damaged(stream.msg())),
        }
        // (A drawing has no zeros; a file made to fill the memory has little else.)
        if before.1 == 0 && !out.starts_with(b"\xff\xfe") && !out.starts_with(b"\xfe\xff") && out[..made].iter().take(64).all(|&b| b == 0) {
            return Err(Error::unreadable(messages::NOT_A_PICTURE, Vec::<String>::new()).final_());
        }
    }
    out.truncate(made);
    Ok(out)
}

/// The text in UTF-8, without what may come before the XML. Text that is
/// neither UTF-8 nor UTF-16 is taken for Windows' Western letters: the drawing
/// itself is in ASCII in all the others.
fn in_utf8(data: Vec<u8>) -> Result<String, Error> {
    let units = |of: fn([u8; 2]) -> u16| {
        let units = data[2..].chunks_exact(2).map(|b| of([b[0], b[1]]));
        // (No two bytes give more than three.)
        letters(data.len() / 2 * 3, char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)))
    };
    let mut text = if data.starts_with(b"\xff\xfe") {
        units(u16::from_le_bytes)?
    } else if data.starts_with(b"\xfe\xff") {
        units(u16::from_be_bytes)?
    } else {
        match String::from_utf8(data) {
            Ok(text) => text,
            Err(e) => letters(e.as_bytes().iter().map(|&b| western(b).len_utf8()).sum(), e.as_bytes().iter().map(|&b| western(b)))?,
        }
    };
    let start = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0').len();
    text.drain(..text.len() - start);
    Ok(text)
}

/// A text of `all`, no more than `most` bytes.
fn letters(most: usize, all: impl Iterator<Item = char>) -> Result<String, Error> {
    let mut text = String::new();
    text.try_reserve_exact(most).map_err(|_| Error::memory(messages::NO_MEMORY_TO_READ))?;
    text.extend(all);
    Ok(text)
}

/// A letter of Windows-1252, which has those of ISO 8859-1.
fn western(b: u8) -> char {
    #[rustfmt::skip]
    const FROM_80: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
        '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
    ];
    match b {
        0x80..=0x9f => FROM_80[b as usize - 0x80],
        _ => b as char,
    }
}

/// How much text and how many elements there are once every entity is in its
/// place.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sizes {
    letters: u64,
    elements: u64,
    attributes: u64,
    /// The attributes of each element with each other: no name may come twice.
    pairs: u64,
    /// Entities named.
    names: u64,
}

impl Sizes {
    fn plain(text: &str) -> Sizes {
        let count = |of: u8| text.bytes().filter(|&b| b == of).count() as u64;
        // (Of an element with a thousand attributes; the others don't matter.)
        const LONG: usize = 4000;
        let attributes = |tag: &str| {
            let (mut quote, mut all) = (None, 0u64);
            for b in tag.bytes() {
                match (quote, b) {
                    (Some(q), _) if q == b => quote = None,
                    (Some(_), _) => {}
                    (None, b'"' | b'\'') => quote = Some(b),
                    (None, b'=') => all += 1,
                    (None, b'>') => break,
                    _ => {}
                }
            }
            all
        };
        let long = text.split('<').filter(|tag| tag.len() >= LONG && !tag.starts_with(['!', '?', '/']));
        Sizes {
            letters: text.len() as u64,
            elements: count(b'<'),
            attributes: count(b'='),
            pairs: long.map(|tag| attributes(tag).pow(2)).fold(0, u64::saturating_add),
            names: 0,
        }
    }

    /// The bytes its elements and attributes take, read and put into a tree:
    /// rather more than less.
    fn need(&self) -> u64 {
        self.elements * ELEMENT + self.letters * 6 + self.attributes * 400
    }

    fn add(&mut self, more: Sizes) {
        self.letters = self.letters.saturating_add(more.letters);
        self.elements = self.elements.saturating_add(more.elements);
        self.attributes = self.attributes.saturating_add(more.attributes);
        self.pairs = self.pairs.saturating_add(more.pairs);
        self.names = self.names.saturating_add(more.names);
    }

    /// None: no drawing is this big, or it has an entity in itself, or the
    /// reading of the XML would take seconds: it goes through all the entities
    /// for each that is named, through all the name spaces for each element
    /// and attribute, and through all the attributes of an element for each.
    fn of(text: &str) -> Option<Sizes> {
        let mut sizes = Sizes::plain(text);
        let mut entities = HashMap::new();
        let mut rest = text;
        while let Some(at) = rest.find("<!ENTITY") {
            rest = &rest[at + 8..];
            let mut words = rest.splitn(2, ['"', '\'']);
            let (Some(name), Some(value)) = (words.next(), words.next()) else { break };
            let quote = rest.as_bytes()[name.len()] as char;
            let Some(end) = value.find(quote) else { break };
            // (The first of two with one name counts; those kept in other files are never read.)
            if let Some(name) = name.split_ascii_whitespace().next() {
                entities.entry(name).or_insert((&value[..end], None));
            }
            rest = &value[end..];
        }
        if !entities.is_empty() {
            sizes.add(Sizes::named_in(rest, &mut entities, 0)?);
        }
        /// (About a nanosecond each. A large drawing has ten name spaces.)
        const COMPARED: u64 = 1 << 28;
        const SPACES: u64 = 16;
        let spaces: HashSet<&str> = text.split("xmlns:").skip(1).filter_map(|after| after.split(['=', ' ']).next()).collect();
        let looked_up = [
            sizes.pairs,
            sizes.names.saturating_mul(entities.len() as u64),
            (sizes.elements + sizes.attributes).saturating_mul((spaces.len() as u64).saturating_sub(SPACES)),
        ];
        (sizes.letters <= MOST_TEXT && sizes.elements <= MOST_TEXT / 8 && looked_up.iter().all(|&n| n <= COMPARED)).then_some(sizes)
    }

    /// What the entities named in `text` stand for.
    fn named_in<'a>(text: &'a str, entities: &mut HashMap<&'a str, (&'a str, Option<Sizes>)>, deep: u32) -> Option<Sizes> {
        if deep > 16 {
            return None;
        }
        let mut sizes = Sizes::default();
        for after in text.split('&').skip(1) {
            let Some((name, _)) = after.split_once(';').filter(|(name, _)| name.len() < 256) else { continue };
            let Some(&(value, known)) = entities.get(name) else { continue };
            let one = match known {
                Some(sizes) => sizes,
                None => {
                    let mut one = Sizes::plain(value);
                    one.add(Sizes::named_in(value, entities, deep + 1)?);
                    entities.insert(name, (value, Some(one)));
                    one
                }
            };
            sizes.add(one);
            sizes.names += 1;
        }
        Some(sizes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities_are_counted_where_they_are_named() {
        let head = r#"<!DOCTYPE svg [<!ENTITY a "<g/>1234"> <!ENTITY b '&a;&a;"'> <!ENTITY c SYSTEM "file:///x">]>"#;
        let text = format!("{head}<svg>&b;&a;&c;&amp;</svg>");
        let plain = Sizes::plain(&text);
        let sizes = Sizes::of(&text).unwrap();
        // b: its own 7 letters and twice the 8 of a; then a.
        assert_eq!(sizes.letters - plain.letters, 7 + 16 + 8 + "file:///x".len() as u64);
        assert_eq!(sizes.elements - plain.elements, 3);
        let mut laughs = String::from("<!DOCTYPE svg [<!ENTITY a0 \"haha\">");
        for i in 1..12 {
            laughs += &format!("<!ENTITY a{i} \"{}\">", format!("&a{};", i - 1).repeat(10));
        }
        assert_eq!(Sizes::of(&format!("{laughs}]><svg>&a11;</svg>")), None);
        assert_eq!(Sizes::of(r#"<!DOCTYPE svg [<!ENTITY a "&a;">]><svg>&a;</svg>"#), None);
    }

    /// What the reading of the XML takes the square of.
    #[test]
    fn what_is_looked_up_is_counted() {
        let many = |n: usize, one: &dyn Fn(usize) -> String| (0..n).map(one).collect::<String>();
        let attributes = |n| format!("<svg><g d='a=b' {}/>x=y</svg>", many(n, &|i| format!("a{i}='' ")));
        assert_eq!(Sizes::of(&attributes(5000)).unwrap().pairs, 5001 * 5001);
        assert_eq!(Sizes::of(&attributes(20_000)), None);
        let spaces = |n| format!("<svg {}>{}</svg>", many(n, &|i| format!("xmlns:a{i}='b' ")), "<g/>".repeat(10_000));
        assert!(Sizes::of(&spaces(500)).is_some());
        assert_eq!(Sizes::of(&spaces(20_000)), None);
        // The same one again and again is one.
        let same = format!("<svg>{}</svg>", "<g xmlns:x='b' xmlns='c'/>".repeat(100_000));
        assert!(Sizes::of(&same).is_some());
        let entities = |n| format!("<!DOCTYPE svg [{}]><svg>{}</svg>", many(n, &|i| format!("<!ENTITY e{i} 'x'>")), "&e0;".repeat(20_000));
        assert_eq!(Sizes::of(&entities(1000)).unwrap().names, 20_000);
        assert_eq!(Sizes::of(&entities(20_000)), None);
    }

    #[test]
    fn text_of_every_encoding() {
        let text = "<svg>é €</svg>";
        assert_eq!(in_utf8(format!("\u{feff}\n{text}").into_bytes()).unwrap(), text);
        let wide = |f: fn(u16) -> [u8; 2]| "\u{feff}".encode_utf16().chain(text.encode_utf16()).flat_map(f).collect::<Vec<u8>>();
        assert_eq!(in_utf8(wide(u16::to_le_bytes)).unwrap(), text);
        assert_eq!(in_utf8(wide(u16::to_be_bytes)).unwrap(), text);
        assert_eq!(in_utf8(b"<svg>\xe9 \x80</svg>".to_vec()).unwrap(), text);
    }

    #[test]
    fn a_name_space_left_out_is_put_in() {
        let bare = r##"<svg width="9" height="9"><rect id="a" width="9" height="9"/><use xlink:href="#a"/></svg>"##;
        let mut text = bare.to_string();
        let mut tries = 0;
        let tree = loop {
            match Tree::from_str(&text, &options(), &resolvers(0, &fonts::System::default())) {
                Ok(tree) => break tree,
                Err(usvg::Error::ParsingFailed(e)) => text = mended(&text, &e).unwrap(),
                Err(e) => panic!("{e}"),
            }
            tries += 1;
        };
        // (usvg itself does without the drawing's own.)
        assert_eq!((tries, tree.root().children().len()), (1, 2));
    }
}
