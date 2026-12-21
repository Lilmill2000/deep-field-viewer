//! Colour profiles (SPEED_PLAN 1.8, design §9 T17): what `imaging.py` does
//! with a picture's ICC profile.
//!
//! The Python app keeps a picture's own numbers in memory and converts only
//! what leaves it as plain sRGB: the screen (`deep_field_viewer.ScreenColour`,
//! LittleCMS through Pillow), the cached preview and saved files
//! (`imaging._converted_to_srgb`, libvips' `icc_transform`, also LittleCMS).
//! Both ask `imaging.needs_srgb` first. This module ports that test
//! (`plan`, `needs_srgb`), `profile_name`, `profile_is_srgb`, and the
//! conversion (`ToSrgb`), relative colorimetric to sRGB as both do. Nothing
//! here runs during a load: like Python, the viewer and export call it.
//!
//! - Which profiles LittleCMS opens at all is a port of LittleCMS 2.19's
//!   `_cmsReadHeader` (the version in the `.venv`'s Pillow 13.0.0): a
//!   profile it refuses is Python's "unreadable profile", and the pixels
//!   stay as they are. The name is a port of LittleCMS's description-tag
//!   readers and Pillow's `getProfileDescription`.
//! - moxcms 0.9.3 parses the profiles (colorants and curves).
//! - The conversion follows LittleCMS's own 8-bit roads (`lcms.rs`): RGB
//!   matrix-shaper profiles and grey profiles, which match Python exactly on
//!   every fixture. moxcms's own transforms are not used for pixels: on
//!   the fixtures they are 2 levels from LittleCMS on matrix-shaper profiles,
//!   10 on a linear grey (LittleCMS's 33-point grey table) and 12 on table
//!   profiles.
//! - Where the engine cannot be sure it gives Python's answer (table (A2Bx)
//!   profiles, a damaged tag directory, a header no real profile has, a tag
//!   of a type LittleCMS may refuse, a probe colour too near the
//!   `profile_is_srgb` limit), it answers with a `needs_fallback` error,
//!   never a guess.
//! - `libpng_iccp`: what libvips keeps of a PNG's profile, for the PNG
//!   reader's header (`png/mod.rs`).

use moxcms::ColorProfile;

use crate::error::Error;

mod lcms;
use lcms::Lcms;

/// `imaging._SRGB_PROBE`: colours spread over the cube, dark ones included.
pub const SRGB_PROBE: [u8; 24] = [
    0, 0, 0, 255, 255, 255, 128, 128, 128, 200, 100, 50, 20, 200, 90, 40, 60, 220, 255, 0, 0, 0, 255, 255,
];

/// `profile_is_srgb`'s limit: every probe colour within this many levels.
const SRGB_LIMIT: i32 = 2;

/// How far the engine may be from LittleCMS on one probe sample and still
/// be trusted with `profile_is_srgb`'s answer (it matches exactly on the
/// fixtures, but that is not proven for every profile): a difference within
/// `SRGB_LIMIT - SLACK` is sRGB, one above `SRGB_LIMIT + SLACK` is not, and
/// anything between is left to the fallback.
const SLACK: i32 = 1;

/// LittleCMS's `MAX_TABLE_TAG`.
const MAX_TAGS: u32 = 100;

fn be32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// One kept entry of the tag directory, as LittleCMS holds it.
#[derive(Clone, Copy, Debug)]
struct Tag {
    sig: [u8; 4],
    offset: u32,
    size: u32,
}

/// A profile's header and tag directory as LittleCMS 2.19 reads them.
#[derive(Debug)]
struct Header {
    /// Tags kept (zero, empty and out-of-range entries are skipped).
    tags: Vec<Tag>,
    /// Some directory entry was skipped, the size field claims more bytes
    /// than there are, or the header is one no real profile has: LittleCMS
    /// and moxcms may part ways on such a profile.
    odd: bool,
}

