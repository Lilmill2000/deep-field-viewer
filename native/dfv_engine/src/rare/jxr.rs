//! JPEG XR: `_codec_jxr` (formats.py:635-657) on every system, with
//! jxr-native in place of jxrlib (PHASE6_DESIGN 5.3).
//!
//! On Windows the system's own codec (`jxr/wic.rs`) reads where few CPUs are
//! usable, or left while other pictures are converted beside it (`order`), as it
//! is the faster there; and either takes what the other refuses. Both hand over
//! the samples as the file has them, and what follows is one: Python's channel rules. CMYK becomes RGB by
//! `_inks_to_rgb8`; else it is the colour (or grey) and, when the file says it
//! has one, the last channel as transparency.
//!
//! Beyond Python: the profile and the resolution are read; a picture that lies
//! on its side is turned as its file says; premultiplied BGRA is taken as that
//! (jxrlib's names leave the BGR layouts out, so Python has the colour
//! multiplied twice at soft edges); and the fixed-point and shared-exponent
//! layouts are read, as the light they are.
//!
//! A file whose directory points past its end is Damaged ("incomplete"):
//! Python shows what jxrlib decodes of it with a warning, or jxrlib's refusal
//! (PHASE5_DESIGN 4.9's listed deviation). A file that ends inside its
//! directory is refused as jxrlib refuses it.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::AtomicI32;
use std::sync::OnceLock;

use jxr_core::{
    AnnexABitDepth, AnnexAChannelOrder, AnnexAPixelFamily, AnnexAPixelFormat, AnnexAPixelFormatDescriptor, ChannelLayout, DecodeLimits,
    DecodeRequest, DecodedSamplesMut, JxrError, JxrErrorKind, PixelFormat, PreparedPlan, Rect, StorageKind,
};
use jxr_native::{
    classify_annex_a_pixel_format, decode_cpu_into_with_workspace, native_pixel_format, parse_annex_a, parse_codestream,
    parse_codestream_headers, prepare_plan, CodestreamDirectory, CpuCapabilities, CpuDecodeWorkspace, NativeError, NoMemory, ParsedCodestream,
};

use super::{incomplete, le32, rgbe, slurp_room, tone, zeroed, Array, Got, Read, Reader, Tone, Values};
use crate::budget::Budget;
use crate::error::{Error, ErrorKind};
use crate::work::next_reader;
use crate::how::{self, asked};
use crate::mapped::Mapped;
use crate::messages;
use crate::room::{filled, Plain, Room};
use crate::sink::{upright_at, upright_size};
use crate::small::{fits_room, said, slurp, Refused};
use crate::store::{Header, Plan, Whole};
use crate::BAND;

mod down;
#[cfg(windows)]
pub(crate) mod wic;

pub(crate) use down::Down;
pub(crate) use jxr_core::DecodedSamples;

/// JPEG XR is read on this system (`kinds` asks, on every one).
pub const READY: bool = true;

/// How messages name the file.
const NAME: &str = "JPEG XR";
/// What `how` calls the library.
pub(crate) const LIBRARY: &str = "jxr-native";
/// Pixels that are worth a thread of their own.
const SHARE: usize = 512 << 10;
/// With fewer CPUs than this Windows' codec is the faster for lossy pictures
/// (PHASE6_DESIGN 5.3 rule 3).
#[cfg(windows)]
pub(crate) const FEW_CPUS: usize = 4;
/// And while others are converted beside a picture, with fewer than so many for
/// it (`How::cpus`): a lossy one, and one that is `dense`.
#[cfg(windows)]
const FEW_EACH: [usize; 2] = [8, 2];

/// Who is to read the picture in `data`, a whole file, the faster first. `cpus`:
/// `How::cpus`. (Colour that is stored at half its size the two put back
/// differently, and one of many is to come out as it would alone.)
#[cfg(windows)]
fn order(data: &[u8], cpus: usize) -> &'static [&'static str] {
    let dense = dense(data);
    let few = !dense && dfv_core::api::usable_cpus() < FEW_CPUS;
    let beside = (1..FEW_EACH[dense as usize]).contains(&cpus) && !halved(data);
    if few || beside { &[wic::NAME, LIBRARY] } else { &[LIBRARY, wic::NAME] }
}

/// Who reads: there is one.
#[cfg(not(windows))]
fn order(_data: &[u8], _cpus: usize) -> &'static [&'static str] {
    &[LIBRARY]
}

/// Where so many threads work, one of many pictures is best read on its own thread
/// alone when there is one CPU for each; with fewer they had better share.
const ONE_EACH: usize = 6;

/// Whether the library is to use several threads for a picture, on a PC where `from`
/// threads and more had better take one picture each. `cpus`: `How::cpus`.
pub(crate) fn several(cpus: usize, from: usize) -> bool {
    cpus != 1 || dfv_core::api::pool_threads() < from
}

