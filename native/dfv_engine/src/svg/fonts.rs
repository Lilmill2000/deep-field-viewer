//! Fonts for the text of an SVG, found one by one (PHASE6_DESIGN 5.3, F7).
//!
//! No font is looked at for a drawing without text: usvg asks its resolver
//! only when it lays text out. Then the names of the system's fonts are read
//! once (Windows: from the registry; elsewhere: the names of the files in the
//! usual folders), the file whose name fits is opened, and no other; one more
//! for a letter it hasn't. They stay open until the drawing is read, with what
//! was found out about them: it can have thousands of such letters.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use skrifa::raw::TableProvider;
use skrifa::{FontRef, MetadataProvider};
use usvg::{Font, FontData, FontKey, FontResolver};

use crate::error::{Error, ErrorKind};
use crate::mapped::Mapped;

/// How many font files have been opened (tests/svg.rs).
pub static OPENED: AtomicUsize = AtomicUsize::new(0);

/// usvg's way to the fonts of this system, for one drawing.
#[derive(Default)]
pub struct System(Mutex<Known>);

/// What has been found out by now.
#[derive(Default)]
struct Known {
    open: HashMap<FontKey, Option<Arc<Opened>>>,
    families: HashMap<(String, Style), Option<FontKey>>,
    /// Where letters are looked for that a family hasn't; and pictograms.
    fallbacks: HashMap<(bool, Style), Arc<[FontKey]>>,
    /// The first place in that list that has a letter; its end if none has.
    letters: HashMap<(char, Style), usize>,
}

/// A font file, and the place of the font in it.
struct Opened {
    file: Mapped,
    face: u32,
}

/// No font is this big.
const MOST: u64 = 1 << 28;

/// A font by its name: `segoeuibold`.
struct Named {
    name: String,
    file: PathBuf,
    /// Its place in a file of several; None: to be found out.
    face: Option<u32>,
}

/// What is wanted of a family.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Style {
    weight: u16,
    italic: bool,
    narrow: bool,
}

/// What a family that isn't there, or stands for another, is drawn with: the
/// first of these there is. (The names as `plain` puts them.)
#[rustfmt::skip]
const STAND_INS: &[(&str, &[&str])] = &[
    ("serif", &["timesnewroman", "times", "liberationserif", "dejavuserif", "notoserif", "freeserif"]),
    ("sansserif", &["arial", "helvetica", "liberationsans", "dejavusans", "notosans", "freesans", "roboto", "ubuntu"]),
    ("monospace", &["consolas", "couriernew", "menlo", "liberationmono", "dejavusansmono", "notosansmono", "freemono"]),
    ("cursive", &["comicsansms", "applechancery", "comicneue"]),
    ("fantasy", &["impact", "papyrus"]),
    ("systemui", &["segoeui", "sfns", "helveticaneue", "ubuntu", "cantarell"]),
    ("applesystem", &["segoeui", "sfns", "helveticaneue"]),
    ("blinkmacsystemfont", &["segoeui", "sfns", "helveticaneue"]),
    ("helvetica", &["arial", "liberationsans", "nimbussans", "freesans"]),
    ("helveticaneue", &["helvetica", "arial", "liberationsans"]),
    ("arial", &["liberationsans", "helvetica", "arimo"]),
    ("times", &["timesnewroman", "liberationserif", "nimbusroman"]),
    ("timesnewroman", &["liberationserif", "times", "tinos"]),
    ("courier", &["couriernew", "liberationmono", "nimbusmonops"]),
    ("couriernew", &["liberationmono", "courier", "cousine"]),
    ("verdana", &["dejavusans"]),
    ("calibri", &["carlito"]),
    ("cambria", &["caladea"]),
    ("georgia", &["gelasio"]),
];