/// `_cmsReadHeader` of LittleCMS 2.19 (cmsio0.c), on a profile held in
/// memory (`cmsOpenProfileFromMem`): None when it refuses the profile.
fn lcms_header(icc: &[u8]) -> Option<Header> {
    if icc.len() < 128 {
        return None; // the 128-byte header can't be read
    }
    if &icc[36..40] != b"acsp" {
        return None; // "not an ICC profile, invalid signature"
    }
    // _validatedVersion: the major byte clamped to 9, each minor nibble to 9,
    // the last two bytes cleared; above 5.0 is "Unsupported profile version".
    let major = icc[8].min(9) as u32;
    let minor = ((icc[9] & 0xF0).min(0x90) | (icc[9] & 0x0F).min(0x09)) as u32;
    if (major << 24 | minor << 16) > 0x0500_0000 {
        return None;
    }
    // validDeviceClass: 0 (older LittleCMS) or one of the seven classes.
    let class = &icc[12..16];
    let classes: [&[u8; 4]; 7] = [b"scnr", b"mntr", b"prtr", b"link", b"abst", b"spac", b"nmcl"];
    if class != [0, 0, 0, 0] && !classes.iter().any(|c| class == *c) {
        return None;
    }
    let declared = be32(icc, 0)?;
    let reported = icc.len() as u64;
    let header_size = if declared as u64 >= reported { reported } else { declared as u64 };
    let mut odd = declared as u64 > reported;
    // Headers no real profile has (a version other than 2.x or 4.x up to
    // 4.4, a link, abstract or named-colour class, a PCS that is neither XYZ
    // nor Lab): LittleCMS opens them, but what it and libvips then do differs
    // from moxcms and from each other.
    let version_ok = matches!(icc[8], 2 | 4) && icc[9] <= 0x4F;
    let class_ok = [b"scnr", b"mntr", b"prtr", b"spac"].iter().any(|c| class == *c);
    let pcs_ok = &icc[20..24] == b"XYZ " || &icc[20..24] == b"Lab ";
    odd |= !(version_ok && class_ok && pcs_ok);
    let count = be32(icc, 128)?;
    if count > MAX_TAGS {
        return None; // "Too many tags"
    }
    let mut tags: Vec<Tag> = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let at = 132 + 12 * i;
        let sig = icc.get(at..at + 4)?;
        let offset = be32(icc, at + 4)?;
        let size = be32(icc, at + 8)?;
        if size == 0 || offset == 0 {
            odd = true;
            continue;
        }
        let end = offset.wrapping_add(size);
        if end as u64 > header_size || end < offset {
            odd = true;
            continue;
        }
        let sig = [sig[0], sig[1], sig[2], sig[3]];
        if tags.iter().any(|t| t.sig == sig) {
            return None; // "Duplicate tag found"
        }
        tags.push(Tag { sig, offset, size });
    }
    Some(Header { tags, odd })
}

/// Whether LittleCMS 2.19 opens the profile (`ImageCms.ImageCmsProfile`
/// succeeds); when it does not, `profile_name` is "unreadable profile".
pub fn lcms_opens(icc: &[u8]) -> bool {
    lcms_header(icc).is_some()
}

fn unsure(what: &str) -> Error {
    Error::internal(format!("colour profile: {what}")).fallback()
}

/// The `str.strip()` Python applies to the name: Unicode white space, and
/// the four separators Python also counts (U+001C to U+001F).
fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// UTF-16 units to a String up to the first NUL (`wcslen`); a lone surrogate
/// (which Python keeps and Rust cannot) is left to the fallback.
fn wide(units: &[u16]) -> Result<String, Error> {
    let n = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16(&units[..n]).map_err(|_| unsure("a name with a lone surrogate"))
}

/// `cmsMLUsetASCII` then `wcslen`: bytes up to the first NUL, each widened
/// as a signed char is (a byte from 0x80 up becomes U+FF80..U+FFFF).
fn ascii_wide(bytes: &[u8]) -> Result<String, Error> {
    let units: Vec<u16> =
        bytes.iter().take_while(|&&b| b != 0).map(|&b| if b < 0x80 { b as u16 } else { 0xFF00 | b as u16 }).collect();
    wide(&units)
}

