//! JPEG XR: `_codec_jxr` (formats.py:635-657) with Windows' own JPEG XR
//! codec in place of jxrlib for every layout (PHASE5_DESIGN 4.9): the frame
//! copied in its own format, then Python's channel rules: CMYK to RGB by
//! `_inks_to_rgb8`; colour (or grey) and, when the file says it has one,
//! the last channel as alpha; premultiplied when imagecodecs' name for the
//! layout says "PRGBA" (its names leave the BGR layouts unnamed, so a
//! premultiplied BGRA file is read as plain alpha, as Python reads it).
//!
//! The layouts read are those jxrlib and Windows' own encoder write, each
//! checked against Python (tests/rare.rs): grey, RGB and RGBA at 8 and 16
//! bits and in half and full floats, BGR, BGRA and their padded and packed
//! forms (BGR555, BGR565, BGR101010), black and white, CMYK, and jxrlib's
//! N-channel layouts. Two of them, in which Windows' codec finds no frame
//! (GetFrameCount 0), are dropped (4.10): 8-bit RGBA and 32-bit float RGB as
//! jxrlib writes them (checked 2026-12-21); and so are the layouts no
//! writer here can make, so that no sample of them can be checked against
//! Python ([`UNCHECKED`]). A layout neither list names is Windows' codec's
//! to convert (the "Windows codecs" reader after this one).
//!
//! A file whose directory points past its end is Damaged ("incomplete"):
//! Python shows what jxrlib decodes of it with a warning, or jxrlib's
//! refusal; Windows' codec refuses it (4.9's listed deviation). A file that
//! ends inside its directory is refused as jxrlib refuses it.

use super::super::{dropped, incomplete, slurp_room, tone, zeroed, Array, Got, Read, Tone, Values};
use crate::budget::Budget;
use super::{cut_short, tags};
use crate::small::wic::{self, Failed};
use crate::small::{decodes, fits_room, said, Refused};
use crate::sniff::Kind;
use windows::core::GUID;
use windows::Win32::Graphics::Imaging::*;

/// The type of the samples jpegxr_decode gives for a layout.
#[derive(Clone, Copy, PartialEq)]
enum Sample {
    /// numpy's bool (one bit a pixel in the file): 0 or 255 here, 1 bit deep.
    Bool,
    U8,
    U16,
    F16,
    F32,
}

impl Sample {
    fn bytes(self) -> usize {
        match self {
            Sample::Bool | Sample::U8 => 1,
            Sample::U16 | Sample::F16 => 2,
            Sample::F32 => 4,
        }
    }
}

/// How Windows' codec stores a pixel of a layout.
#[derive(Clone, Copy, PartialEq)]
enum Store {
    /// `n` samples of the layout's type; with `bgr`, the first three are
    /// blue, green and red (jxrlib gives them as red, green and blue).
    /// Samples past the channels jxrlib gives are padding.
    Samples { n: usize, bgr: bool },
    /// 16 bits, blue in the low 5, then green (5 or 6) and red (5);
    /// jxrlib gives each shifted up to 8 bits.
    Bgr555,
    Bgr565,
    /// 32 bits, blue in the low 10, then green and red; jxrlib gives each
    /// shifted up to 16 bits.
    Bgr101010,
    /// One bit a pixel, the first pixel in the high bit, rows to a byte.
    Bits1,
}

/// A layout read here: Windows' format, imagecodecs' name for it ("" where
/// its `PF` enum has none, so `head["pixelformat"]` is None), how Windows
/// stores it, the channels jpegxr_decode gives and their type, whether the
/// file says the last is alpha (jxrlib's `hasalpha`), and whether it is ink
/// (CMYK).
struct Layout {
    guid: GUID,
    name: &'static str,
    store: Store,
    count: usize,
    sample: Sample,
    alpha: bool,
    cmyk: bool,
}

const fn plain(guid: GUID, name: &'static str, count: usize, sample: Sample, alpha: bool) -> Layout {
    Layout { guid, name, store: Store::Samples { n: count, bgr: false }, count, sample, alpha, cmyk: false }
}

const fn stored(guid: GUID, name: &'static str, store: Store, count: usize, sample: Sample, alpha: bool) -> Layout {
    Layout { guid, name, store, count, sample, alpha, cmyk: false }
}

const fn ink(guid: GUID, name: &'static str, count: usize, sample: Sample, alpha: bool) -> Layout {
    Layout { guid, name, store: Store::Samples { n: count, bgr: false }, count, sample, alpha, cmyk: true }
}