/// Where a letter is looked for that the family hasn't, in this order.
#[rustfmt::skip]
const FALLBACKS: &[&str] = if cfg!(windows) {
    &[
        "segoeui", "segoeuisymbol", "segoeuiemoji", "microsoftyahei", "yugothic", "msgothic", "malgungothic",
        "microsoftjhenghei", "nirmalaui", "leelawadeeui", "tahoma", "ebrima", "gadugi", "myanmartext", "microsofthimalaya",
        "mongolianbaiti", "microsoftyibaiti", "javanesetext", "microsoftnewtailue", "microsofttaile", "microsoftphagspa",
        "sylfaen", "segoeuihistoric", "cambriamath", "simsun", "simsunextb", "mingliuextb", "arialunicodems", "arial",
    ]
} else if cfg!(target_os = "macos") {
    &[
        "helvetica", "applesymbols", "applecoloremoji", "pingfang", "hiraginosansgb", "stheiti", "applesdgothicneo",
        "geezapro", "sfarabic", "sfhebrew", "kohinoor", "thonburi", "arialunicode", "notosans", "symbol", "lastresort",
    ]
} else {
    &[
        "dejavusans", "notosans", "notosanssymbols", "notosanssymbols2", "notocoloremoji", "notosanscjk", "notosanscjksc",
        "sourcehansans", "wqymicrohei", "wqyzenhei", "droidsansfallback", "droidsansfallbackfull", "notosansarabic",
        "notosanshebrew", "notosansdevanagari", "notosansthai", "freesans", "freeserif", "unifont", "symbola",
    ]
};
const EMOJI: &[&str] = &["segoeuiemoji", "applecoloremoji", "notocoloremoji"];

impl System {
    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl FontResolver for System {
    fn select_font(&self, font: &Font) -> Option<FontKey> {
        let style = style_of(font);
        let families = &mut self.known().families;
        let mut font_of = |family| *families.entry((family, style)).or_insert_with_key(|(family, style)| found(family, *style));
        let wanted = font.families().iter().map(|f| plain(&f.to_string()));
        wanted.chain(["serif".into(), "sansserif".into()]).find_map(&mut font_of).or_else(any)
    }

    fn select_fallback(&self, c: char, font: &Font, used: &[FontKey]) -> Option<FontKey> {
        self.known().fallback(c, style_of(font), used)
    }

    fn load(&self, key: FontKey) -> Option<FontData> {
        let opened = self.known().open(key)?;
        let face = opened.face;
        Some(FontData::new(Bytes(opened), face))
    }
}

impl Known {
    fn fallback(&mut self, c: char, style: Style, used: &[FontKey]) -> Option<FontKey> {
        let pictogram = is_pictogram(c);
        let fonts = self.fallbacks.entry((pictogram, style)).or_insert_with(|| {
            let first = if pictogram { EMOJI } else { &[] };
            first.iter().chain(FALLBACKS).filter_map(|family| best(family, style)).collect()
        });
        let fonts = fonts.clone();
        let first = self.letters.get(&(c, style)).copied().unwrap_or_else(|| {
            let first = fonts.iter().position(|key| self.has(*key, c)).unwrap_or(fonts.len());
            self.letters.insert((c, style), first);
            first
        });
        fonts[first..].iter().copied().find(|key| !used.contains(key) && self.has(*key, c))
    }

    fn has(&mut self, key: FontKey, c: char) -> bool {
        let Some(opened) = self.open(key) else { return false };
        FontRef::from_index(opened.file.bytes(), opened.face).is_ok_and(|font| font.charmap().map(c).is_some())
    }