/// The description tag as `cmsReadTag` and Pillow's `_profile_read_mlu`
/// give it: Ok(None) where Pillow gets None (missing, a type a description
/// can't have, or a tag LittleCMS fails to read).
fn description(icc: &[u8], head: &Header) -> Result<Option<String>, Error> {
    let Some(pos) = head.tags.iter().position(|t| &t.sig == b"desc") else {
        return Ok(None);
    };
    let tag = head.tags[pos];
    if head.tags[..pos].iter().any(|t| t.offset == tag.offset && t.size == tag.size) {
        // A linked tag: LittleCMS reads the other tag's data under rules
        // this port does not follow.
        return Err(unsure("a linked description tag"));
    }
    if tag.size < 8 {
        return Ok(None);
    }
    let data = &icc[tag.offset as usize..(tag.offset as usize + tag.size as usize)];
    let body = &data[8..];
    match &data[0..4] {
        b"desc" => {
            // Type_Text_Description_Read: the ASCII part; the rest is skipped.
            let Some(count) = be32(body, 0) else { return Ok(None) };
            let rest = &body[4..];
            if (rest.len() as u64) < count as u64 {
                return Ok(None);
            }
            Ok(Some(ascii_wide(&rest[..count as usize])?))
        }
        b"text" => Ok(Some(ascii_wide(body)?)),
        b"mluc" => mluc(body),
        _ => Ok(None),
    }
}

/// Type_MLU_Read, then `cmsMLUgetWide(mlu, "en", <no country>)` as Pillow
/// calls it: an entry in English with no country, else the first in
/// English, else the first.
fn mluc(body: &[u8]) -> Result<Option<String>, Error> {
    let (Some(count), Some(rec_len)) = (be32(body, 0), be32(body, 4)) else {
        return Ok(None);
    };
    if rec_len != 12 {
        return Ok(None);
    }
    let size_of_tag = body.len() as u64;
    let size_of_header = 12 * count as u64 + 8;
    let mut entries = Vec::new();
    let mut largest = 0u64;
    for i in 0..count as usize {
        let at = 8 + 12 * i;
        let Some(rec) = body.get(at..at + 12) else { return Ok(None) };
        let lang = [rec[0], rec[1]];
        let country = [rec[2], rec[3]];
        let len = be32(rec, 4).unwrap() as u64;
        let offset = be32(rec, 8).unwrap() as u64;
        if offset & 1 == 1 || offset < size_of_header + 8 || offset + len > size_of_tag + 8 {
            return Ok(None);
        }
        let begin = offset - size_of_header - 8;
        entries.push((lang, country, begin, len));
        largest = largest.max(begin + len);
    }
    if largest & 1 == 1 {
        return Ok(None);
    }
    let block_at = 8 + 12 * count as u64;
    let Some(block) = body.get(block_at as usize..(block_at + largest) as usize) else {
        return Ok(None);
    };
    if entries.is_empty() {
        return Ok(None);
    }
    let pick = entries
        .iter()
        .position(|e| &e.0 == b"en" && e.1 == [0, 0])
        .or_else(|| entries.iter().position(|e| &e.0 == b"en"))
        .unwrap_or(0);
    let (_, _, begin, len) = entries[pick];
    let units: Vec<u16> = block[begin as usize..(begin + len / 2 * 2) as usize]
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    Ok(Some(wide(&units)?))
}

/// `imaging.profile_name`: None without a profile, "unreadable profile"
/// when LittleCMS refuses it, "unnamed profile" when it has no name.
pub fn profile_name(icc: Option<&[u8]>) -> Result<Option<String>, Error> {
    let Some(icc) = icc.filter(|i| !i.is_empty()) else {
        return Ok(None);
    };
    let Some(head) = lcms_header(icc) else {
        return Ok(Some("unreadable profile".into()));
    };
    let name = description(icc, &head)?.unwrap_or_default();
    let name = py_strip(&name);
    Ok(Some(if name.is_empty() { "unnamed profile".into() } else { name.into() }))
}

/// The profile through moxcms, refused (to the fallback) where LittleCMS
/// and moxcms may read it differently.
fn moxcms_profile(icc: &[u8], head: &Header) -> Result<ColorProfile, Error> {
    if head.odd {
        return Err(unsure("a damaged or unusual header or tag directory"));
    }
    ColorProfile::new_from_slice(icc).map_err(|e| unsure(&format!("moxcms can't read it ({e:?})")))
}

