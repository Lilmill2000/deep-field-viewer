use crate::GlyphId;
use crate::ProgramLoader;
use crate::generated::{glyph_names, metrics, standard, symbol, zapf_dings};
use crate::program::{CmapPlatform, FontProgram, ProgramKind};
use crate::true_type::{Width, read_encoding, read_widths};
use crate::{
    Encoding, FallbackFontQuery, FontQuery, glyph_name_to_unicode, normalized_glyph_name, stretch_factor,
    strip_subset_prefix,
};
use hayro_cmap::BfString;
use hayro_syntax::object::Dict;
use hayro_syntax::object::Name;
use hayro_syntax::object::dict::keys::{BASE_FONT, FONT_DESC, FONT_WEIGHT, ITALIC_ANGLE};
use rustc_hash::FxHashMap;

/// The 14 standard fonts of PDF.
#[derive(Copy, Clone, Debug, Hash)]
pub enum StandardFont {
    /// Helvetica.
    Helvetica,
    /// Helvetica Bold.
    HelveticaBold,
    /// Helvetica Oblique.
    HelveticaOblique,
    /// Helvetica Bold Oblique.
    HelveticaBoldOblique,
    /// Courier.
    Courier,
    /// Courier Bold.
    CourierBold,
    /// Courier Oblique.
    CourierOblique,
    /// Courier Bold Oblique.
    CourierBoldOblique,
    /// Times Roman.
    TimesRoman,
    /// Times Bold.
    TimesBold,
    /// Times Italic.
    TimesItalic,
    /// Times Bold Italic.
    TimesBoldItalic,
    /// Zapf Dingbats.
    ZapfDingBats,
    /// Symbol.
    Symbol,
}

impl StandardFont {
    /// Return the PostScript name of the font.
    pub fn postscript_name(&self) -> &'static str {
        match self {
            Self::Helvetica => "Helvetica",
            Self::HelveticaBold => "Helvetica-Bold",
            Self::HelveticaOblique => "Helvetica-Oblique",
            Self::HelveticaBoldOblique => "Helvetica-BoldOblique",
            Self::Courier => "Courier",
            Self::CourierBold => "Courier-Bold",
            Self::CourierOblique => "Courier-Oblique",
            Self::CourierBoldOblique => "Courier-BoldOblique",
            Self::TimesRoman => "Times-Roman",
            Self::TimesBold => "Times-Bold",
            Self::TimesItalic => "Times-Italic",
            Self::TimesBoldItalic => "Times-BoldItalic",
            Self::ZapfDingBats => "ZapfDingbats",
            Self::Symbol => "Symbol",
        }
    }

    /// Return the embedded substitute font data and its collection index for the standard font.
    #[cfg(feature = "embed-fonts")]
    pub fn get_font_data(&self) -> (crate::FontData, u32) {
        use std::sync::Arc;

        let data = match self {
            Self::Helvetica => &include_bytes!("../assets/FoxitSans.pfb")[..],
            Self::HelveticaBold => &include_bytes!("../assets/FoxitSansBold.pfb")[..],
            Self::HelveticaOblique => &include_bytes!("../assets/FoxitSansItalic.pfb")[..],
            Self::HelveticaBoldOblique => &include_bytes!("../assets/FoxitSansBoldItalic.pfb")[..],
            Self::Courier => &include_bytes!("../assets/FoxitFixed.pfb")[..],
            Self::CourierBold => &include_bytes!("../assets/FoxitFixedBold.pfb")[..],
            Self::CourierOblique => &include_bytes!("../assets/FoxitFixedItalic.pfb")[..],
            Self::CourierBoldOblique => &include_bytes!("../assets/FoxitFixedBoldItalic.pfb")[..],
            Self::TimesRoman => &include_bytes!("../assets/FoxitSerif.pfb")[..],
            Self::TimesBold => &include_bytes!("../assets/FoxitSerifBold.pfb")[..],
            Self::TimesItalic => &include_bytes!("../assets/FoxitSerifItalic.pfb")[..],
            Self::TimesBoldItalic => &include_bytes!("../assets/FoxitSerifBoldItalic.pfb")[..],
            Self::ZapfDingBats => &include_bytes!("../assets/FoxitDingbats.pfb")[..],
            Self::Symbol => {
                include_bytes!("../assets/FoxitSymbol.pfb")
            }
        };

        (Arc::new(data), 0)
    }

    pub(crate) fn code_to_name(&self, code: u8) -> Option<&'static str> {
        match self {
            Self::Symbol => symbol::get(code),
            Self::ZapfDingBats => zapf_dings::get(code),
            _ => standard::get(code),
        }
    }

    pub(crate) fn get_width(&self, mut name: &str) -> Option<f32> {
        // <https://github.com/apache/pdfbox/blob/129aafe26548c1ff935af9c55cb40a996186c35f/pdfbox/src/main/java/org/apache/pdfbox/pdmodel/font/PDSimpleFont.java#L340>
        if name == ".notdef" {
            return Some(250.0);
        }

        name = normalized_glyph_name(name);

        match self {
            Self::Helvetica => metrics::HELVETICA.get(name).copied(),
            Self::HelveticaBold => metrics::HELVETICA_BOLD.get(name).copied(),
            Self::HelveticaOblique => metrics::HELVETICA_OBLIQUE.get(name).copied(),
            Self::HelveticaBoldOblique => metrics::HELVETICA_BOLD_OBLIQUE.get(name).copied(),
            Self::Courier => metrics::COURIER.get(name).copied(),
            Self::CourierBold => metrics::COURIER_BOLD.get(name).copied(),
            Self::CourierOblique => metrics::COURIER_OBLIQUE.get(name).copied(),
            Self::CourierBoldOblique => metrics::COURIER_BOLD_OBLIQUE.get(name).copied(),
            Self::TimesRoman => metrics::TIMES_ROMAN.get(name).copied(),
            Self::TimesBold => metrics::TIMES_BOLD.get(name).copied(),
            Self::TimesItalic => metrics::TIMES_ITALIC.get(name).copied(),
            Self::TimesBoldItalic => metrics::TIMES_BOLD_ITALIC.get(name).copied(),
            Self::ZapfDingBats => metrics::ZAPF_DING_BATS.get(name).copied(),
            Self::Symbol => metrics::SYMBOL.get(name).copied(),
        }
    }

    pub(crate) fn is_bold(&self) -> bool {
        matches!(
            self,
            Self::HelveticaBold
                | Self::HelveticaBoldOblique
                | Self::CourierBold
                | Self::CourierBoldOblique
                | Self::TimesBold
                | Self::TimesBoldItalic
        )
    }

    pub(crate) fn is_italic(&self) -> bool {
        matches!(
            self,
            Self::HelveticaOblique
                | Self::HelveticaBoldOblique
                | Self::CourierOblique
                | Self::CourierBoldOblique
                | Self::TimesItalic
                | Self::TimesBoldItalic
        )
    }

    pub(crate) fn is_serif(&self) -> bool {
        matches!(
            self,
            Self::TimesRoman | Self::TimesBold | Self::TimesItalic | Self::TimesBoldItalic
        )
    }

    pub(crate) fn is_monospace(&self) -> bool {
        matches!(
            self,
            Self::Courier | Self::CourierBold | Self::CourierOblique | Self::CourierBoldOblique
        )
    }
}