    fn open(&mut self, key: FontKey) -> Option<Arc<Opened>> {
        self.open.entry(key).or_insert_with(|| Opened::new(key).map(Arc::new)).clone()
    }
}

impl Opened {
    fn new(key: FontKey) -> Option<Opened> {
        let named = list().get(key.0 as u32 as usize)?;
        let file = there(Mapped::open_font(&named.file, MOST))?;
        OPENED.fetch_add(1, Ordering::Relaxed);
        let face = named.face.unwrap_or_else(|| face_in(file.bytes(), key.0 & BOLD != 0, key.0 & ITALIC != 0));
        Some(Opened { file, face })
    }
}

/// A font's file, if it can be opened. One there was no memory for isn't missing: in another font
/// the text would be another picture (P6-L11).
fn there(file: Result<Mapped, Error>) -> Option<Mapped> {
    match &file {
        Err(e) if e.kind == ErrorKind::Memory => refused(),
        Err(_) => crate::work::next_reader(),
        Ok(_) => {}
    }
    file.ok()
}

/// No memory for something of a font. The page of a PDF ends here, before it is remembered that
/// there is none; what comes of a drawing isn't used.
fn refused() {
    hayro::hayro_syntax::dfv::refused();
    crate::room::leave_out();
}

/// A font of this system for a PDF that names it and doesn't hold it (`pdf/`):
/// `Calibri-BoldItalic`, `Arial,Bold`, `TimesNewRomanPSMT`; `bold` or `italic` if the PDF
/// says so elsewhere.
pub(crate) fn by_name(name: &str, bold: bool, italic: bool) -> Option<ForPdf> {
    let name = plain(name);
    let ends = name.char_indices().map(|(i, _)| i).skip(1).chain([name.len()]);
    let styled = |s: Style| Style { weight: if bold { s.weight.max(700) } else { s.weight }, italic: s.italic || italic, ..s };
    #[cfg(windows)]
    if let Some(font) = usual(&name, styled) {
        return Some(font);
    }
    ends.filter_map(|end| Some((&name[..end], styled(words(&name[end..])?)))).find_map(|(family, style)| best(family, style)).and_then(for_pdf)
}

/// The fonts that PDFs name most and every Windows has, by the files they are in: the names
/// of all fonts aren't read for them (3 ms, once).
#[cfg(windows)]
fn usual(name: &str, styled: impl Fn(Style) -> Style) -> Option<ForPdf> {
    const USUAL: [(&str, &str); 3] = [("arial", "arial"), ("timesnewroman", "times"), ("couriernew", "cour")];
    let (rest, file) = USUAL.iter().find_map(|(family, file)| Some((name.strip_prefix(family)?, file)))?;
    let end = match styled(words(rest)?) {
        Style { weight: 400, italic: false, narrow: false } => "",
        Style { weight: 700, italic: false, narrow: false } => "bd",
        Style { weight: 400, italic: true, narrow: false } => "i",
        Style { weight: 700, italic: true, narrow: false } => "bi",
        _ => return None,
    };
    let file = there(Mapped::open(&fonts_folder().join(format!("{file}{end}.ttf")), MOST, "font"))?;
    OPENED.fetch_add(1, Ordering::Relaxed);
    Some((Arc::new(Bytes(Arc::new(Opened { file, face: 0 }))), 0))
}

/// A font of this system with `letter` in it: of one of the `families`, or of what stands
/// in for them, or any.
pub(crate) fn with_letter(families: &[&str], letter: char, bold: bool, italic: bool) -> Option<ForPdf> {
    let style = Style { weight: if bold { 700 } else { 400 }, italic, narrow: false };
    let mut known = Known::default();
    let named = families.iter().filter_map(|family| found(family, style)).find(|key| known.has(*key, letter));
    named.or_else(|| known.fallback(letter, style, &[])).and_then(for_pdf)
}

/// A font file and the place of the font in it, as hayro takes them.
pub(crate) type ForPdf = (Arc<dyn AsRef<[u8]> + Send + Sync>, u32);

fn for_pdf(key: FontKey) -> Option<ForPdf> {
    let opened = Arc::new(Opened::new(key)?);
    let face = opened.face;
    Some((Arc::new(Bytes(opened)), face))
}

/// What is shown as a picture in colours, not as a letter (Unicode's
/// Emoji_Presentation, and all that lies where most of them do).
#[rustfmt::skip]
fn is_pictogram(c: char) -> bool {
    matches!(c,
        '\u{1F000}'.. | '\u{231A}'..='\u{231B}' | '\u{23E9}'..='\u{23EC}' | '\u{23F0}' | '\u{23F3}' | '\u{25FD}'..='\u{25FE}'
        | '\u{2614}'..='\u{2615}' | '\u{2648}'..='\u{2653}' | '\u{267F}' | '\u{2693}' | '\u{26A1}' | '\u{26AA}'..='\u{26AB}'
        | '\u{26BD}'..='\u{26BE}' | '\u{26C4}'..='\u{26C5}' | '\u{26CE}' | '\u{26D4}' | '\u{26EA}' | '\u{26F2}'..='\u{26F3}'
        | '\u{26F5}' | '\u{26FA}' | '\u{26FD}' | '\u{2705}' | '\u{270A}'..='\u{270B}' | '\u{2728}' | '\u{274C}' | '\u{274E}'
        | '\u{2753}'..='\u{2755}' | '\u{2757}' | '\u{2795}'..='\u{2797}' | '\u{27B0}' | '\u{27BF}' | '\u{2B1B}'..='\u{2B1C}'
        | '\u{2B50}' | '\u{2B55}')
}

struct Bytes(Arc<Opened>);

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self.0.file.bytes()
    }
}

