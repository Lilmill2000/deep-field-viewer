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
//! - The conversion is a port of LittleCMS's own way from a profile to its
//!   sRGB, from its source: `icc.rs` reads the tags as LittleCMS does (tone
//!   curves, colorants, and the lut8, lut16, lutAtoB and floating-point
//!   tables), `pipe.rs` builds its pipeline and optimises it as it does, and
//!   `lcms.rs` runs the finished 8-bit transform. On every fixture it gives
//!   LittleCMS's numbers exactly. moxcms's own transforms, on the fixtures,
//!   are 2 levels from LittleCMS on matrix-shaper profiles, 10 on a linear
//!   grey (LittleCMS's 33-point grey table) and 12 on table profiles.
//! - Where LittleCMS opens a profile but builds no transform from it (tags
//!   missing or damaged; on every fixture Python's conversion fails there),
//!   and on the few kinds not followed (device links, abstract profiles,
//!   named colours), there is no conversion: the numbers are shown and saved
//!   as they are. No profile keeps a picture from opening or being saved
//!   (P5-9).
//! - `libpng_iccp`: what libvips keeps of a PNG's profile, for the PNG
//!   reader's header (`png/mod.rs`).

use crate::error::Error;
use crate::messages;
use crate::work::unless_no_memory;

pub mod adobe_rgb;
pub mod cmyk;
mod deep;
mod icc;
mod lcms;
pub(crate) mod nclx;
mod pipe;
use icc::{Icc, No};
use lcms::Lcms;

/// `imaging._SRGB_PROBE`: colours spread over the cube, dark ones included.
pub const SRGB_PROBE: [u8; 24] = [
    0, 0, 0, 255, 255, 255, 128, 128, 128, 200, 100, 50, 20, 200, 90, 40, 60, 220, 255, 0, 0, 0, 255, 255,
];

/// `profile_is_srgb`'s limit: every probe colour within this many levels.
/// The engine's numbers are LittleCMS's own on every fixture, so they decide
/// as Python's do, right up to the limit.
const SRGB_LIMIT: i32 = 2;

/// The newest version the LittleCMS inside libvips opens (2.20; the one
/// inside Pillow, 2.19, goes up to 5.0).
const LCMS_2_20: u32 = 0x0440_0000;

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
    /// The version as LittleCMS corrects it (`_validatedVersion`).
    version: u32,
    /// Tags kept (zero, empty and out-of-range entries are skipped).
    tags: Vec<Tag>,
}

impl Header {
    fn has(&self, sig: &[u8; 4]) -> bool {
        self.tags.iter().any(|t| &t.sig == sig)
    }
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
    let version = major << 24 | minor << 16;
    if version > 0x0500_0000 {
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
            continue;
        }
        let end = offset.wrapping_add(size);
        if end as u64 > header_size || end < offset {
            continue;
        }
        let sig = [sig[0], sig[1], sig[2], sig[3]];
        if tags.iter().any(|t| t.sig == sig) {
            return None; // "Duplicate tag found"
        }
        tags.push(Tag { sig, offset, size });
    }
    Some(Header { version, tags })
}

/// Whether LittleCMS 2.19 opens the profile (`ImageCms.ImageCmsProfile`
/// succeeds); when it does not, `profile_name` is "unreadable profile".
pub fn lcms_opens(icc: &[u8]) -> bool {
    lcms_header(icc).is_some()
}

/// Why there is no way from a profile to sRGB. (Inside this module: `plan`
/// makes "as it is" of it.)
fn no_way(what: &str) -> Error {
    Error::internal(format!("colour profile: {what}"))
}

/// The `str.strip()` Python applies to the name: Unicode white space, and
/// the four separators Python also counts (U+001C to U+001F).
fn py_strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// UTF-16 units to a String up to the first NUL (`wcslen`); a lone surrogate
/// (which Python keeps and Rust cannot) becomes U+FFFD.
fn wide(units: &[u16]) -> String {
    let n = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..n])
}