#[derive(Debug)]
pub(crate) struct StandardKind {
    base_font: StandardFont,
    pub(crate) program: FontProgram,
    encoding: Encoding,
    widths: Vec<Width>,
    missing_width: f32,
    fallback: bool,
    code_to_glyph: Box<[GlyphId; 256]>,
    encodings: FxHashMap<u8, String>,
    /// DFV CHANGE: it has pictures for letters, and nothing there has them.
    pictures: bool,
}

impl StandardKind {
    /// DFV CHANGE (was `new`, and the fallback of both callers): the font of this name, else
    /// the nearest of the 14 standard ones, else one that has its letters.
    pub(crate) fn new(dict: &Dict<'_>, loader: &ProgramLoader<'_>) -> Option<Self> {
        let descriptor = dict.get::<Dict<'_>>(FONT_DESC).unwrap_or_default();
        let query = FallbackFontQuery::new(dict, &descriptor);
        let (base_font, fallback) = select_standard_font(dict, &descriptor)
            .map(|(font, kind)| (font, kind != StandardMatch::Exact))
            .unwrap_or_else(|| (query.pick_standard_font(), true));
        let of = |letter| {
            let program = loader.resolve(&FontQuery::Named(query.clone(), letter))?;
            (program.kind() == ProgramKind::Sfnt).then_some(program)
        };

        let named = if is_standard_name(&query) { None } else { of(None) };
        let mut font = match named {
            Some(program) => Self::new_with_program(dict, base_font, true, program)?,
            None => Self::new_with_standard(dict, base_font, fallback, loader)?,
        };
        if font.program.kind() != ProgramKind::Sfnt && has_pictures(&query) {
            font.pictures = true;
            font.code_to_glyph = Box::new([GlyphId::NOTDEF; 256]);
            return Some(font);
        }

        if let (missing @ 1.., Some(letter)) = font.missing()
            && let Some(program) = of(Some(letter))
        {
            let other = Self::new_with_program(dict, base_font, true, program)?;
            if other.missing().0 < missing {
                return Some(other);
            }
        }

        Some(font)
    }