const fn bgr(n: usize, yes: bool) -> Store {
    Store::Samples { n, bgr: yes }
}

const LAYOUTS: [Layout; 51] = [
    plain(GUID_WICPixelFormat8bppGray, "Format8bppGray", 1, Sample::U8, false),
    plain(GUID_WICPixelFormat16bppGray, "Format16bppGray", 1, Sample::U16, false),
    plain(GUID_WICPixelFormat16bppGrayHalf, "Format16bppGrayHalf", 1, Sample::F16, false),
    plain(GUID_WICPixelFormat32bppGrayFloat, "Format32bppGrayFloat", 1, Sample::F32, false),
    stored(GUID_WICPixelFormatBlackWhite, "", Store::Bits1, 1, Sample::Bool, false),
    plain(GUID_WICPixelFormat24bppRGB, "Format24bppRGB", 3, Sample::U8, false),
    plain(GUID_WICPixelFormat48bppRGB, "Format48bppRGB", 3, Sample::U16, false),
    plain(GUID_WICPixelFormat48bppRGBHalf, "Format48bppRGBHalf", 3, Sample::F16, false),
    plain(GUID_WICPixelFormat96bppRGBFloat, "Format96bppRGBFloat", 3, Sample::F32, false),
    stored(GUID_WICPixelFormat128bppRGBFloat, "", bgr(4, false), 3, Sample::F32, false),
    plain(GUID_WICPixelFormat32bppRGBA, "Format32bppRGBA", 4, Sample::U8, true),
    plain(GUID_WICPixelFormat64bppRGBA, "Format64bppRGBA", 4, Sample::U16, true),
    plain(GUID_WICPixelFormat64bppPRGBA, "Format64bppPRGBA", 4, Sample::U16, true),
    plain(GUID_WICPixelFormat64bppRGBAHalf, "Format64bppRGBAHalf", 4, Sample::F16, true),
    plain(GUID_WICPixelFormat128bppRGBAFloat, "Format128bppRGBAFloat", 4, Sample::F32, true),
    plain(GUID_WICPixelFormat128bppPRGBAFloat, "Format128bppPRGBAFloat", 4, Sample::F32, true),
    stored(GUID_WICPixelFormat24bppBGR, "", bgr(3, true), 3, Sample::U8, false),
    stored(GUID_WICPixelFormat32bppBGR, "", bgr(4, true), 3, Sample::U8, false),
    stored(GUID_WICPixelFormat32bppBGRA, "", bgr(4, true), 4, Sample::U8, true),
    stored(GUID_WICPixelFormat32bppPBGRA, "", bgr(4, true), 4, Sample::U8, true),
    stored(GUID_WICPixelFormat16bppBGR555, "", Store::Bgr555, 3, Sample::U8, false),
    stored(GUID_WICPixelFormat16bppBGR565, "", Store::Bgr565, 3, Sample::U8, false),
    stored(GUID_WICPixelFormat32bppBGR101010, "", Store::Bgr101010, 3, Sample::U16, false),
    ink(GUID_WICPixelFormat32bppCMYK, "Format32bppCMYK", 4, Sample::U8, false),
    ink(GUID_WICPixelFormat64bppCMYK, "Format64bppCMYK", 4, Sample::U16, false),
    ink(GUID_WICPixelFormat40bppCMYKAlpha, "Format40bppCMYKAlpha", 5, Sample::U8, true),
    ink(GUID_WICPixelFormat80bppCMYKAlpha, "Format80bppCMYKAlpha", 5, Sample::U16, true),
    // jxrlib's N-channel layouts (photometric NCH): Python keeps the first
    // three and, with alpha, the last.
    plain(GUID_WICPixelFormat24bpp3Channels, "Format24bpp3Channels", 3, Sample::U8, false),
    plain(GUID_WICPixelFormat32bpp4Channels, "Format32bpp4Channels", 4, Sample::U8, false),
    plain(GUID_WICPixelFormat40bpp5Channels, "Format40bpp5Channels", 5, Sample::U8, false),
    plain(GUID_WICPixelFormat48bpp6Channels, "Format48bpp6Channels", 6, Sample::U8, false),
    plain(GUID_WICPixelFormat56bpp7Channels, "Format56bpp7Channels", 7, Sample::U8, false),
    plain(GUID_WICPixelFormat64bpp8Channels, "Format64bpp8Channels", 8, Sample::U8, false),
    plain(GUID_WICPixelFormat32bpp3ChannelsAlpha, "Format32bpp3ChannelsAlpha", 4, Sample::U8, true),
    plain(GUID_WICPixelFormat40bpp4ChannelsAlpha, "Format40bpp4ChannelsAlpha", 5, Sample::U8, true),
    plain(GUID_WICPixelFormat48bpp5ChannelsAlpha, "Format48bpp5ChannelsAlpha", 6, Sample::U8, true),
    plain(GUID_WICPixelFormat56bpp6ChannelsAlpha, "Format56bpp6ChannelsAlpha", 7, Sample::U8, true),
    plain(GUID_WICPixelFormat64bpp7ChannelsAlpha, "Format64bpp7ChannelsAlpha", 8, Sample::U8, true),
    plain(GUID_WICPixelFormat72bpp8ChannelsAlpha, "Format72bpp8ChannelsAlpha", 9, Sample::U8, true),
    plain(GUID_WICPixelFormat48bpp3Channels, "Format48bpp3Channels", 3, Sample::U16, false),
    plain(GUID_WICPixelFormat64bpp4Channels, "Format64bpp4Channels", 4, Sample::U16, false),
    plain(GUID_WICPixelFormat80bpp5Channels, "Format80bpp5Channels", 5, Sample::U16, false),
    plain(GUID_WICPixelFormat96bpp6Channels, "Format96bpp6Channels", 6, Sample::U16, false),
    plain(GUID_WICPixelFormat112bpp7Channels, "Format112bpp7Channels", 7, Sample::U16, false),
    plain(GUID_WICPixelFormat128bpp8Channels, "Format128bpp8Channels", 8, Sample::U16, false),
    plain(GUID_WICPixelFormat64bpp3ChannelsAlpha, "Format64bpp3ChannelsAlpha", 4, Sample::U16, true),
    plain(GUID_WICPixelFormat80bpp4ChannelsAlpha, "Format80bpp4ChannelsAlpha", 5, Sample::U16, true),
    plain(GUID_WICPixelFormat96bpp5ChannelsAlpha, "Format96bpp5ChannelsAlpha", 6, Sample::U16, true),
    plain(GUID_WICPixelFormat112bpp6ChannelsAlpha, "Format112bpp6ChannelsAlpha", 7, Sample::U16, true),
    plain(GUID_WICPixelFormat128bpp7ChannelsAlpha, "Format128bpp7ChannelsAlpha", 8, Sample::U16, true),
    plain(GUID_WICPixelFormat144bpp8ChannelsAlpha, "Format144bpp8ChannelsAlpha", 9, Sample::U16, true),
];