/// Whether the colour is stored at half its size.
#[cfg(windows)]
fn halved(data: &[u8]) -> bool {
    let headers = picture(data).and_then(|at| parse_codestream_headers(&data[at]).ok());
    headers.is_some_and(|h| matches!(h.primary.internal_color_format, 1 | 2))
}

/// Whether little or nothing of the picture was left out: its data are more than
/// an eighth of its pixels' bytes.
#[cfg(windows)]
fn dense(data: &[u8]) -> bool {
    let all = tags(data).unwrap_or_default();
    let tag = |t: u16| all.iter().find(|e| e.0 == t).map_or(0, |e| e.3 as u64);
    let stored = blob(data, 0xBC01, &[1]).and_then(|id| Layout::of(id.try_into().ok()?)).map_or(3, |l| l.stored());
    8 * tag(0xBCC1) > (tag(0xBC80) * tag(0xBC81)).saturating_mul(stored as u64)
}

// ---- what a file says ----------------------------------------------------------------------

fn le16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

/// The tags of a JPEG XR file's first directory, as `_jxr_cut_short` reads
/// them (tag -> value or offset); None where `struct.unpack_from` would fail.
pub fn tags(data: &[u8]) -> Option<Vec<(u16, u16, u32, u32)>> {
    let at = le32(data, 4)? as usize;
    let count = le16(data, at)? as usize;
    let mut tags = Vec::with_capacity(count);
    for i in 0..count {
        let e = at.checked_add(2 + 12 * i)?;
        tags.push((le16(data, e)?, le16(data, e + 2)?, le32(data, e + 4)?, le32(data, e + 8)?));
    }
    Some(tags)
}

/// `formats._jxr_cut_short`.
pub fn cut_short(data: &[u8]) -> bool {
    let Some(tags) = tags(data) else { return true };
    // dict(): the last of a repeated tag wins.
    let get = |t: u16| tags.iter().rev().find(|e| e.0 == t).map_or(0u64, |e| e.3 as u64);
    let n = data.len() as u64;
    get(0xBCC0) + get(0xBCC1) > n || get(0xBCC2) >= n
}

/// The `n` bytes that tag `tag`, of one of `types`, points at.
fn blob<'a>(data: &'a [u8], tag: u16, types: &[u16]) -> Option<&'a [u8]> {
    let all = tags(data)?;
    let e = all.iter().find(|e| e.0 == tag && types.contains(&e.1))?;
    data.get(e.3 as usize..(e.3 as usize).checked_add(e.2 as usize)?)
}

/// Where a file has its picture.
#[cfg(windows)]
fn picture(data: &[u8]) -> Option<std::ops::Range<usize>> {
    let all = tags(data)?;
    let tag = |t: u16| all.iter().find(|e| e.0 == t).map(|e| e.3 as usize);
    let at = tag(0xBCC0)?;
    let range = at..at.checked_add(tag(0xBCC1)?)?;
    data.get(range.clone()).map(|_| range)
}

/// The profile of a file of the layout `l`, if it is for its colours. (Floats
/// count light, whatever a profile says.)
fn profile(data: &[u8], l: &Layout) -> Option<Vec<u8>> {
    let wanted: &[u8; 4] = if l.colours() == 1 { b"GRAY" } else { b"RGB " };
    let icc = blob(data, 0x8773, &[1, 7]).filter(|icc| icc.get(16..20) == Some(wanted));
    icc.filter(|_| !l.ink() && matches!(l.format.storage_kind(), StorageKind::U8 | StorageKind::U16)).map(crate::room::profile)
}

/// Pixels per inch across, when the file says so.
fn resolution(data: &[u8]) -> Option<f64> {
    let e = tags(data)?.into_iter().find(|e| e.0 == 0xBC82 && e.1 == 11 && e.2 == 1)?;
    Some(f32::from_bits(e.3) as f64).filter(|ppi| ppi.is_finite() && *ppi >= 1.0)
}

/// How the pixels of a file lie, by the identifier its directory names.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Layout {
    pub format: PixelFormat,
    is: AnnexAPixelFormatDescriptor,
}

impl Layout {
    /// The layout that the 16 bytes `id` name; None for one that isn't read:
    /// those with their colour as brightness and two differences, which no
    /// writer known to us makes, and Windows' own beyond the standard's.
    pub fn of(id: &[u8; 16]) -> Option<Layout> {
        let AnnexAPixelFormat::Known(is) = classify_annex_a_pixel_format(*id) else { return None };
        let format = native_pixel_format(&is)?;
        (!matches!(is.family, AnnexAPixelFamily::Yuv(_))).then_some(Layout { format, is })
    }