    /// How many of the letters that the file names itself aren't in the font, and the first.
    fn missing(&self) -> (usize, Option<char>) {
        let mut codes = self
            .encodings
            .keys()
            .copied()
            .filter(|code| self.lacks(*code))
            .collect::<Vec<_>>();
        codes.sort_unstable();
        let letter = |code: &u8| match self.char_code_to_unicode(*code) {
            Some(BfString::Char(c)) => Some(c),
            _ => None,
        };

        (codes.len(), codes.iter().find_map(letter))
    }

    pub(crate) fn lacks(&self, code: u8) -> bool {
        self.map_code(code) == GlyphId::NOTDEF
            && (self.pictures
                || match self.char_code_to_unicode(code) {
                    Some(BfString::Char(c)) => is_seen(c),
                    Some(BfString::String(s)) => s.chars().any(is_seen),
                    None => false,
                })
    }

    pub(crate) fn new_with_standard(
        dict: &Dict<'_>,
        base_font: StandardFont,
        fallback: bool,
        loader: &ProgramLoader<'_>,
    ) -> Option<Self> {
        let program = loader.resolve(&FontQuery::Standard(base_font))?;

        Self::new_with_program(dict, base_font, fallback, program)
    }

    fn new_with_program(
        dict: &Dict<'_>,
        base_font: StandardFont,
        fallback: bool,
        program: FontProgram,
    ) -> Option<Self> {
        let descriptor = dict.get::<Dict<'_>>(FONT_DESC).unwrap_or_default();
        let (widths, missing_width) = read_widths(dict, &descriptor)?;

        let (mut encoding, encoding_map) = read_encoding(dict);

        // See PDFJS-16464: Ignore encodings for non-embedded Type1 symbol fonts.
        if matches!(base_font, StandardFont::Symbol | StandardFont::ZapfDingBats) {
            encoding = Encoding::BuiltIn;
        }

        let mut kind = Self {
            base_font,
            program,
            widths,
            missing_width,
            encodings: encoding_map,
            code_to_glyph: Box::new([GlyphId::NOTDEF; 256]),
            fallback,
            encoding,
            pictures: false,
        };
        // DFV CHANGE: a font for Windows can have its letters by other numbers.
        kind.code_to_glyph = Box::new(if kind.program.kind() == ProgramKind::Sfnt {
            kind.sfnt_glyphs()
        } else {
            std::array::from_fn(|code| kind.lookup_glyph(code as u8))
        });

        Some(kind)
    }

    fn code_to_ps_name(&self, code: u8) -> Option<&str> {
        let bf = self.base_font;

        self.encodings
            .get(&code)
            .map(String::as_str)
            .or_else(|| match self.encoding {
                Encoding::BuiltIn => bf.code_to_name(code),
                _ => self.encoding.map_code(code),
            })
    }

    pub(crate) fn map_code(&self, code: u8) -> GlyphId {
        self.code_to_glyph[code as usize]
    }

    /// DFV CHANGE: the glyphs of a font that isn't one of ours.
    fn sfnt_glyphs(&self) -> [GlyphId; 256] {
        let subtables = self.program.cmap_subtables();
        let is_symbol = |platform, id| platform == CmapPlatform::Windows && id == 0;
        let symbol = subtables
            .iter()
            .find(|t| is_symbol(t.platform(), t.encoding_id()))
            .filter(|_| {
                !subtables.iter().any(|t| {
                    t.platform() == CmapPlatform::Unicode
                        || t.platform() == CmapPlatform::Windows && t.encoding_id() != 0
                })
            });
        std::array::from_fn(|code| {
            // (Wingdings: whatever encoding the file says, the code is the picture's.)
            let picture = symbol.and_then(|t| {
                [0xF000, 0, 0xF100, 0xF200]
                    .iter()
                    .filter_map(|offset| t.map(code as u32 + offset))
                    .find(|glyph| *glyph != GlyphId::NOTDEF)
            });
            let named = || {
                let letter = match self.char_code_to_unicode(code as u8)? {
                    BfString::Char(c) => self.program.cmap_glyph(c),
                    BfString::String(_) => None,
                };
                let name = self.code_to_ps_name(code as u8)?;
                letter
                    .filter(|glyph| *glyph != GlyphId::NOTDEF)
                    .or_else(|| self.program.glyph_by_name(name))
            };

            picture.or_else(named).unwrap_or(GlyphId::NOTDEF)
        })
    }