/// `cmsMLUsetASCII` then `wcslen`: bytes up to the first NUL, each widened
/// as a signed char is (a byte from 0x80 up becomes U+FF80..U+FFFF).
fn ascii_wide(bytes: &[u8]) -> String {
    let units: Vec<u16> =
        bytes.iter().take_while(|&&b| b != 0).map(|&b| if b < 0x80 { b as u16 } else { 0xFF00 | b as u16 }).collect();
    wide(&units)
}

/// The description tag as `cmsReadTag` and Pillow's `_profile_read_mlu`
/// give it: None where Pillow gets None (missing, a type a description
/// can't have, or a tag LittleCMS fails to read). One that is linked (its
/// data is another tag's too) is read where it lies, like any other.
fn description(icc: &[u8], head: &Header) -> Option<String> {
    let tag = head.tags.iter().find(|t| &t.sig == b"desc")?;
    if tag.size < 8 {
        return None;
    }
    let data = &icc[tag.offset as usize..(tag.offset as usize + tag.size as usize)];
    let body = &data[8..];
    match &data[0..4] {
        b"desc" => {
            // Type_Text_Description_Read: the ASCII part; the rest is skipped.
            let count = be32(body, 0)?;
            body[4..].get(..count as usize).map(ascii_wide)
        }
        b"text" => Some(ascii_wide(body)),
        b"mluc" => mluc(body),
        _ => None,
    }
}

/// Type_MLU_Read, then `cmsMLUgetWide(mlu, "en", <no country>)` as Pillow
/// calls it: an entry in English with no country, else the first in
/// English, else the first.
fn mluc(body: &[u8]) -> Option<String> {
    let (count, rec_len) = (be32(body, 0)?, be32(body, 4)?);
    if rec_len != 12 {
        return None;
    }
    let size_of_tag = body.len() as u64;
    let size_of_header = 12 * count as u64 + 8;
    let mut entries = Vec::new();
    let mut largest = 0u64;
    for i in 0..count as usize {
        let at = 8 + 12 * i;
        let rec = body.get(at..at + 12)?;
        let lang = [rec[0], rec[1]];
        let country = [rec[2], rec[3]];
        let len = be32(rec, 4).unwrap() as u64;
        let offset = be32(rec, 8).unwrap() as u64;
        if offset & 1 == 1 || offset < size_of_header + 8 || offset + len > size_of_tag + 8 {
            return None;
        }
        let begin = offset - size_of_header - 8;
        entries.push((lang, country, begin, len));
        largest = largest.max(begin + len);
    }
    if largest & 1 == 1 || entries.is_empty() {
        return None;
    }
    let block_at = 8 + 12 * count as u64;
    let block = body.get(block_at as usize..(block_at + largest) as usize)?;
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
    Some(wide(&units))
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
    let name = description(icc, &head).unwrap_or_default();
    let name = py_strip(&name);
    Ok(Some(if name.is_empty() { "unnamed profile".into() } else { name.into() }))
}

/// The road LittleCMS takes to sRGB from an RGB profile, or from a grey one
/// for a grey picture.
fn road(icc: &[u8], head: &Header) -> Result<How, Error> {
    let stages = stages(icc, head)?;
    Ok(if &icc[16..20] == b"GRAY" { How::Grey(Box::new(pipe::grey8(stages))) } else { How::Lcms(pipe::rgb8(stages)) })
}

/// The stages of that road.
fn stages(icc: &[u8], head: &Header) -> Result<Vec<pipe::Stage>, Error> {
    if &icc[20..24] != b"XYZ " && &icc[20..24] != b"Lab " {
        return Err(no_way("a connection space that is neither XYZ nor Lab"));
    }
    if [b"link", b"abst", b"nmcl"].iter().any(|c| &icc[12..16] == *c) {
        return Err(no_way("a device link, an abstract profile or named colours"));
    }
    let icc = Icc { data: icc, tags: &head.tags };
    let grey = &icc.data[16..20] == b"GRAY";
    pipe::link(&icc, if grey { 1 } else { 3 }).map_err(|no| match no {
        No::Refused(why) | No::NotPorted(why) => no_way(why),
    })
}