impl Header {
    fn has(&self, sig: &[u8; 4]) -> bool {
        self.tags.iter().any(|t| &t.sig == sig)
    }
}

/// The tags `sigs` hold one of the types `types` and at least `least`
/// bytes (LittleCMS refuses a tag of a type its signature can't have, where
/// moxcms may read it anyway).
fn typed(icc: &[u8], head: &Header, sigs: &[&[u8; 4]], types: &[&[u8; 4]], least: u32) -> Result<(), Error> {
    for sig in sigs {
        let tag = head.tags.iter().find(|t| &t.sig == *sig).ok_or_else(|| unsure("a tag is missing"))?;
        let at = tag.offset as usize;
        if tag.size < least || !types.iter().any(|ty| &icc[at..at + 4] == *ty) {
            return Err(unsure("a tag of a type or size LittleCMS may refuse"));
        }
    }
    Ok(())
}

/// The road LittleCMS takes from an RGB profile to sRGB, followed here.
fn rgb_road(icc: &[u8], head: &Header) -> Result<How, Error> {
    if head.has(b"D2B0") || head.has(b"D2B1") {
        return Err(unsure("a floating-point (D2Bx) table"));
    }
    if head.has(b"A2B0") || head.has(b"A2B1") {
        // A table profile (LittleCMS: A2B1, else A2B0). moxcms's own
        // conversion of these is 12 levels from LittleCMS on the fixtures
        // (LittleCMS reads lut8/lut16 Lab in the version 2 encoding and
        // interpolates it its own way); its road is not ported.
        return Err(unsure("a table (A2Bx) profile"));
    }
    let matrix_tags: [&[u8; 4]; 6] = [b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC", b"gTRC", b"bTRC"];
    if !matrix_tags.iter().all(|t| head.has(t)) {
        return Err(unsure("neither a table nor a matrix-shaper"));
    }
    if &icc[20..24] != b"XYZ " {
        return Err(unsure("a matrix-shaper into Lab"));
    }
    typed(icc, head, &[b"rXYZ", b"gXYZ", b"bXYZ"], &[b"XYZ "], 20)?;
    typed(icc, head, &[b"rTRC", b"gTRC", b"bTRC"], &[b"curv", b"para"], 12)?;
    let profile = moxcms_profile(icc, head)?;
    Lcms::rgb(&profile).map(How::Lcms).ok_or_else(|| unsure("curves or colorants this port does not follow"))
}

/// The road for a grey profile on a grey picture.
fn grey_road(icc: &[u8], head: &Header) -> Result<How, Error> {
    if ["A2B0", "A2B1", "D2B0", "D2B1"].iter().any(|t| head.has(t.as_bytes().try_into().unwrap())) {
        return Err(unsure("a grey profile with tables"));
    }
    if !head.has(b"kTRC") {
        return Err(unsure("a grey profile without a curve"));
    }
    if &icc[20..24] != b"XYZ " {
        return Err(unsure("a grey profile into Lab"));
    }
    typed(icc, head, &[b"kTRC"], &[b"curv", b"para"], 12)?;
    let profile = moxcms_profile(icc, head)?;
    Lcms::grey(&profile).map(|t| How::Grey(Box::new(t))).ok_or_else(|| unsure("a grey curve this port does not follow"))
}

/// `imaging.profile_is_srgb` for a profile LittleCMS opens: Ok(true) when
/// the probe colours come back within 2 levels. Err (fallback) when the
/// engine cannot tell for sure what LittleCMS would.
fn is_srgb(icc: &[u8], head: &Header) -> Result<bool, Error> {
    if &icc[16..20] != b"RGB " {
        return Ok(false); // LittleCMS can't build an RGB to RGB transform
    }
    let how = rgb_road(icc, head)?;
    let mut out = SRGB_PROBE;
    how.run(&mut out)?;
    let most = SRGB_PROBE.iter().zip(&out).map(|(&a, &b)| (a as i32 - b as i32).abs()).max().unwrap();
    if most <= SRGB_LIMIT - SLACK {
        Ok(true)
    } else if most > SRGB_LIMIT + SLACK {
        Ok(false)
    } else {
        Err(unsure("too near profile_is_srgb's limit to tell"))
    }
}

/// `imaging.profile_is_srgb`: false for no profile or one LittleCMS
/// refuses.
pub fn profile_is_srgb(icc: &[u8]) -> Result<bool, Error> {
    match lcms_header(icc) {
        None => Ok(false),
        Some(head) => is_srgb(icc, &head),
    }
}

/// A conversion of a picture's numbers to sRGB, made once per picture.
pub struct ToSrgb {
    how: How,
}

enum How {
    /// RGB numbers through a matrix-shaper profile, LittleCMS's way.
    Lcms(Lcms),
    /// A grey profile on a grey picture: channel 0 through this table.
    Grey(Box<[[u8; 3]; 256]>),
}

impl How {
    fn run(&self, rgb: &mut [u8]) -> Result<(), Error> {
        match self {
            How::Grey(table) => {
                for px in rgb.chunks_exact_mut(3) {
                    px.copy_from_slice(&table[px[0] as usize]);
                }
            }
            How::Lcms(l) => l.run(rgb),
        }
        Ok(())
    }
}

impl std::fmt::Debug for ToSrgb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToSrgb").field("grey", &self.grey()).finish()
    }
}