    fn ink(&self) -> bool {
        matches!(self.is.family, AnnexAPixelFamily::Cmyk { .. })
    }

    /// The channels that are colour: of more than three (jxrlib's
    /// N-channel layouts) Python keeps the first three.
    fn colours(&self) -> usize {
        let colours = self.is.channels as usize - self.is.alpha as usize;
        if colours >= 3 { 3 } else { 1 }
    }

    /// The samples of a pixel that are kept, in their order.
    fn pick(&self) -> Vec<usize> {
        let bgr = matches!(self.is.order, AnnexAChannelOrder::Bgr | AnnexAChannelOrder::Bgrx | AnnexAChannelOrder::Bgra);
        let mut pick: Vec<usize> = if bgr { vec![2, 1, 0] } else { (0..self.colours()).collect() };
        if self.is.alpha {
            pick.push(self.is.channels as usize - 1);
        }
        pick
    }

    /// `_codec_header`'s bytes a pixel: jpegxr_info's channels and dtype.
    fn native(&self) -> usize {
        self.is.channels as usize
            * match self.is.bit_depth {
                AnnexABitDepth::Bit1 | AnnexABitDepth::Rgb555 | AnnexABitDepth::Rgb565 => 1,
                AnnexABitDepth::Rgb101010 => 2,
                AnnexABitDepth::I16 => 4,
                AnnexABitDepth::U8 if self.is.family == AnnexAPixelFamily::Rgbe => 4,
                _ => self.format.storage_kind().element_bytes(),
            }
    }

    /// Bytes a pixel as they are stored, a black and white one's rounded up.
    fn stored(&self) -> usize {
        self.format.row_bytes(1).unwrap_or(0)
    }

    /// The most bytes a pixel that are held at once when it is read: as it is
    /// stored and what is made of that (`finish`), that as it lies and turned, or
    /// that and the frame.
    fn peak(&self, turned: bool) -> usize {
        let kept = self.pick().len();
        let made = match self.format {
            _ if self.ink() => 3,
            PixelFormat::I16(_) | PixelFormat::I32(_) => 4 * kept,
            PixelFormat::BitPacked(_) => 1,
            PixelFormat::Rgb555 | PixelFormat::Rgb565 => 3,
            PixelFormat::Rgb101010 => 6,
            PixelFormat::Rgbe => 12,
            _ => 0,
        };
        let array = if made > 0 { made } else { self.stored() };
        (self.stored() + made).max(array + if turned { array } else { 3 })
    }

    /// 8-bit colour, which is what a frame holds: nothing has to be made of it.
    fn straight(&self) -> bool {
        matches!(self.format, PixelFormat::U8(ChannelLayout::Rgb | ChannelLayout::Bgr | ChannelLayout::Bgrx))
    }
}

/// What a file's directory says of its picture.
struct Told {
    layout: Option<Layout>,
    /// As it is stored.
    width: usize,
    height: usize,
    /// How it is to be turned upright, as EXIF's orientation says it.
    turn: u8,
}

/// Look at a file before anything is taken for its pixels: whether they fit
/// in the memory and are all there.
fn told(data: &[u8], budget: Budget) -> Result<Told, Refused> {
    slurp_room(data, budget, NAME)?;
    // `_codec_header`'s room check, from the directory jpegxr_info reads.
    let Some(all) = tags(data) else {
        return Err(said(DIRECTORY_CUT));
    };
    let tag = |t: u16| all.iter().rev().find(|e| e.0 == t).map(|e| e.3);
    let layout = blob(data, 0xBC01, &[1]).and_then(|id| Layout::of(id.try_into().ok()?));
    let (width, height) = (tag(0xBC80).unwrap_or(0) as usize, tag(0xBC81).unwrap_or(0) as usize);
    if let Some(l) = &layout {
        fits_room(width, height, l.native(), budget, NAME)?;
    }
    if cut_short(data) {
        // the directory is whole and points past the end: what it says it
        // needs, the image plane's end or the alpha plane's (its offset and
        // byte count; its offset and one byte where the count is missing)
        let get = |t: u16| tag(t).unwrap_or(0) as u128;
        let alpha = match (tag(0xBCC2), tag(0xBCC3)) {
            (Some(at), Some(n)) => at as u128 + n as u128,
            (Some(at), None) => at as u128 + 1,
            _ => 0,
        };
        let need = (get(0xBCC0) + get(0xBCC1)).max(alpha);
        return Err(incomplete(NAME, data.len() as u64, need));
    }
    // Every 16 x 16 pixels take a bit at the least (as jxrlib writes black, 3), so
    // a size that can't be true is known before any memory is taken for it.
    let least = (width.div_ceil(16) as u128 * height.div_ceil(16) as u128).div_ceil(8);
    if data.len() as u128 <= least {
        return Err(incomplete(NAME, data.len() as u64, least + 1));
    }
    // (As Windows' photo viewer turns a picture: its codec follows it, jxr-native doesn't.)
    let turn = tag(0xBC02).and_then(|t| [1, 4, 2, 3, 6, 7, 5, 8].get(t as usize)).copied().unwrap_or(1);
    Ok(Told { layout, width, height, turn })
}