/// `imaging.profile_is_srgb` on the way an RGB profile's numbers go to
/// sRGB: whether the probe colours come back within 2 levels.
fn is_srgb(how: &How) -> bool {
    let mut out = SRGB_PROBE;
    how.run(&mut out);
    SRGB_PROBE.iter().zip(&out).all(|(&a, &b)| (a as i32 - b as i32).abs() <= SRGB_LIMIT)
}

/// Whether a picture may go by `how`: its greys, from black to white, have to
/// come out in order (or in the reverse one: a negative), as greys and not in
/// one brightness. A damaged table or curve is read as well as it goes, and
/// paints wild colours; the picture is shown as it is then (P5-9).
fn believable(how: &How) -> bool {
    let mut greys: Vec<u8> = (0..=8u32).flat_map(|i| [(i * 255 / 8) as u8; 3]).collect();
    how.run(&mut greys);
    let coloured = greys.chunks_exact(3).any(|c| c.iter().max().unwrap() - c.iter().min().unwrap() > 160);
    let light: Vec<i32> = greys.chunks_exact(3).map(|c| c.iter().map(|&v| v as i32).sum::<i32>() / 3).collect();
    // (How far it climbs anywhere on the way, and how far it falls.)
    let most = |up: i32| (0..9).flat_map(|i| (i..9).map(move |j| (i, j))).map(|(i, j)| (light[j] - light[i]) * up).max().unwrap();
    !coloured && (light[8] - light[0]).abs() >= 64 && most(1).min(most(-1)) <= 64
}

/// LittleCMS's `cmsIsMatrixShaper`.
fn matrix_shaper(icc: &[u8], head: &Header) -> bool {
    match &icc[16..20] {
        b"GRAY" => head.has(b"kTRC"),
        b"RGB " => [b"rXYZ", b"gXYZ", b"bXYZ", b"rTRC", b"gTRC", b"bTRC"].iter().all(|t| head.has(t)),
        _ => false,
    }
}

/// The rendering intent a picture is shown by: relative colorimetric (ICC.1:
/// colours as they are, on this paper) where the profile has the table for it
/// or is a matrix-shaper; else the one its header asks for, if it has a table
/// for that. (Absolute, 3, has the relative one's.)
fn intent(icc: &[u8], head: &Header) -> Option<usize> {
    if head.has(b"A2B1") || matrix_shaper(icc, head) {
        return Some(pipe::RELATIVE);
    }
    match be32(icc, 64) {
        Some(0) if head.has(b"A2B0") => Some(0),
        Some(2) if head.has(b"A2B2") => Some(2),
        _ => None,
    }
}

/// Whether libvips takes the profile a picture carries, as pictures saved by
/// it show: none newer than version 4.4 (its LittleCMS is 2.20), and none
/// without a table for one of the intents of `intent`.
fn libvips_takes(icc: &[u8], head: &Header) -> bool {
    head.version <= LCMS_2_20 && intent(icc, head).is_some()
}

/// `imaging.profile_is_srgb`: false for no profile, one LittleCMS refuses and
/// one that can't be followed.
pub fn profile_is_srgb(icc: &[u8]) -> Result<bool, Error> {
    // (LittleCMS can't build an RGB to RGB transform from another space.)
    Ok(icc.get(16..20) == Some(b"RGB ") && srgb_already(icc) == Some(true))
}

/// Whether the numbers of a picture with this RGB or grey profile are sRGB's
/// already; None when no way leads from it (it is damaged, or of a kind not
/// followed), and they are taken as they are.
pub fn srgb_already(icc: &[u8]) -> Option<bool> {
    let how = road(icc, &lcms_header(icc)?).ok().filter(believable)?;
    Some(matches!(how, How::Lcms(_)) && is_srgb(&how))
}

/// A conversion of a picture's numbers to sRGB, made once per picture.
pub struct ToSrgb {
    how: How,
}