/// `imaging.needs_srgb(icc, grey)` and, when it is true, the conversion
/// `_converted_to_srgb` makes: Ok(None) when the numbers are shown as they
/// are (no profile, sRGB already, or a profile that can't be used), Ok(Some)
/// when they must be converted, Err with `needs_fallback` when the engine
/// cannot be sure of Python's answer or cannot match its conversion.
///
/// `grey`: the picture has one colour channel, held as R = G = B
/// (`Header::grey`).
pub fn plan(icc: Option<&[u8]>, grey: bool) -> Result<Option<ToSrgb>, Error> {
    let Some(icc) = icc.filter(|i| !i.is_empty()) else {
        return Ok(None);
    };
    let Some(head) = lcms_header(icc) else {
        return Ok(None); // "unreadable profile": pixels unchanged
    };
    let space = &icc[16..20];
    if space == b"GRAY" {
        if !grey {
            return Ok(None); // a one-channel profile on a colour picture
        }
        return Ok(Some(ToSrgb { how: grey_road(icc, &head)? }));
    }
    if space != b"RGB " {
        return Ok(None); // CMYK, Lab ...: brought to sRGB when read, or not at all
    }
    if is_srgb(icc, &head)? {
        return Ok(None);
    }
    Ok(Some(ToSrgb { how: rgb_road(icc, &head)? }))
}

/// What libvips keeps of a PNG's iCCP profile as the picture's profile
/// (`imaging._plan_any_png` takes the profile from libvips' header). libvips
/// reads PNG headers through libpng, which inflates only as many bytes as
/// the profile's size field says (`png_handle_iCCP`) and drops a profile
/// that fails `png_icc_check_length`, `png_icc_check_header` or
/// `png_icc_check_tag_table` (libpng 1.6, png.c). `colour`: the PNG's
/// colour type is 2, 3 or 6. `icc` is the whole inflated chunk.
pub fn libpng_iccp(icc: &[u8], colour: bool) -> Option<&[u8]> {
    let declared = be32(icc, 0)? as usize;
    if declared < 132 || declared > icc.len() {
        return None; // "too short", or cut short
    }
    let icc = &icc[..declared];
    let len = declared as u64;
    if icc[8] > 3 && len & 3 != 0 {
        return None; // "invalid length"
    }
    let count = be32(icc, 128)? as u64;
    if count > 357_913_930 || len < 132 + 12 * count {
        return None; // "tag count too large"
    }
    if be32(icc, 64)? >= 0xFFFF {
        return None; // "invalid rendering intent"
    }
    if &icc[36..40] != b"acsp" {
        return None;
    }
    match &icc[16..20] {
        b"RGB " if colour => {}
        b"GRAY" if !colour => {}
        _ => return None,
    }
    if &icc[12..16] == b"abst" || &icc[12..16] == b"link" {
        return None;
    }
    if &icc[20..24] != b"XYZ " && &icc[20..24] != b"Lab " {
        return None;
    }
    let tags_fit = (0..count as usize).all(|i| {
        let start = be32(icc, 136 + 12 * i).unwrap() as u64;
        let length = be32(icc, 140 + 12 * i).unwrap() as u64;
        start <= len && length <= len - start
    });
    tags_fit.then_some(icc)
}