/// jxrlib's refusal of a file that ends inside its own directory, where
/// `_jxr_cut_short` meets struct.error. (jxrlib says WMP_errFail instead
/// for some cuts inside the entries after the fourth; GATE1 1.4 item 27.)
const DIRECTORY_CUT: &str = "PKCodecFactory_CreateDecoderFromBytes returned WMP_errUnsupportedFormat";

// ---- the readers ---------------------------------------------------------------------------

/// The readers of an array of samples, in their order.
pub(super) fn readers<'a>(data: &'a [u8], budget: Budget) -> Vec<Reader<'a>> {
    let cpus = asked().cpus;
    let reader = |&name: &&'static str| -> Reader<'a> {
        match name {
            #[cfg(windows)]
            wic::NAME => (name, Box::new(move || wic::read(data, budget))),
            _ => (name, Box::new(move || read(data, budget, several(cpus, ONE_EACH)))),
        }
    };
    let all = order(data, cpus).iter().map(reader);
    #[cfg(windows)]
    let all = all.chain([(wic::NAME, Box::new(move || wic::converted(data, budget)) as _)]);
    all.collect()
}

/// The picture in `data`, a whole file, by jxr-native, on `several` threads or
/// on this one.
fn read(data: &[u8], budget: Budget, several: bool) -> Read {
    let t = told(data, budget)?;
    let Some(l) = t.layout else { return Err(said("a layout of pixels it doesn't read")) };
    let p = planned(data, &t, &l, l.format, 0)?;
    let threads = threads(&t, several);
    let bytes = t.width as u128 * t.height as u128 * l.peak(t.turn != 1) as u128 + p.works(&t, threads) as u128;
    how::decodes(t.width, t.height, bytes, 0, threads > 1).map_err(Refused::Error)?;
    let n = t.height * l.format.row_elements(t.width as u32).unwrap_or(usize::MAX / t.height.max(1));
    let mut samples = black(l.format, n)?;
    let to = match &mut samples {
        DecodedSamples::BitPacked(v) => DecodedSamplesMut::BitPacked(v),
        DecodedSamples::U8(v) => DecodedSamplesMut::U8(v),
        DecodedSamples::U16(v) => DecodedSamplesMut::U16(v),
        DecodedSamples::I16(v) => DecodedSamplesMut::I16(v),
        DecodedSamples::I32(v) => DecodedSamplesMut::I32(v),
        DecodedSamples::F16(v) => DecodedSamplesMut::F16(v),
        DecodedSamples::F32(v) => DecodedSamplesMut::F32(v),
        DecodedSamples::Rgb555(v) => DecodedSamplesMut::Rgb555(v),
        DecodedSamples::Rgb565(v) => DecodedSamplesMut::Rgb565(v),
        DecodedSamples::Rgb101010(v) => DecodedSamplesMut::Rgb101010(v),
        DecodedSamples::Rgbe(v) => DecodedSamplesMut::Rgbe(v),
    };
    p.decode(data, &t, to, threads)?;
    let mut got = finish(data, &l, t.width, t.height, samples, LIBRARY)?;
    if t.turn != 1 {
        got.array = upright(got.array, t.turn)?;
    }
    Ok(got)
}

/// `n` samples of `format`, or groups of them that make a pixel, all 0.
fn black(format: PixelFormat, n: usize) -> Result<DecodedSamples, Refused> {
    /// (Zeroes that take no time: pages the system hands out as they are written.)
    fn room<T: Plain>(n: usize) -> Result<Vec<T>, Refused> {
        filled(n).map_err(Refused::Error)
    }
    Ok(match format {
        PixelFormat::BitPacked(_) => DecodedSamples::BitPacked(room(n)?),
        PixelFormat::U8(_) => DecodedSamples::U8(room(n)?),
        PixelFormat::U16(_) => DecodedSamples::U16(room(n)?),
        PixelFormat::I16(_) => DecodedSamples::I16(room(n)?),
        PixelFormat::I32(_) => DecodedSamples::I32(room(n)?),
        PixelFormat::F16(_) => DecodedSamples::F16(room(n)?),
        PixelFormat::F32(_) => DecodedSamples::F32(room(n)?),
        PixelFormat::Rgb555 => DecodedSamples::Rgb555(room(n)?),
        PixelFormat::Rgb565 => DecodedSamples::Rgb565(room(n)?),
        PixelFormat::Rgb101010 => DecodedSamples::Rgb101010(zeroed(n)?),
        PixelFormat::Rgbe => DecodedSamples::Rgbe(zeroed(n)?),
    })
}