fn style_of(font: &Font) -> Style {
    use usvg::{FontStretch, FontStyle};
    Style {
        weight: font.weight(),
        italic: font.style() != FontStyle::Normal,
        narrow: matches!(
            font.stretch(),
            FontStretch::UltraCondensed | FontStretch::ExtraCondensed | FontStretch::Condensed | FontStretch::SemiCondensed
        ),
    }
}

/// A name without its spaces, hyphens and capitals.
fn plain(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The font of a family, or of what stands in for it.
fn found(family: &str, style: Style) -> Option<FontKey> {
    let others = STAND_INS.iter().find(|(name, _)| *name == family).map_or(&[][..], |(_, others)| others);
    best(family, style).or_else(|| others.iter().find_map(|family| best(family, style)))
}

/// The font of a family that is nearest to a style, as CSS has it.
fn best(family: &str, style: Style) -> Option<FontKey> {
    if family.is_empty() {
        return None;
    }
    let fonts = list().iter().enumerate();
    let of_family = fonts.filter_map(|(i, f)| Some((i, words(f.name.strip_prefix(family)?)?, f.name.len())));
    let (i, is, _) = of_family.min_by_key(|(_, is, long)| (is.narrow != style.narrow, is.italic != style.italic, far(is.weight, style.weight), *long))?;
    let mut key = i as u64;
    if list()[i].face.is_none() {
        key |= if style.weight >= 600 && is.weight < 600 { BOLD } else { 0 } | if style.italic && !is.italic { ITALIC } else { 0 };
    }
    Some(FontKey(key))
}

/// In a key: the font of a file of several that is bold, or italic.
const BOLD: u64 = 1 << 32;
const ITALIC: u64 = 1 << 33;

/// How far a weight is from the one wanted (CSS Fonts 4, 5.2).
fn far(is: u16, wanted: u16) -> (u8, u16) {
    let off = is.abs_diff(wanted);
    let near = match wanted {
        ..400 => is <= wanted,
        400..=500 => return (if (wanted..=500).contains(&is) { 0 } else { 1 + (is > 500) as u8 }, off),
        _ => is >= wanted,
    };
    (!near as u8, off)
}

/// The style the rest of a font's name says; None: it is of another family.
fn words(mut rest: &str) -> Option<Style> {
    const WEIGHTS: &[(&str, u16)] = &[
        ("extralight", 200), ("ultralight", 200), ("thin", 100), ("semilight", 350), ("demilight", 350), ("light", 300),
        ("regular", 400), ("normal", 400), ("roman", 400), ("book", 400), ("medium", 500), ("semibold", 600),
        ("demibold", 600), ("extrabold", 800), ("ultrabold", 800), ("bold", 700), ("black", 900), ("heavy", 900),
    ];
    let mut style = Style { weight: 400, italic: false, narrow: false };
    'words: while !rest.is_empty() {
        for (word, weight) in WEIGHTS {
            if let Some(more) = rest.strip_prefix(word) {
                (style.weight, rest) = (*weight, more);
                continue 'words;
            }
        }
        for word in ["italic", "oblique"] {
            if let Some(more) = rest.strip_prefix(word) {
                (style.italic, rest) = (true, more);
                continue 'words;
            }
        }
        for word in ["condensed", "narrow"] {
            if let Some(more) = rest.strip_prefix(word) {
                (style.narrow, rest) = (true, more);
                continue 'words;
            }
        }
        for word in ["mt", "ps", "vf", "variablefont", "wght"] {
            if let Some(more) = rest.strip_prefix(word) {
                rest = more;
                continue 'words;
            }
        }
        return None;
    }
    Some(style)
}

/// Any font at all, before a text is left out.
fn any() -> Option<FontKey> {
    (!list().is_empty()).then_some(FontKey(0))
}