/// The JPEG XR layouts jxrlib reads that neither jxrlib's encoder (as
/// imagecodecs drives it) nor Windows' (through WPF) writes, so that no
/// sample can be made here to check them against Python: dropped (4.10),
/// under these words.
const UNCHECKED: [(GUID, &str); 14] = [
    (GUID_WICPixelFormat16bppGrayFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat32bppGrayFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat48bppRGBFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat48bppBGRFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat64bppRGBFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat64bppRGBAFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat64bppBGRAFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat96bppRGBFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat128bppRGBFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat128bppRGBAFixedPoint, "fixed-point"),
    (GUID_WICPixelFormat32bppRGBE, "shared-exponent (RGBE)"),
    (GUID_WICPixelFormat64bppRGBHalf, "padded 16-bit float RGB"),
    (GUID_WICPixelFormat64bppPRGBAHalf, "premultiplied 16-bit float RGBA"),
    (GUID_WICPixelFormat32bppPRGBA, "premultiplied 8-bit RGBA"),
];

impl Layout {
    /// Bits a pixel as Windows' codec stores it.
    fn bits(&self) -> usize {
        match self.store {
            Store::Samples { n, .. } => n * self.sample.bytes() * 8,
            Store::Bgr555 | Store::Bgr565 => 16,
            Store::Bgr101010 => 32,
            Store::Bits1 => 1,
        }
    }

    /// `_codec_header`'s bytes a pixel: jpegxr_info's channels and dtype.
    fn native(&self) -> usize {
        self.count * self.sample.bytes()
    }

    /// The layout in words: "8-bit RGBA", "32-bit float RGB", "16-bit CMYK".
    fn plain(&self) -> String {
        let depth = match self.sample {
            Sample::Bool => "1-bit",
            Sample::U8 => "8-bit",
            Sample::U16 => "16-bit",
            Sample::F16 => "16-bit float",
            Sample::F32 => "32-bit float",
        };
        let colours = match (self.cmyk, self.count, self.alpha) {
            (true, _, true) => "CMYK and alpha",
            (true, _, false) => "CMYK",
            (false, 1, _) => "grey",
            (false, _, true) => "RGBA",
            (false, _, false) => "RGB",
        };
        format!("{depth} {colours}")
    }
}