/// The picture turned as `turn`, EXIF's orientation, says.
fn upright(a: Array, turn: u8) -> Result<Array, Refused> {
    fn all<T: Copy + Default>(v: &[T], (w, h, c): (usize, usize, usize), wide: usize, turn: u8) -> Result<Vec<T>, Refused> {
        let mut out = zeroed(v.len())?;
        for (y, row) in v.chunks_exact(w * c).enumerate() {
            for (x, pixel) in row.chunks_exact(c).enumerate() {
                let (uy, ux) = upright_at(turn, y as u32, x as u32, w as u32, h as u32);
                out[(uy as usize * wide + ux as usize) * c..][..c].copy_from_slice(pixel);
            }
        }
        Ok(out)
    }
    let (width, height) = upright_size(turn, a.width as u32, a.height as u32);
    let (from, wide) = ((a.width, a.height, a.channels), width as usize);
    let values = match &a.values {
        Values::U8(v) => Values::U8(all(v, from, wide, turn)?),
        Values::U16(v) => Values::U16(all(v, from, wide, turn)?),
        Values::U32(v) => Values::U32(all(v, from, wide, turn)?),
        Values::F16(v) => Values::F16(all(v, from, wide, turn)?),
        Values::F32(v) => Values::F32(all(v, from, wide, turn)?),
    };
    Ok(Array { width: wide, height: height as usize, channels: a.channels, values })
}

/// How many threads jxr-native is to have for a picture, if it may have `several`.
fn threads(t: &Told, several: bool) -> usize {
    if several { (t.width * t.height).div_ceil(SHARE).clamp(1, dfv_core::api::pool_threads()) } else { 1 }
}

/// `parse_codestream`, also of a file whose directory says RGB and whose picture
/// is coded as brightness alone, as Windows' encoder does it when it is to leave
/// the colour out (`SubsamplingLevel` 0). The library doesn't expect that, but
/// its decoder gives all three colours the brightness, as Windows' does.
fn parsed(data: &[u8]) -> Result<ParsedCodestream, NativeError> {
    let unexpected = match parse_codestream(data) {
        Err(e @ NativeError::InvalidSyntax { field: "Annex-A pixel format component count" }) => e,
        parsed => return parsed,
    };
    let part = |range: &std::ops::Range<usize>| {
        let part = &data[range.clone()];
        let headers = parse_codestream_headers(part)?;
        let directory = CodestreamDirectory::parse(part, &headers)?;
        Ok((headers, directory))
    };
    let file = parse_annex_a(data)?;
    let (headers, directory) = part(&file.codestream_range)?;
    let (alpha_headers, alpha_directory) = file.alpha_range.as_ref().map(part).transpose()?.unzip();
    // (What the library checks after the count, too.)
    let alpha: Vec<_> = headers.alpha.iter().chain(alpha_headers.iter().map(|h| h.alpha.as_ref().unwrap_or(&h.primary))).collect();
    let AnnexAPixelFormat::Known(is) = classify_annex_a_pixel_format(file.pixel_format_guid) else { return Err(unexpected) };
    let premultiplied = alpha_headers.is_some() || headers.image.flags.premultiplied_alpha() == is.premultiplied_alpha;
    let brightness = headers.primary.internal_color_format == 0 && headers.primary.components == 1 && headers.image.output_color_format == 7;
    if !brightness || !premultiplied || alpha.is_empty() == is.alpha || alpha.iter().any(|a| a.components != 1) {
        return Err(unexpected);
    }
    Ok(ParsedCodestream {
        codestream_range: file.codestream_range.clone(),
        headers,
        directory,
        separate_alpha_headers: alpha_headers,
        separate_alpha_directory: alpha_directory,
        annex_a: Some(file),
    })
}

/// A picture as jxr-native is going to decode it. (Nothing is taken for its
/// pixels yet.)
struct Planned {
    parsed: ParsedCodestream,
    request: DecodeRequest,
    plan: PreparedPlan,
}

/// `to` for another call.
fn once_more<'a>(to: &'a mut DecodedSamplesMut) -> DecodedSamplesMut<'a> {
    match to {
        DecodedSamplesMut::BitPacked(v) => DecodedSamplesMut::BitPacked(v),
        DecodedSamplesMut::U8(v) => DecodedSamplesMut::U8(v),
        DecodedSamplesMut::U16(v) => DecodedSamplesMut::U16(v),
        DecodedSamplesMut::I16(v) => DecodedSamplesMut::I16(v),
        DecodedSamplesMut::I32(v) => DecodedSamplesMut::I32(v),
        DecodedSamplesMut::F16(v) => DecodedSamplesMut::F16(v),
        DecodedSamplesMut::F32(v) => DecodedSamplesMut::F32(v),
        DecodedSamplesMut::Rgb555(v) => DecodedSamplesMut::Rgb555(v),
        DecodedSamplesMut::Rgb565(v) => DecodedSamplesMut::Rgb565(v),
        DecodedSamplesMut::Rgb101010(v) => DecodedSamplesMut::Rgb101010(v),
        DecodedSamplesMut::Rgbe(v) => DecodedSamplesMut::Rgbe(v),
    }
}