    fn lookup_glyph(&self, code: u8) -> GlyphId {
        self.code_to_ps_name(code)
            .and_then(|c| {
                self.program
                    .glyph_by_name(c)
                    .or_else(|| {
                        glyph_names::get(c)
                            .and_then(|c| c.chars().next())
                            .and_then(|c| self.program.cmap_glyph(c))
                    })
                    .or_else(|| self.program.glyph_by_name(normalized_glyph_name(c)))
            })
            .unwrap_or(GlyphId::NOTDEF)
    }

    pub(crate) fn glyph_stretch(&self, glyph: GlyphId, code: u8) -> f64 {
        let Some(actual_width) = self.program.advance_width(glyph).or_else(|| {
            self.code_to_ps_name(code)
                .and_then(|name| self.base_font.get_width(name))
        }) else {
            return 1.0;
        };

        // Viewers ignore `Widths` for recognised standard fonts, so only substitutes use it.
        let expected_width = if self.fallback {
            match self.widths.get(code as usize).copied() {
                Some(Width::Value(w)) => w,
                _ => return 1.0,
            }
        } else if let Some(w) = self
            .code_to_ps_name(code)
            .and_then(|name| self.base_font.get_width(name))
        {
            w
        } else {
            return 1.0;
        };

        let factor = stretch_factor(expected_width, actual_width);
        // DFV CHANGE: a font of the system is only made narrower, as pdfium does.
        if self.program.kind() == ProgramKind::Sfnt {
            return factor.min(1.0);
        }

        factor
    }

    pub(crate) fn glyph_width(&self, code: u8) -> Option<f32> {
        match self.widths.get(code as usize).copied() {
            Some(Width::Value(w)) => Some(w),
            Some(Width::Missing) => Some(self.missing_width),
            // DFV CHANGE: (a font of its own has its own widths.)
            None if self.program.kind() == ProgramKind::Sfnt => {
                self.program.advance_width(self.map_code(code))
            }
            None => self
                .code_to_ps_name(code)
                .and_then(|c| self.base_font.get_width(c)),
        }
    }

    pub(crate) fn char_code_to_unicode(&self, code: u8) -> Option<BfString> {
        let is_zapf_dingbats = matches!(self.base_font, StandardFont::ZapfDingBats);
        self.code_to_ps_name(code)
            .and_then(|name| glyph_name_to_unicode(name, is_zapf_dingbats))
    }

    pub(crate) fn is_italic(&self) -> bool {
        self.base_font.is_italic()
    }

    pub(crate) fn is_bold(&self) -> bool {
        self.base_font.is_bold()
    }

    pub(crate) fn is_serif(&self) -> bool {
        self.base_font.is_serif()
    }

    pub(crate) fn is_monospace(&self) -> bool {
        self.base_font.is_monospace()
    }
}

/// DFV CHANGE (new).
pub(crate) fn is_seen(c: char) -> bool {
    !(c.is_whitespace() || c.is_control() || c == '\u{AD}')
}

/// DFV CHANGE (new): whether it is one of the 14 by its name, which are always at hand.
pub(crate) fn is_standard_name(query: &FallbackFontQuery) -> bool {
    matches!(
        query.post_script_name.as_deref(),
        Some(
            "Helvetica"
                | "Helvetica-Bold"
                | "Helvetica-Oblique"
                | "Helvetica-BoldOblique"
                | "Courier"
                | "Courier-Bold"
                | "Courier-Oblique"
                | "Courier-BoldOblique"
                | "Times-Roman"
                | "Times-Bold"
                | "Times-Italic"
                | "Times-BoldItalic"
                | "Symbol"
                | "SymbolMT"
                | "ZapfDingbats"
        )
    )
}