fn find(guid: &GUID) -> Option<&'static Layout> {
    LAYOUTS.iter().find(|l| l.guid == *guid)
}

fn unchecked(guid: &GUID) -> Option<&'static str> {
    UNCHECKED.iter().find(|u| u.0 == *guid).map(|u| u.1)
}

/// Channels `pick` (of those jpegxr_decode gives) of every pixel of the
/// frame Windows' codec decoded, `width` pixels a row, as jpegxr_decode
/// gives them.
fn values(bytes: &[u8], width: usize, height: usize, l: &Layout, pick: &[usize]) -> Result<Values, Refused> {
    let n = width * height;
    let c = pick.len();
    let stride = (width * l.bits()).div_ceil(8);
    // the byte offset of sample `k` (a channel jpegxr_decode gives) of pixel `i`
    let at = |i: usize, k: usize| match l.store {
        Store::Samples { n, bgr } => {
            let k = if bgr && k < 3 { 2 - k } else { k };
            (i * n + k) * l.sample.bytes()
        }
        _ => unreachable!("packed layouts are read whole"),
    };
    let le16 = |o: usize| u16::from_le_bytes([bytes[o], bytes[o + 1]]);
    macro_rules! fill {
        ($t:ty, $get:expr) => {{
            let mut v = zeroed::<$t>(n * c)?;
            for i in 0..n {
                for (j, &k) in pick.iter().enumerate() {
                    v[i * c + j] = $get(i, k);
                }
            }
            v
        }};
    }
    Ok(match (l.store, l.sample) {
        (Store::Bits1, _) => Values::U8(fill!(u8, |i: usize, _k: usize| {
            let (y, x) = (i / width, i % width);
            if bytes[y * stride + x / 8] & (0x80 >> (x % 8)) != 0 { 255 } else { 0 }
        })),
        (Store::Bgr555, _) => Values::U8(fill!(u8, |i: usize, k: usize| {
            let w = le16(i * 2);
            (((w >> (10 - 5 * k)) & 0x1F) << 3) as u8
        })),
        (Store::Bgr565, _) => Values::U8(fill!(u8, |i: usize, k: usize| {
            let w = le16(i * 2);
            match k {
                0 => ((w >> 11) << 3) as u8,
                1 => (((w >> 5) & 0x3F) << 2) as u8,
                _ => ((w & 0x1F) << 3) as u8,
            }
        })),
        (Store::Bgr101010, _) => Values::U16(fill!(u16, |i: usize, k: usize| {
            let w = u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
            (((w >> (20 - 10 * k)) & 0x3FF) << 6) as u16
        })),
        (_, Sample::Bool | Sample::U8) => Values::U8(fill!(u8, |i: usize, k: usize| bytes[at(i, k)])),
        (_, Sample::U16) => Values::U16(fill!(u16, |i: usize, k: usize| le16(at(i, k)))),
        (_, Sample::F16) => Values::F16(fill!(u16, |i: usize, k: usize| le16(at(i, k)))),
        (_, Sample::F32) => Values::F32(fill!(f32, |i: usize, k: usize| {
            let o = at(i, k);
            f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap())
        })),
    })
}

/// The words of a failure of Windows' codec.
fn failed(f: Failed) -> Refused {
    match f {
        Failed::Hresult(..) => said(wic::plain_failed(&f)),
        // a layout neither list names: Windows' friendly name ("32bpp RGBA1010102")
        Failed::NotPorted(name) if name.contains("bpp") => said(format!("Windows' codec gives its pixels as {name}, which this viewer doesn't read")),
        Failed::NotPorted(why) => said(why),
        f => wic::refused(f),
    }
}

/// The pixel format a JPEG XR file's directory names (tag 0xBC01: 16 bytes,
/// a GUID as Windows stores one).
fn pixel_format(data: &[u8]) -> Option<GUID> {
    let all = tags(data)?;
    let e = all.iter().find(|e| e.0 == 0xBC01)?;
    if e.1 != 1 || e.2 != 16 {
        return None;
    }
    let b = data.get(e.3 as usize..e.3 as usize + 16)?;
    Some(GUID::from_values(
        u32::from_le_bytes(b[0..4].try_into().ok()?),
        u16::from_le_bytes(b[4..6].try_into().ok()?),
        u16::from_le_bytes(b[6..8].try_into().ok()?),
        b[8..16].try_into().ok()?,
    ))
}