/// `imaging.needs_srgb`.
pub fn needs_srgb(icc: Option<&[u8]>, grey: bool) -> Result<bool, Error> {
    plan(icc, grey).map(|p| p.is_some())
}

impl ToSrgb {
    /// Whether channel 0 alone goes through a grey profile.
    pub fn grey(&self) -> bool {
        matches!(self.how, How::Grey(_))
    }

    /// Convert 8-bit RGB pixels (3 bytes each) in place.
    pub fn convert(&self, rgb: &mut [u8]) -> Result<(), Error> {
        if rgb.len() % 3 != 0 {
            return Err(Error::value("colour: not whole RGB pixels"));
        }
        self.how.run(rgb)
    }

    /// Convert 8-bit BGRX pixels (4 bytes each: blue, green, red, and a
    /// fourth byte left as it is) in place: the same conversion as
    /// `convert`, for the viewer's back buffer (PHASE3_DESIGN §11).
    pub fn convert_bgrx(&self, px: &mut [u8]) -> Result<(), Error> {
        if px.len() % 4 != 0 {
            return Err(Error::value("colour: not whole BGRX pixels"));
        }
        match &self.how {
            How::Grey(table) => {
                for p in px.chunks_exact_mut(4) {
                    // A grey picture: R = G = B, channel 0 of `convert` is R.
                    let [r, g, b] = table[p[2] as usize];
                    p[0] = b;
                    p[1] = g;
                    p[2] = r;
                }
            }
            How::Lcms(l) => l.run_bgrx(px),
        }
        Ok(())
    }

