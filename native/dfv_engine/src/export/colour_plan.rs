//! What to do about colour when saving (PHASE2_DESIGN §4.5): the port of
//! `imaging.colour_plan` (imaging.py:2270-2297), line for line, and the sRGB
//! profile the app embeds (`imaging.srgb_profile_bytes`, 274-281).

use crate::colour::{profile_is_srgb, profile_name, srgb_already};
use crate::error::Error;
use crate::export::formats::SaveFormat;

/// LittleCMS's sRGB profile with its creation date set to 2024-01-01
/// 00:00:00 (bytes 24-36), as `imaging.srgb_profile_bytes()` makes it.
/// Written by `tests/fixtures/make_export.py --srgb-source`.
static SRGB_ICC: &[u8] = include_bytes!("srgb.icc");

/// `imaging.srgb_profile_bytes()`: 588 bytes.
pub fn srgb_profile_bytes() -> &'static [u8] {
    SRGB_ICC
}

/// The colour choice of a save: `colour="srgb"` converts any profile that
/// isn't sRGB; anything else ("auto") keeps a print-ready one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    Auto,
    Srgb,
}

/// Which profile goes into the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Embed {
    /// None.
    Nothing,
    /// `srgb_profile_bytes()`.
    Srgb,
    /// The source's own profile, as it is.
    Source,
}

/// `colour_plan`'s answer: (convert to sRGB?, profile to embed, note).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColourPlan {
    pub convert: bool,
    pub embed: Embed,
    pub note: String,
}

impl ColourPlan {
    /// This plan for a file that doesn't say so when its numbers are sRGB's
    /// (`Request::tag` off). `icc`: the source's profile; one that isn't sRGB stays.
    pub fn untagged(self, icc: Option<&[u8]>) -> Result<ColourPlan, Error> {
        let note = match self.embed {
            Embed::Srgb => self.note.trim_end_matches("tagged as sRGB").trim_end_matches([' ', ',', ';']).to_string(),
            Embed::Source if profile_is_srgb(icc.unwrap_or_default())? => {
                format!("{} in source; saved without a profile", self.note.trim_start_matches("kept "))
            }
            _ => return Ok(self),
        };
        Ok(ColourPlan { embed: Embed::Nothing, note, ..self })
    }
}

/// `imaging.profile_is_print_ready`: print labs expect sRGB or Adobe RGB
/// (1998) to be assigned (imaging.py:238-244).
pub fn profile_is_print_ready(name: Option<&str>) -> bool {
    match name {
        Some(n) if !n.is_empty() => {
            let low = n.to_lowercase();
            low.contains("srgb") || low.contains("adobe rgb")
        }
        _ => false,
    }
}

fn plan(convert: bool, embed: Embed, note: String) -> Result<ColourPlan, Error> {
    Ok(ColourPlan { convert, embed, note })
}

/// `imaging.colour_plan(icc, colour, fmt, grey, lossless)`.
///
/// grey: the source has one colour channel (held as R = G = B). lossless:
/// the file is saved without loss (in a format that offers both). A profile
/// that no way leads from is treated as one that can't be read is: the
/// picture is saved with its numbers as they are shown (P5-9).
pub fn colour_plan(
    icc: Option<&[u8]>,
    colour: Colour,
    fmt: &SaveFormat,
    grey: bool,
    lossless: bool,
) -> Result<ColourPlan, Error> {
    let name = profile_name(icc)?;
    let carries = fmt.carries_profile(lossless);
    let srgb = if carries { Embed::Srgb } else { Embed::Nothing };
    let Some(icc) = icc.filter(|i| !i.is_empty()) else {
        let note = if carries { "no profile in source; tagged as sRGB" } else { "no profile in source" };
        return plan(false, srgb, note.into());
    };
    let name = name.unwrap_or_default();
    // What kind of numbers the profile describes (bytes(icc[16:20])).
    let space = &icc[16.min(icc.len())..20.min(icc.len())];
    let already = if space == b"RGB " || space == b"GRAY" { srgb_already(icc) } else { Some(true) };
    let Some(already) = already.filter(|_| name != "unreadable profile" && (space != b"GRAY" || grey)) else {
        // Damaged, of a kind not followed, or a one-channel profile on a
        // colour picture.
        let tagged = if carries { ", tagged as sRGB" } else { "" };
        return plan(false, srgb, format!("{name} can't be used; pixels unchanged{tagged}"));
    };
    if space == b"GRAY" {
        return plan(true, srgb, format!("converted {name} to sRGB"));
    }
    if space != b"RGB " {
        // CMYK, Lab ...: the pixels were brought to sRGB when the file was read.
        return plan(false, srgb, format!("converted {name} to sRGB"));
    }
    if already {
        return plan(false, if carries { Embed::Source } else { Embed::Nothing }, format!("kept {name}"));
    }
    if colour == Colour::Srgb || !fmt.icc || !profile_is_print_ready(Some(&name)) {
        return plan(true, srgb, format!("converted {name} to sRGB"));
    }
    if !carries {
        return plan(
            true,
            srgb,
            format!("converted {name} to sRGB (a lossless {} can't carry another profile)", fmt.name()),
        );
    }
    plan(false, Embed::Source, format!("kept {name}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::formats::save;

    #[test]
    fn srgb_profile_is_588_bytes_dated_2024() {
        let p = srgb_profile_bytes();
        assert_eq!(p.len(), 588);
        assert_eq!(&p[24..36], &[0x07, 0xE8, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&p[36..40], b"acsp");
    }

    #[test]
    fn no_profile() {
        let png = save("png").unwrap();
        let p = colour_plan(None, Colour::Auto, png, false, false).unwrap();
        assert_eq!(p, ColourPlan { convert: false, embed: Embed::Srgb, note: "no profile in source; tagged as sRGB".into() });
        let bmp = save("bmp").unwrap();
        let p = colour_plan(Some(b""), Colour::Srgb, bmp, false, false).unwrap();
        assert_eq!(p, ColourPlan { convert: false, embed: Embed::Nothing, note: "no profile in source".into() });
    }

    #[test]
    fn print_ready_names() {
        assert!(profile_is_print_ready(Some("Adobe RGB (1998)")));
        assert!(profile_is_print_ready(Some("sRGB IEC61966-2.1")));
        assert!(!profile_is_print_ready(Some("Display P3")));
        assert!(!profile_is_print_ready(None));
    }
}