/// jxrlib's refusal of a file that ends inside its own directory, where
/// `_jxr_cut_short` meets struct.error. (jxrlib says WMP_errFail instead
/// for some cuts inside the entries after the fourth; GATE1 1.4 item 27.)
const DIRECTORY_CUT: &str = "PKCodecFactory_CreateDecoderFromBytes returned WMP_errUnsupportedFormat";

/// `jpegxr_decode` (by Windows' codec) and `_codec_jxr`.
pub fn read(data: &[u8], budget: Budget) -> Read {
    slurp_room(data, budget, "JPEG XR")?;
    // `_codec_header`'s room check, from the directory jpegxr_info reads.
    let Some(tags) = tags(data) else {
        return Err(said(DIRECTORY_CUT));
    };
    let tag = |t: u16| tags.iter().rev().find(|e| e.0 == t).map(|e| e.3);
    let named = pixel_format(data);
    let room = |l: &Layout, w: usize, h: usize| {
        fits_room(w, h, l.native(), budget, "JPEG XR")?;
        // (Windows' pixels, and the values made of them.)
        decodes(w, h, w as u128 * h as u128 * 2 * l.native().max(l.bits().div_ceil(8)) as u128)
    };
    if let (Some(l), Some(w), Some(h)) = (named.as_ref().and_then(find), tag(0xBC80), tag(0xBC81)) {
        room(l, w as usize, h as usize)?;
    }
    if let Some(words) = named.as_ref().and_then(unchecked) {
        return Err(dropped(Kind::JpegXr, &format!("{words} JPEG XR")));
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
        return Err(incomplete("JPEG XR", data.len() as u64, need));
    }
    let bits = |g: &GUID| find(g).map(Layout::bits);
    let check = |g: &GUID, w: usize, h: usize| {
        room(find(g).expect("bits() named it"), w, h).map_err(|r| match r {
            Refused::Error(e) if e.kind == crate::ErrorKind::TooBig => Failed::TooBig(e.reason),
            _ => Failed::Memory,
        })
    };
    let frame = wic::decode_native(data, bits, check).map_err(|f| match (&f, named.as_ref().and_then(find)) {
        // Windows' codec opens the file and finds no frame of this layout
        // (8-bit RGBA and 32-bit float RGB, as jxrlib writes them): dropped.
        (Failed::NotPorted(why), Some(l)) if why == wic::NO_FRAME => dropped(Kind::JpegXr, &format!("{} JPEG XR", l.plain())),
        _ => failed(f),
    })?;
    let l = find(&frame.native).expect("decode_native read it");
    let (width, height) = (frame.width, frame.height);
    let via = (l.name == "Format24bppRGB").then_some("Windows codecs");
    if l.cmyk {
        let depth = l.sample.bytes() as u32 * 8;
        let all: Vec<usize> = (0..l.count).collect();
        let inks = values(&frame.bytes, width, height, l, &all)?;
        drop(frame);
        let rgb = tone::inks_to_rgb8(width, height, l.count, &inks, depth, false)?;
        let mut got = Got::new(Array { width, height, channels: 3, values: Values::U8(rgb) });
        got.bits = Some(depth as u8);
        return Ok(got);
    }
    let colours = if l.count >= 3 { 3 } else { 1 };
    let mut pick: Vec<usize> = (0..colours).collect();
    if l.alpha && l.count > colours {
        pick.push(l.count - 1);
    }
    let v = values(&frame.bytes, width, height, l, &pick)?;
    drop(frame);
    let mut got = Got::new(Array { width, height, channels: pick.len(), values: v });
    got.tone = Tone { premultiplied: l.name.contains("PRGBA"), ..Tone::default() };
    got.via = via;
    if l.sample == Sample::Bool {
        got.bits = Some(1);
    }
    Ok(got)
}

/// `_read_wic` after imagecodecs gave up: Windows' codec through its
/// format converter, "JPEG XR via Windows codecs".
pub fn read_wic(data: &[u8], budget: Budget) -> Read {
    let (d, label) = wic::read_wic_words(data, ".jxr", budget)?;
    let values = match d.samples {
        crate::small::Samples::U8(v) => Values::U8(v),
        crate::small::Samples::U16(v) => Values::U16(v),
    };
    let mut got = Got::new(Array { width: d.width, height: d.height, channels: d.channels, values });
    got.kind = Some(label);
    got.via = Some("Windows codecs");
    Ok(got)
}