/// The place of the bold or italic font in a file of several.
fn face_in(data: &[u8], bold: bool, italic: bool) -> u32 {
    let fits = |font: FontRef| {
        // (OS/2's fsSelection: bit 0 italic, bit 5 bold.)
        let flags = font.os2().map_or(0, |os2| os2.fs_selection().bits());
        (flags & 1 != 0, flags & 32 != 0) == (italic, bold)
    };
    FontRef::fonts(data).position(|font| font.is_ok_and(fits)).unwrap_or(0) as u32
}

/// The names of the fonts there are, read once.
fn list() -> &'static [Named] {
    static LIST: OnceLock<Vec<Named>> = OnceLock::new();
    if let Some(list) = LIST.get() {
        return list;
    }
    match read_list() {
        Some(list) => LIST.get_or_init(|| list),
        // (Not kept, or no text would have its font until the program ends.)
        None => {
            refused();
            &[]
        }
    }
}

fn is_font(file: &std::path::Path) -> bool {
    let ext = file.extension().and_then(|e| e.to_str()).unwrap_or_default();
    ["ttf", "ttc", "otf", "otc"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

#[cfg(windows)]
fn fonts_folder() -> PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("Fonts")
}

/// `Cambria & Cambria Math (TrueType)` = `cambria.ttc`, of this PC and of
/// this user. None: there is no memory for them.
#[cfg(windows)]
fn read_list() -> Option<Vec<Named>> {
    let folder = fonts_folder();
    let mut fonts = Vec::new();
    for (name, file) in crate::small::wic::registry_values(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts")? {
        let file = folder.join(file); // (An absolute path stays itself.)
        if !is_font(&file) {
            continue;
        }
        let name = name.rsplit_once(" (").map_or(name.as_str(), |(name, _)| name);
        for (i, name) in name.split(" & ").enumerate() {
            fonts.push(Named { name: plain(name), file: file.clone(), face: Some(i as u32) });
        }
    }
    Some(fonts)
}

/// `LiberationSans-BoldItalic.ttf`, `Arial Bold.ttf`.
#[cfg(not(windows))]
fn read_list() -> Option<Vec<Named>> {
    /// Folders in folders, and files, that are looked through.
    const DEEP: usize = 6;
    const MOST: usize = 20_000;
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let folders = if cfg!(target_os = "macos") {
        vec![PathBuf::from("/System/Library/Fonts"), "/Library/Fonts".into(), home.join("Library/Fonts")]
    } else {
        vec![PathBuf::from("/usr/share/fonts"), "/usr/local/share/fonts".into(), home.join(".local/share/fonts"), home.join(".fonts")]
    };
    let mut fonts = Vec::new();
    let mut folders: Vec<(PathBuf, usize)> = folders.into_iter().map(|f| (f, 0)).collect();
    while let Some((folder, deep)) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if is_font(&path) {
                let name = plain(&path.file_stem().unwrap_or_default().to_string_lossy());
                // (macOS' own for what no font has: a frame for every character there is,
                // none of them a letter. With it nothing would ever be missing.)
                if name.starts_with("lastresort") {
                    continue;
                }
                let several = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ttc") || e.eq_ignore_ascii_case("otc"));
                fonts.push(Named { name, file: path, face: (!several).then_some(0) });
            } else if deep < DEEP && entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push((path, deep + 1));
            }
            if fonts.len() >= MOST {
                return Some(fonts);
            }
        }
    }
    fonts.sort_by(|a, b| a.file.cmp(&b.file));
    Some(fonts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rest_of_a_name_is_its_style() {
        let style = |weight, italic, narrow| Some(Style { weight, italic, narrow });
        assert_eq!(words(""), style(400, false, false));
        assert_eq!(words("bold"), style(700, false, false));
        assert_eq!(words("semibolditalic"), style(600, true, false));
        assert_eq!(words("narrowbold"), style(700, false, true));
        assert_eq!(words("mtextra"), None);
        assert_eq!(words("symbol"), None);
        assert_eq!(plain("Segoe UI-Bold"), "segoeuibold");
        assert_eq!(plain("\"MS Gothic\""), "msgothic");
    }

    #[test]
    fn the_nearest_weight_is_css() {
        let nearest = |wanted, there: &[u16]| *there.iter().min_by_key(|w| far(**w, wanted)).unwrap();
        assert_eq!(nearest(400, &[300, 500, 700]), 500);
        assert_eq!(nearest(400, &[300, 700]), 300);
        assert_eq!(nearest(500, &[400, 600]), 400);
        assert_eq!(nearest(600, &[400, 700, 900]), 700);
        assert_eq!(nearest(900, &[400, 700]), 700);
        assert_eq!(nearest(300, &[400, 200]), 200);
        assert_eq!(nearest(100, &[400, 300]), 300);
    }

    /// A page of a PDF ends where a font can't be opened for want of memory, and goes on
    /// without one that is damaged.
    #[test]
    fn a_font_without_memory_is_not_missing() {
        use hayro::hayro_syntax::dfv::{limited, Ended, Limits};
        let on_a_page = |e: Error| {
            let limits = Limits { stop: Box::new(|| false), room: |_| true, asks: |_| {}, kept: 1 << 20 };
            limited(limits, || there(Err(e)).is_none())
        };
        assert_eq!(on_a_page(Error::memory("")), Err(Ended::NoRoom));
        assert_eq!(on_a_page(Error::damaged("")), Ok(true));
    }

    #[cfg(windows)]
    #[test]
    fn the_fonts_of_windows() {
        let normal = Style { weight: 400, italic: false, narrow: false };
        let file = |family: &str, style| {
            let key = found(family, style).unwrap_or_else(|| panic!("no {family}"));
            let named = &list()[key.0 as usize];
            (named.file.file_name().unwrap().to_string_lossy().to_lowercase(), named.face.unwrap())
        };
        assert_eq!(file("arial", normal), ("arial.ttf".into(), 0));
        assert_eq!(file("sansserif", Style { weight: 700, ..normal }), ("arialbd.ttf".into(), 0));
        assert_eq!(file("arial", Style { weight: 900, ..normal }), ("ariblk.ttf".into(), 0));
        assert_eq!(file("timesnewroman", Style { italic: true, ..normal }), ("timesi.ttf".into(), 0));
        assert_eq!(file("cambriamath", normal), ("cambria.ttc".into(), 1));
        assert_eq!(file("segoeui", Style { weight: 600, italic: true, ..normal }), ("seguisbi.ttf".into(), 0));
        assert!(found("nosuchfamily", normal).is_none());
        // Those opened without the list are the list's.
        for name in ["arial", "arialmt", "arialboldmt", "timesnewromanpsitalicmt", "couriernewpsbolditalicmt"] {
            let Some((font, 0)) = usual(name, |s| s) else { panic!("no {name}") };
            let end = (1..=name.len()).find(|end| words(&name[*end..]).is_some()).unwrap();
            let (same, 0) = for_pdf(best(&name[..end], words(&name[end..]).unwrap()).unwrap()).unwrap() else { panic!("{name}") };
            assert!(font.as_ref().as_ref() == same.as_ref().as_ref(), "{name}");
        }
        assert!(usual("arialblack", |s| s).is_none() && usual("arialnarrow", |s| s).is_none());
        // A letter Arial hasn't.
        let arial = found("arial", normal).unwrap();
        let mut known = Known::default();
        for (c, file) in [('\u{4e2d}', "msyh.ttc"), ('\u{1F600}', "seguiemj.ttf"), ('\u{2705}', "seguiemj.ttf"), ('\u{2713}', "seguisym.ttf")] {
            assert!(!known.has(arial, c));
            let key = known.fallback(c, normal, &[arial]).unwrap();
            let named = &list()[key.0 as usize];
            assert!(named.file.to_string_lossy().to_lowercase().ends_with(file), "{c}: {}", named.file.display());
            // The next one that has it, and asked again the first.
            let next = known.fallback(c, normal, &[arial, key]);
            assert!(next.is_none_or(|next| next != key && known.has(next, c)));
            assert_eq!(known.fallback(c, normal, &[arial]), Some(key));
        }
        assert_eq!(known.fallback('\u{F0000}', normal, &[arial]), None);
    }
}