enum How {
    /// RGB numbers through an RGB profile, LittleCMS's way.
    Lcms(Lcms),
    /// A grey profile on a grey picture: channel 0 through this table.
    Grey(Box<[[u8; 3]; 256]>),
    /// The numbers as they are (`plan_saving`).
    Same,
}

impl How {
    fn run(&self, rgb: &mut [u8]) {
        match self {
            How::Grey(table) => {
                for px in rgb.chunks_exact_mut(3) {
                    px.copy_from_slice(&table[px[0] as usize]);
                }
            }
            How::Lcms(l) => l.run(rgb),
            How::Same => {}
        }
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
/// when they must be converted.
///
/// `grey`: the picture has one colour channel, held as R = G = B
/// (`Header::grey`).
pub fn plan(icc: Option<&[u8]>, grey: bool) -> Result<Option<ToSrgb>, Error> {
    Ok(way(icc, grey)?.filter(|t| believable(&t.how)))
}

/// `plan`, whatever comes of the greys: what LittleCMS makes of the profile.
/// (The tests compare it with LittleCMS itself.)
pub fn way(icc: Option<&[u8]>, grey: bool) -> Result<Option<ToSrgb>, Error> {
    unless_no_memory(messages::NO_MEMORY_TO_READ, || planned(icc, grey))
}

fn planned(icc: Option<&[u8]>, grey: bool) -> Result<Option<ToSrgb>, Error> {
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
        return Ok(road(icc, &head).ok().map(|how| ToSrgb { how }));
    }
    if space != b"RGB " {
        return Ok(None); // CMYK, Lab ...: brought to sRGB when read, or not at all
    }
    let Ok(how) = road(icc, &head) else { return Ok(None) };
    Ok((!is_srgb(&how)).then_some(ToSrgb { how }))
}

/// `plan` for a saved file, which Python converts with libvips
/// (`_converted_to_srgb`), not with LittleCMS as Pillow has it. The two part
/// where libvips does not take the profile: it then takes the numbers for
/// sRGB already and leaves them as they are.
pub fn plan_saving(icc: Option<&[u8]>, grey: bool) -> Result<Option<ToSrgb>, Error> {
    let plan = plan(icc, grey)?;
    if let (Some(_), Some(icc)) = (&plan, icc) {
        if lcms_header(icc).is_some_and(|head| !libvips_takes(icc, &head)) {
            return Ok(Some(ToSrgb { how: How::Same }));
        }
    }
    Ok(plan)
}

pub(crate) use deep::shown;
pub use deep::{plan_deep, Deep};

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
        self.how.run(rgb);
        Ok(())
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
            How::Same => {}
        }
        Ok(())
    }

    /// Convert a whole frame of 8-bit RGB on the engine's pool, `rows` rows
    /// of `width` pixels, on as many workers as its rows fill
    /// (`work::COLOUR_ROWS` each, PHASE4_DESIGN 3.6).
    pub fn convert_frame(&self, rgb: &mut [u8], width: usize) -> Result<(), Error> {
        self.convert_frame_told(rgb, width, &std::sync::atomic::AtomicI32::new(0), &|_| ())
    }

    /// `convert_frame`; `told` the bytes of every part done, from any thread.
    /// The rest is left as it is once `cancel` isn't 0.
    pub fn convert_frame_told(
        &self,
        rgb: &mut [u8],
        width: usize,
        cancel: &std::sync::atomic::AtomicI32,
        told: &(dyn Fn(usize) + Sync),
    ) -> Result<(), Error> {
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
            if cancel.load(std::sync::atomic::Ordering::Relaxed) != 0 {
                return;
            }
            // Each part is handed out once.
            if let Some(part) = parts[i].lock().unwrap_or_else(|p| p.into_inner()).take() {
                if let Err(e) = self.convert(part) {
                    *failed.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                }
                told(part.len());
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
        assert_eq!(ascii_wide(b"Caf\xe9\0junk"), "Caf\u{ffe9}");
    }
}