fn failed(e: JxrError) -> Refused {
    match e.kind {
        JxrErrorKind::Truncated => said("the picture's data ends early"),
        _ => said(e.to_string()),
    }
}

/// The picture of the layout `l` as `format`, which is the file's or one that
/// the library makes of it, its rows from `top` on.
fn planned(data: &[u8], t: &Told, l: &Layout, format: PixelFormat, top: usize) -> Result<Planned, Refused> {
    let parsed = parsed(data).map_err(|e| said(e.to_string()))?;
    // (What fits was asked before; the default limits would refuse large pictures.)
    let limits = DecodeLimits {
        max_pixels: t.width as u64 * t.height as u64,
        max_host_allocation_bytes: u64::MAX,
        max_coefficient_bytes: u64::MAX,
        max_compressed_bytes: u64::MAX,
        ..DecodeLimits::default()
    };
    let (w, h) = (t.width as u32, t.height.saturating_sub(top) as u32);
    let mut request = DecodeRequest::new(format).with_limits(limits);
    if top > 0 {
        request = request.with_region(Rect { x: 0, y: top as u32, w, h });
    }
    let plan = prepare_plan(data.len(), &parsed, &request).map_err(failed)?;
    if (plan.output_region.w, plan.output_region.h) != (w, h) {
        return Err(said("the picture has another size than its file says"));
    }
    debug_assert!(l.format == format || l.straight());
    Ok(Planned { parsed, request, plan })
}

impl Planned {
    /// What the library works in on `threads` threads, besides the picture:
    /// rather more than was measured (PHASE6_DESIGN 5.3), from 1,000 to 20,800
    /// pixels a row on 1 to 32 threads. It goes down a picture in bands of 16 rows
    /// or some times that and keeps what is coded of three: on several threads at
    /// as many places as there are rows of tiles for and 256 MB hold.
    fn works_in(&self, t: &Told, threads: usize) -> usize {
        let place = self.works_alone_in(t, threads);
        match threads.min((256 << 20) / place).min(self.parsed.headers.image.tile_heights_mb.len() + 1) {
            0 | 1 => place,
            // (And the stacks of the threads that start for it.)
            places => place * places / 20 * 21 + threads * (128 << 10),
        }
    }

    /// The same when it goes down the picture at one place.
    fn works_alone_in(&self, t: &Told, threads: usize) -> usize {
        let h = &self.parsed.headers;
        let alpha = self.parsed.separate_alpha_headers.is_some() || h.alpha.is_some();
        let (across, rows) = (t.width.div_ceil(16).max(1), t.height.div_ceil(16).max(1));
        let row = across * 256 * 4 * (h.primary.components as usize + alpha as usize);
        let bands = |pixels: usize, most: usize| 3 * (pixels / across).clamp(1, most).min(rows);
        if threads == 1 {
            return row * (bands(128, 16) + 4);
        }
        row * (bands(2048, 8) + 7)
    }

    /// `works_in` as `decode` runs it: on several threads the library counts all that the
    /// pool may have, however many of them were asked for.
    fn works(&self, t: &Told, threads: usize) -> usize {
        self.works_in(t, if threads > 1 { dfv_core::api::pool_threads() } else { 1 })
    }