/// DFV CHANGE (new): whether its letters are pictures, so that no letter stands for one.
fn has_pictures(query: &FallbackFontQuery) -> bool {
    query.post_script_name.as_deref().is_some_and(|name| {
        let name = name.to_ascii_lowercase();
        name.starts_with("wingdings") || name.starts_with("webdings")
    })
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum StandardMatch {
    Exact,
    Family,
    Generic,
}

pub(crate) fn select_standard_font(
    dict: &Dict<'_>,
    descriptor: &Dict<'_>,
) -> Option<(StandardFont, StandardMatch)> {
    let base_font = dict.get::<Name<'_>>(BASE_FONT)?;
    let name = strip_subset_prefix(base_font.as_str());

    match name {
        "Helvetica" => return Some((StandardFont::Helvetica, StandardMatch::Exact)),
        "Helvetica-Bold" => return Some((StandardFont::HelveticaBold, StandardMatch::Exact)),
        "Helvetica-Oblique" => return Some((StandardFont::HelveticaOblique, StandardMatch::Exact)),
        "Helvetica-BoldOblique" => {
            return Some((StandardFont::HelveticaBoldOblique, StandardMatch::Exact));
        }
        "Courier" => return Some((StandardFont::Courier, StandardMatch::Exact)),
        "Courier-Bold" => return Some((StandardFont::CourierBold, StandardMatch::Exact)),
        "Courier-Oblique" => return Some((StandardFont::CourierOblique, StandardMatch::Exact)),
        "Courier-BoldOblique" => {
            return Some((StandardFont::CourierBoldOblique, StandardMatch::Exact));
        }
        "Times-Roman" => return Some((StandardFont::TimesRoman, StandardMatch::Exact)),
        "Times-Bold" => return Some((StandardFont::TimesBold, StandardMatch::Exact)),
        "Times-Italic" => return Some((StandardFont::TimesItalic, StandardMatch::Exact)),
        "Times-BoldItalic" => return Some((StandardFont::TimesBoldItalic, StandardMatch::Exact)),
        "Symbol" | "SymbolMT" => return Some((StandardFont::Symbol, StandardMatch::Exact)),
        "ZapfDingbats" => return Some((StandardFont::ZapfDingBats, StandardMatch::Exact)),
        _ => {}
    }

    let lower = name.to_ascii_lowercase();
    let (is_bold, is_italic) = style_from_name_and_descriptor(name, descriptor);

    let (family, kind) = if lower.contains("helvetica") {
        (Some(StandardFontFamily::Helvetica), StandardMatch::Exact)
    } else if lower.contains("arial") {
        (Some(StandardFontFamily::Helvetica), StandardMatch::Family)
    } else if lower.contains("sans") {
        (Some(StandardFontFamily::Helvetica), StandardMatch::Generic)
    } else if lower.contains("courier") {
        (Some(StandardFontFamily::Courier), StandardMatch::Exact)
    } else if lower.contains("mono") {
        (Some(StandardFontFamily::Courier), StandardMatch::Generic)
    } else if lower.contains("times") {
        (Some(StandardFontFamily::Times), StandardMatch::Exact)
    } else if lower.contains("serif") {
        (Some(StandardFontFamily::Times), StandardMatch::Generic)
    } else if lower.contains("zapfdingbats") || lower.contains("dingbats") {
        return Some((StandardFont::ZapfDingBats, StandardMatch::Generic));
    } else {
        (None, StandardMatch::Generic)
    };

    let font = match (family?, is_bold, is_italic) {
        (StandardFontFamily::Helvetica, false, false) => StandardFont::Helvetica,
        (StandardFontFamily::Helvetica, true, false) => StandardFont::HelveticaBold,
        (StandardFontFamily::Helvetica, false, true) => StandardFont::HelveticaOblique,
        (StandardFontFamily::Helvetica, true, true) => StandardFont::HelveticaBoldOblique,
        (StandardFontFamily::Courier, false, false) => StandardFont::Courier,
        (StandardFontFamily::Courier, true, false) => StandardFont::CourierBold,
        (StandardFontFamily::Courier, false, true) => StandardFont::CourierOblique,
        (StandardFontFamily::Courier, true, true) => StandardFont::CourierBoldOblique,
        (StandardFontFamily::Times, false, false) => StandardFont::TimesRoman,
        (StandardFontFamily::Times, true, false) => StandardFont::TimesBold,
        (StandardFontFamily::Times, false, true) => StandardFont::TimesItalic,
        (StandardFontFamily::Times, true, true) => StandardFont::TimesBoldItalic,
    };

    Some((font, kind))
}

pub(crate) fn style_from_name_and_descriptor(name: &str, descriptor: &Dict<'_>) -> (bool, bool) {
    let lower = name.to_ascii_lowercase();
    let is_bold = descriptor.get::<u32>(FONT_WEIGHT).is_some_and(|w| w >= 700)
        || ["bold", "demi", "black", "heavy"]
            .iter()
            .any(|weight| lower.contains(weight));
    let is_italic = descriptor
        .get::<f32>(ITALIC_ANGLE)
        .is_some_and(|a| a != 0.0)
        || lower.contains("italic")
        || lower.contains("oblique");

    (is_bold, is_italic)
}

enum StandardFontFamily {
    Helvetica,
    Courier,
    Times,
}