    /// Convert a whole frame of 8-bit RGB on the engine's pool, `rows` rows
    /// of `width` pixels, on as many workers as its rows fill
    /// (`work::COLOUR_ROWS` each, PHASE4_DESIGN 3.6).
    pub fn convert_frame(&self, rgb: &mut [u8], width: usize) -> Result<(), Error> {
        let row = width * 3;
        if row == 0 || rgb.len() % row != 0 {
            return Err(Error::value("colour: not whole rows"));
        }
        let rows_per = (1 << 18) / row + 1;
        let workers = crate::work::workers_for(rgb.len() / row, crate::work::COLOUR_ROWS);
        let failed = std::sync::Mutex::new(None);
        let parts: Vec<std::sync::Mutex<Option<&mut [u8]>>> =
            rgb.chunks_mut(rows_per * row).map(|p| std::sync::Mutex::new(Some(p))).collect();
        crate::work::spread(parts.len(), workers, |i| {
            // Each part is handed out once.
            if let Some(part) = parts[i].lock().unwrap_or_else(|p| p.into_inner()).take() {
                if let Err(e) = self.convert(part) {
                    *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                }
            }
        });
        match failed.into_inner().unwrap() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_profile_is_left_alone() {
        assert!(plan(None, false).unwrap().is_none());
        assert!(plan(Some(&[]), true).unwrap().is_none());
        assert_eq!(profile_name(None).unwrap(), None);
        assert_eq!(profile_name(Some(b"")).unwrap(), None);
    }

    #[test]
    fn junk_is_unreadable() {
        assert_eq!(profile_name(Some(b"junk")).unwrap().as_deref(), Some("unreadable profile"));
        assert!(!lcms_opens(&[0u8; 200]));
        assert!(plan(Some(&[0u8; 200]), false).unwrap().is_none());
    }

    /// A matrix-shaper profile with a gamma curve: the fixture shape of
    /// tests/_util.rgb_profile (D50-adapted colorants, one `curv` gamma).
    fn rgb_profile(colorants: [[f64; 3]; 3], gamma: f64) -> Vec<u8> {
        fn s15(v: f64) -> [u8; 4] {
            ((v * 65536.0).round() as i32).to_be_bytes()
        }
        fn xyz(v: [f64; 3]) -> Vec<u8> {
            let mut t = b"XYZ \0\0\0\0".to_vec();
            for c in v {
                t.extend_from_slice(&s15(c));
            }
            t
        }
        let mut curve = b"curv\0\0\0\0\0\0\0\x01".to_vec();
        curve.extend_from_slice(&((gamma * 256.0).round() as u16).to_be_bytes());
        curve.extend_from_slice(&[0, 0]);
        let mut desc = b"desc\0\0\0\0".to_vec();
        desc.extend_from_slice(&5u32.to_be_bytes());
        desc.extend_from_slice(b"test\0");
        desc.extend_from_slice(&[0; 79]);
        let tags: Vec<(&[u8; 4], Vec<u8>)> = vec![
            (b"desc", desc),
            (b"wtpt", xyz([0.9642, 1.0, 0.8249])),
            (b"rXYZ", xyz(colorants[0])),
            (b"gXYZ", xyz(colorants[1])),
            (b"bXYZ", xyz(colorants[2])),
            (b"rTRC", curve.clone()),
            (b"gTRC", curve.clone()),
            (b"bTRC", curve),
        ];
        let mut body = Vec::new();
        let mut dir = Vec::new();
        let at = 128 + 4 + 12 * tags.len();
        for (sig, data) in &tags {
            while (at + body.len()) % 4 != 0 {
                body.push(0);
            }
            let off = at + body.len();
            dir.extend_from_slice(*sig);
            dir.extend_from_slice(&(off as u32).to_be_bytes());
            dir.extend_from_slice(&(data.len() as u32).to_be_bytes());
            body.extend_from_slice(data);
        }
        let mut head = vec![0u8; 128];
        head[8..12].copy_from_slice(&[0x02, 0x10, 0, 0]);
        head[12..16].copy_from_slice(b"mntr");
        head[16..20].copy_from_slice(b"RGB ");
        head[20..24].copy_from_slice(b"XYZ ");
        head[36..40].copy_from_slice(b"acsp");
        head[68..80].copy_from_slice(&[0, 0, 0xF6, 0xD6, 0, 1, 0, 0, 0, 0, 0xD3, 0x2D]);
        let mut icc = head;
        icc.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        icc.extend_from_slice(&dir);
        icc.extend_from_slice(&body);
        let n = icc.len() as u32;
        icc[0..4].copy_from_slice(&n.to_be_bytes());
        icc
    }

    #[test]
    fn bgrx_is_rgb_in_another_order() {
        // Adobe RGB (1998)'s colorants, D50-adapted, as the fixtures have them.
        let adobe = rgb_profile(
            [[0.60974, 0.31111, 0.01947], [0.20528, 0.62567, 0.06087], [0.14919, 0.06322, 0.74457]],
            2.19921875,
        );
        let to = plan(Some(&adobe), false).unwrap().expect("Adobe RGB is converted");
        assert!(!to.grey());
        let mut rgb = Vec::new();
        let mut seed = 12345u32;
        for _ in 0..20_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            rgb.extend_from_slice(&seed.to_le_bytes()[1..4]);
        }
        let mut bgrx: Vec<u8> = rgb.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0], 0xA5]).collect();
        to.convert(&mut rgb).unwrap();
        to.convert_bgrx(&mut bgrx).unwrap();
        for (p, q) in rgb.chunks_exact(3).zip(bgrx.chunks_exact(4)) {
            assert_eq!([p[2], p[1], p[0], 0xA5], [q[0], q[1], q[2], q[3]]);
        }
        assert!(to.convert_bgrx(&mut [0u8; 6]).is_err());
    }

    #[test]
    fn strip_like_python() {
        assert_eq!(py_strip(" \t\u{1c}name\u{1f}\u{3000} "), "name");
        assert_eq!(py_strip("a b"), "a b");
    }

    #[test]
    fn signed_char_widening() {
        assert_eq!(ascii_wide(b"Caf\xe9\0junk").unwrap(), "Caf\u{ffe9}");
    }
}