    /// Decode the picture into `to`, in rows without a gap.
    ///
    /// It can't be stopped, nor say how far it is: 18 megapixels take a tenth of
    /// a second on 16 CPUs and up to half of one on two. (In strips it could, but
    /// reads the tiles above each again: PHASE6_DESIGN 5.3.)
    fn decode(&self, data: &[u8], t: &Told, to: DecodedSamplesMut, threads: usize) -> Result<(), Refused> {
        // (What several threads take isn't known to the byte. A large block that is refused
        // ends the decode, not the program: `memory.rs` in the vendored library.)
        let room = |threads| Some((threads, Room::asking((6 << 20) + self.works(t, threads) as u64)?));
        let no_memory = || Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ));
        let (threads, mut promised) = room(threads).or_else(|| room(1)).ok_or_else(no_memory)?;
        let run =
            |cpu, to: DecodedSamplesMut| decode_cpu_into_with_workspace(data, &self.parsed, &self.plan, &self.request, cpu, &mut CpuDecodeWorkspace::default(), to);
        let cpu = CpuCapabilities::detect();
        let mut to = to;
        for threads in [threads, 1] {
            let to = once_more(&mut to);
            let done = catch_unwind(AssertUnwindSafe(|| match threads {
                1 => run(cpu.on_calling_thread(), to),
                _ => dfv_core::api::pool_for(threads).install(|| run(cpu, to)),
            }));
            match done {
                Ok(done) => return done.map(|_| ()).map_err(failed),
                Err(p) if !p.is::<NoMemory>() => {
                    let e = crate::work::panic_error(p);
                    return Err(if e.kind == ErrorKind::Memory { Refused::Error(e) } else { said(e.reason) });
                }
                Err(_) if threads == 1 => break,
                Err(_) => {
                    // (One thread takes a tenth of it.)
                    drop(promised);
                    promised = room(1).ok_or_else(no_memory)?.1;
                }
            }
        }
        drop(promised);
        Err(no_memory())
    }
}

/// `_codec_jxr` after `jpegxr_decode`: what a reader's samples are.
fn finish(data: &[u8], l: &Layout, width: usize, height: usize, samples: DecodedSamples, via: &'static str) -> Read {
    let fraction = |bits: i32| 2f32.powi(-bits);
    // (Of ink all is needed below.)
    let kept = if l.ink() { (0..l.is.channels as usize).collect() } else { l.pick() };
    let (from, to) = (l.format.channel_count() as usize, &kept[..]);
    let values = match samples {
        DecodedSamples::BitPacked(v) => Values::U8(white(&v, width, height)?),
        DecodedSamples::U8(v) => Values::U8(pick(v, from, to)),
        DecodedSamples::U16(v) => Values::U16(pick(v, from, to)),
        DecodedSamples::F16(v) => Values::F16(pick(v, from, to)),
        DecodedSamples::F32(v) => Values::F32(pick(v, from, to)),
        DecodedSamples::I16(v) => Values::F32(each(&pick(v, from, to), |v| [v as f32 * fraction(13)])?),
        DecodedSamples::I32(v) => Values::F32(each(&pick(v, from, to), |v| [v as f32 * fraction(24)])?),
        // Blue is in the low bits. jxrlib gives each shifted up to 8 or 16.
        DecodedSamples::Rgb555(v) => Values::U8(each(&v, |v| [(v >> 7) as u8 & 0xF8, (v >> 2) as u8 & 0xF8, (v << 3) as u8])?),
        DecodedSamples::Rgb565(v) => Values::U8(each(&v, |v| [(v >> 8) as u8 & 0xF8, (v >> 3) as u8 & 0xFC, (v << 3) as u8])?),
        DecodedSamples::Rgb101010(v) => {
            Values::U16(each(&v, |v| [(v >> 14) as u16 & 0xFFC0, (v >> 4) as u16 & 0xFFC0, (v << 6) as u16])?)
        }
        DecodedSamples::Rgbe(v) => Values::F32(each(&v, |v| {
            let mut light = [0.0; 3];
            rgbe::to_float(v.to_le_bytes(), &mut light);
            light
        })?),
    };
    if l.ink() {
        let depth = l.format.storage_kind().element_bytes() as u32 * 8;
        let rgb = tone::inks_to_rgb8(width, height, kept.len(), &values, depth, false)?;
        let mut got = Got::new(Array { width, height, channels: 3, values: Values::U8(rgb) });
        got.bits = Some(depth as u8);
        got.via = Some(via);
        return Ok(got);
    }
    let mut got = Got::new(Array { width, height, channels: kept.len(), values });
    got.tone = Tone { premultiplied: l.is.premultiplied_alpha, ..Tone::default() };
    got.bits = match l.is.bit_depth {
        AnnexABitDepth::Bit1 => Some(1),
        AnnexABitDepth::I16 => Some(16),
        _ => None,
    };
    got.icc = profile(data, l);
    got.via = Some(via);
    Ok(got)
}

/// The samples `kept` of each `from`, in the same memory.
fn pick<T: Copy + Default>(mut v: Vec<T>, from: usize, kept: &[usize]) -> Vec<T> {
    fn run<T: Copy + Default, const N: usize>(v: &mut [T], from: usize, kept: &[usize]) {
        let kept: [usize; N] = std::array::from_fn(|k| kept[k]);
        for i in 0..v.len() / from {
            let pixel = &v[i * from..][..from];
            let pixel: [T; N] = kept.map(|k| pixel[k]);
            v[i * N..][..N].copy_from_slice(&pixel);
        }
    }
    if kept.iter().copied().eq(0..from) {
        return v;
    }
    match kept.len() {
        1 => run::<T, 1>(&mut v, from, kept),
        3 => run::<T, 3>(&mut v, from, kept),
        4 => run::<T, 4>(&mut v, from, kept),
        5 => run::<T, 5>(&mut v, from, kept),
        n => unreachable!("{n} channels are never kept"),
    }
    v.truncate(v.len() / from * kept.len());
    v
}

/// `N` samples made of each value.
fn each<T: Copy, U: Clone + Default, const N: usize>(v: &[T], f: impl Fn(T) -> [U; N]) -> Result<Vec<U>, Refused> {
    let mut out = zeroed(v.len() * N)?;
    for (to, &v) in out.chunks_exact_mut(N).zip(v) {
        to.clone_from_slice(&f(v));
    }
    Ok(out)
}

/// Black and white: the first pixel in a byte's high bit, rows to a byte.
fn white(v: &[u8], width: usize, height: usize) -> Result<Vec<u8>, Refused> {
    let mut out = zeroed(width * height)?;
    for (to, from) in out.chunks_exact_mut(width.max(1)).zip(v.chunks_exact(width.div_ceil(8).max(1))) {
        for (x, to) in to.iter_mut().enumerate() {
            *to = if from[x / 8] & (0x80 >> (x % 8)) != 0 { 255 } else { 0 };
        }
    }
    Ok(out)
}

// ---- 8-bit colour --------------------------------------------------------------------------

/// A plan of its own for 8-bit colour, which is most files: decoded at the
/// load, into the frame's own rows. The header comes back for any other file
/// (with what `Got` has no place for: the resolution), or one that has to be
/// read at once to know what is wrong with it.
pub(super) fn straight(mut header: Header, budget: Budget) -> Result<Result<(Header, Plan), Header>, Error> {
    let Ok(data) = slurp(&header.file, budget, NAME, true) else { return Ok(Err(header)) };
    header.ppi = resolution(&data);
    let Ok(t) = told(&data, budget) else { return Ok(Err(header)) };
    let Some(l) = t.layout.filter(|l| l.straight() && t.turn == 1) else { return Ok(Err(header)) };
    if t.width == 0 || t.height == 0 {
        return Ok(Err(header));
    }
    let Ok(planned) = planned(&data, &t, &l, PixelFormat::U8(ChannelLayout::Rgb), 0) else { return Ok(Err(header)) };
    header.width = t.width as u32;
    header.height = t.height as u32;
    header.icc = profile(&data, &l);
    header.band_h = BAND;
    let cpus = asked().cpus;
    let order = order(&data, cpus);
    header.how = format!("{NAME} via {}", order[0]);
    let decode = Box::new(Straight { data, told: t, planned, order, several: several(cpus, ONE_EACH), by: OnceLock::new() });
    Ok(Ok((header, Plan::Whole { decode, scratch: 0 })))
}

/// An 8-bit colour file to decode at load.
struct Straight {
    data: Mapped,
    told: Told,
    planned: Planned,
    /// Whether the library is to use other threads than the caller's.
    several: bool,
    /// Who is to read it, and who did.
    order: &'static [&'static str],
    by: OnceLock<&'static str>,
}

impl Whole for Straight {
    fn spreads(&self) -> bool {
        self.order[0] == LIBRARY && threads(&self.told, self.several) > 1
    }

    fn holds(&self) -> u64 {
        let t = &self.told;
        let holds = match self.order[0] {
            #[cfg(windows)]
            wic::NAME => wic::holds(t.width, t.height) + t.layout.filter(|l| l.stored() > 3).map_or(0, |l| t.width * t.height * l.stored()),
            _ => self.planned.works(t, threads(t, self.several)),
        };
        holds as u64
    }

    fn decode(&self, out: &mut [u8], _cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        let t = &self.told;
        if out.len() != t.width * t.height * 3 {
            return Err(Error::internal("the frame and the picture differ in size"));
        }
        let mut words = Vec::new();
        for (i, &name) in self.order.iter().enumerate() {
            if i > 0 {
                next_reader();
            }
            let read = match name {
                #[cfg(windows)]
                wic::NAME => wic::straight(&self.data, out),
                _ => self.planned.decode(&self.data, t, DecodedSamplesMut::U8(out), threads(t, self.several && workers > 1)),
            };
            match read {
                Ok(()) => {
                    let _ = self.by.set(name);
                    return Ok(None);
                }
                Err(Refused::Error(e)) => return Err(e),
                Err(Refused::Said(why)) => words.push(format!("{name}: {why}")),
                Err(Refused::Unidentified) => {}
            }
        }
        Err(Error::unreadable(messages::unreadable_kind(Some(NAME)), words).final_())
    }

    fn how(&self) -> Option<String> {
        self.by.get().map(|by| format!("{NAME} via {by}"))
    }
}

#[cfg(test)]
mod tests;
