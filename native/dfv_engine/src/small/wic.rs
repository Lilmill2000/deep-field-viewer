//! Windows' own codecs (WIC; SPEED_PLAN 1.7, T17): what Python reads with
//! `imagecodecs.wic_decode` (formats.py `_read_wic`, and `_codec_jxr`'s
//! short cut for 8-bit RGB JPEG XR).
//!
//! The steps are imagecodecs' own (3rdparty/wic/wic.cpp, `wic_get_info` and
//! `wic_copy_pixels`): a stream over the file's bytes, a decoder from it
//! (`WICDecodeMetadataCacheOnDemand`, no vendor), frame 0, and its pixels
//! either copied as they are (when the frame's format is already the one
//! wanted) or through a format converter (`WICBitmapDitherTypeNone`, no
//! palette, alpha threshold 0, `WICBitmapPaletteTypeCustom`).
//!
//! imagecodecs picks the format wanted from the frame's channel count and
//! masks. Here only the frame formats listed in [`target`] are read, each
//! checked against imagecodecs (tests/wic.rs); any other is refused, and
//! the engine says needs_fallback.
//!
//! **HEIC** (PHASE5_DESIGN 4.2, P5-2). The file's boxes (`isobmff.rs`) give
//! the profile, as Python's libvips header does, and, for the files whose
//! picture they foresee (8-bit colour, no alpha, a turn and crop Windows is
//! known to apply), the size at open: the picture is then decoded at load
//! straight into the frame ([`HeicWhole`]). Since P5-2b that is the engine's
//! own work (`heic.rs`: the tiles through Windows' HEVC decoder, the colours
//! by `nv12.rs`) wherever it can do it; what it leaves, and any picture it
//! fails on, Windows' HEIF codec decodes into the frame from its first row.
//! Any other HEIC is decoded at open as Python decodes it. Where Windows'
//! codec fails, the words are Python's, naming the Store extensions that are
//! missing ([`store_package`]).
//!
//! **Loaded on first use.** Nothing here is linked at start-up: ole32.dll
//! (and advapi32.dll for the Store check) is loaded with `LoadLibraryExW`
//! the first time a file needs it, and windowscodecs.dll by COM when the
//! factory is made. Every COM call goes straight through the interface's
//! table, so no HRESULT is turned into a `windows::core::Error` (that would
//! link oleaut32.dll's `GetErrorInfo`). The work runs on a thread of its
//! own, in the multithreaded apartment, so the caller's COM state is never
//! touched.

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;

use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

/// What `wic_decode` hands back for frame 0, before formats.py's own steps.
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// 1, 3 or 4.
    pub channels: usize,
    /// 8 or 16 bits per sample.
    pub bits: usize,
    /// `wic_info`'s "format": the container's name (wic.cpp `container_name`).
    pub family: &'static str,
    /// `wic_info`'s "pixelformat": Windows' friendly name of the frame's format.
    pub layout: String,
    /// The frame's own format.
    pub native: GUID,
    /// Native-endian samples, rows of `width * channels` samples.
    pub samples: Vec<u8>,
}

/// Why no frame came back.
#[derive(Debug)]
pub enum Failed {
    /// A COM call failed with this HRESULT (`wic_decode failed (HRESULT ..)`).
    Hresult(&'static str, i32),
    /// ole32.dll or the factory is not there.
    NoCom(String),
    /// A frame format this port does not follow, or a container it does not name.
    NotPorted(String),
    /// The caller's room check refused the picture: its words (`_check_room`'s TooBig).
    TooBig(String),
    /// The pixels could not be given memory (Python's MemoryError).
    Memory,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Hresult(what, hr) => write!(f, "{what} failed (HRESULT 0x{:08X})", *hr as u32),
            Failed::NoCom(why) | Failed::NotPorted(why) | Failed::TooBig(why) => f.write_str(why),
            Failed::Memory => f.write_str("not enough memory"),
        }
    }
}

/// The format imagecodecs asks for, and its channels and bits per sample,
/// for the frame formats this port reads (wic.cpp `determine_target_format`:
/// the six it copies as they are; grey below 8 bits to 8-bit grey; palettes
/// and 8-bit colour without alpha to 24bppRGB; 8-bit colour with alpha,
/// premultiplied or not, and 8-bit CMYK, with alpha or without, to 32bppRGBA).
pub fn target(native: &GUID) -> Option<(GUID, usize, usize)> {
    let n = *native;
    let same = [
        (GUID_WICPixelFormat8bppGray, 1, 8),
        (GUID_WICPixelFormat16bppGray, 1, 16),
        (GUID_WICPixelFormat24bppRGB, 3, 8),
        (GUID_WICPixelFormat48bppRGB, 3, 16),
        (GUID_WICPixelFormat32bppRGBA, 4, 8),
        (GUID_WICPixelFormat64bppRGBA, 4, 16),
    ];
    if let Some(&(g, c, b)) = same.iter().find(|(g, _, _)| *g == n) {
        return Some((g, c, b));
    }
    let grey8 = [GUID_WICPixelFormatBlackWhite, GUID_WICPixelFormat2bppGray, GUID_WICPixelFormat4bppGray];
    let rgb24 = [
        GUID_WICPixelFormat1bppIndexed,
        GUID_WICPixelFormat2bppIndexed,
        GUID_WICPixelFormat4bppIndexed,
        GUID_WICPixelFormat8bppIndexed,
        GUID_WICPixelFormat24bppBGR,
        GUID_WICPixelFormat32bppBGR,
        GUID_WICPixelFormat16bppBGR555,
        GUID_WICPixelFormat16bppBGR565,
    ];
    let rgba32 = [
        GUID_WICPixelFormat32bppBGRA,
        GUID_WICPixelFormat32bppPBGRA,
        GUID_WICPixelFormat32bppPRGBA,
        GUID_WICPixelFormat32bppCMYK,
        GUID_WICPixelFormat40bppCMYKAlpha,
    ];
    if grey8.contains(&n) {
        Some((GUID_WICPixelFormat8bppGray, 1, 8))
    } else if rgb24.contains(&n) {
        Some((GUID_WICPixelFormat24bppRGB, 3, 8))
    } else if rgba32.contains(&n) {
        Some((GUID_WICPixelFormat32bppRGBA, 4, 8))
    } else {
        None
    }
}

/// wic.cpp `container_name` for the containers it names itself.
fn container_name(g: &GUID) -> Option<&'static str> {
    let names = [
        (GUID_ContainerFormatBmp, "bmp"),
        (GUID_ContainerFormatPng, "png"),
        (GUID_ContainerFormatIco, "ico"),
        (GUID_ContainerFormatJpeg, "jpeg"),
        (GUID_ContainerFormatTiff, "tiff"),
        (GUID_ContainerFormatGif, "gif"),
        (GUID_ContainerFormatWmp, "wmp"),
        (GUID_ContainerFormatDds, "dds"),
        (GUID_ContainerFormatAdng, "dng"),
        (GUID_ContainerFormatHeif, "heif"),
        (GUID_ContainerFormatWebp, "webp"),
        (GUID_ContainerFormatRaw, "raw"),
    ];
    names.iter().find(|(c, _)| c == g).map(|(_, n)| *n)
}

type CoInitializeEx = unsafe extern "system" fn(*const c_void, u32) -> HRESULT;
type CoUninitialize = unsafe extern "system" fn();
type CoCreateInstance = unsafe extern "system" fn(*const GUID, *mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT;

pub(super) struct Ole {
    init: CoInitializeEx,
    uninit: CoUninitialize,
    create: CoCreateInstance,
}

/// A system DLL, loaded the first time it is wanted.
pub(super) fn system_dll(name: &str) -> Result<windows::Win32::Foundation::HMODULE, String> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a nul-terminated name; only System32 is searched.
    unsafe { LoadLibraryExW(windows::core::PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
        .map_err(|e| format!("{name} could not be loaded (HRESULT 0x{:08X})", e.code().0 as u32))
}

/// ole32.dll's three functions, loaded the first time they are wanted (and
/// kept: COM is not unloaded).
fn ole() -> Result<&'static Ole, Failed> {
    static OLE: OnceLock<Result<Ole, String>> = OnceLock::new();
    OLE.get_or_init(|| unsafe {
        let lib = system_dll("ole32.dll")?;
        let get = |f: &[u8]| GetProcAddress(lib, windows::core::PCSTR(f.as_ptr()));
        match (get(b"CoInitializeEx\0"), get(b"CoUninitialize\0"), get(b"CoCreateInstance\0")) {
            (Some(i), Some(u), Some(c)) => Ok(Ole {
                init: std::mem::transmute::<unsafe extern "system" fn() -> isize, CoInitializeEx>(i),
                uninit: std::mem::transmute::<unsafe extern "system" fn() -> isize, CoUninitialize>(u),
                create: std::mem::transmute::<unsafe extern "system" fn() -> isize, CoCreateInstance>(c),
            }),
            _ => Err("ole32.dll lacks CoCreateInstance".to_string()),
        }
    })
    .as_ref()
    .map_err(|e| Failed::NoCom(e.clone()))
}

const COINIT_MULTITHREADED: u32 = 0;
const CLSCTX_INPROC_SERVER: u32 = 1;

pub(super) fn check(what: &'static str, hr: HRESULT) -> Result<(), Failed> {
    if hr.0 < 0 {
        Err(Failed::Hresult(what, hr.0))
    } else {
        Ok(())
    }
}

/// `work` on a thread of its own in the multithreaded apartment.
pub(super) fn in_apartment<T: Send>(work: impl FnOnce(&Ole) -> Result<T, Failed> + Send) -> Result<T, Failed> {
    let ole = ole()?;
    std::thread::scope(|s| {
        s.spawn(|| unsafe {
            let hr = (ole.init)(std::ptr::null(), COINIT_MULTITHREADED);
            check("CoInitializeEx", hr)?;
            let got = work(ole);
            (ole.uninit)();
            got
        })
        .join()
        .unwrap_or_else(|_| Err(Failed::NoCom("the Windows codec thread panicked".to_string())))
    })
}

/// Frame 0 of a file, opened by Windows' codec: its facts, and the objects
/// that keep it alive (the stream reads `data`, which must outlive it).
struct Opened {
    frame: IWICBitmapFrameDecode,
    _decoder: IWICBitmapDecoder,
    _stream: IWICStream,
    factory: IWICImagingFactory,
    native: GUID,
    width: usize,
    height: usize,
    family: &'static str,
    layout: String,
}

/// Where `CopyPixels` reads from: the frame itself, or a format converter over it.
struct Source {
    _conv: Option<IWICFormatConverter>,
    raw: *mut c_void,
    copy: unsafe extern "system" fn(*mut c_void, *const WICRect, u32, u32, *mut u8) -> HRESULT,
}

impl Opened {
    /// Open frame 0 of `data` (imagecodecs' steps up to its `wic_info`).
    unsafe fn new(ole: &Ole, data: &[u8]) -> Result<Opened, Failed> {
        unsafe {
            let mut p = null_mut();
            check(
                "CoCreateInstance",
                (ole.create)(&CLSID_WICImagingFactory, null_mut(), CLSCTX_INPROC_SERVER, &IWICImagingFactory::IID, &mut p),
            )?;
            let factory = IWICImagingFactory::from_raw(p);
            let fv = factory.vtable();

            let mut p = null_mut();
            check("CreateStream", (fv.CreateStream)(factory.as_raw(), &mut p))?;
            let stream = IWICStream::from_raw(p);
            let len = u32::try_from(data.len()).map_err(|_| Failed::NotPorted("the file is 4 GB or more".to_string()))?;
            check("InitializeFromMemory", (stream.vtable().InitializeFromMemory)(stream.as_raw(), data.as_ptr(), len))?;

            let mut p = null_mut();
            check(
                "CreateDecoderFromStream",
                (fv.CreateDecoderFromStream)(factory.as_raw(), stream.as_raw(), std::ptr::null(), WICDecodeMetadataCacheOnDemand, &mut p),
            )?;
            let decoder = IWICBitmapDecoder::from_raw(p);
            let dv = decoder.vtable();
            let mut frames = 0u32;
            check("GetFrameCount", (dv.GetFrameCount)(decoder.as_raw(), &mut frames))?;
            if frames == 0 {
                return Err(Failed::NotPorted(NO_FRAME.to_string()));
            }
            let mut container = GUID::zeroed();
            check("GetContainerFormat", (dv.GetContainerFormat)(decoder.as_raw(), &mut container))?;
            let family = container_name(&container)
                .ok_or_else(|| Failed::NotPorted(format!("a container this port does not name ({container:?})")))?;
            let mut p = null_mut();
            check("GetFrame", (dv.GetFrame)(decoder.as_raw(), 0, &mut p))?;
            let frame = IWICBitmapFrameDecode::from_raw(p);
            let sv = &frame.vtable().base__;
            let mut native = GUID::zeroed();
            check("GetPixelFormat", (sv.GetPixelFormat)(frame.as_raw(), &mut native))?;
            let (mut w, mut h) = (0u32, 0u32);
            check("GetSize", (sv.GetSize)(frame.as_raw(), &mut w, &mut h))?;
            let layout = friendly_name(&factory, &native)?;
            Ok(Opened {
                frame,
                _decoder: decoder,
                _stream: stream,
                factory,
                native,
                width: w as usize,
                height: h as usize,
                family,
                layout,
            })
        }
    }

    /// The source to copy `want` from: the frame when it is in that format
    /// already, else a format converter over it (imagecodecs' settings).
    unsafe fn source(&self, want: &GUID) -> Result<Source, Failed> {
        unsafe {
            if self.native == *want {
                return Ok(Source { _conv: None, raw: self.frame.as_raw(), copy: self.frame.vtable().base__.CopyPixels });
            }
            let mut p = null_mut();
            check("CreateFormatConverter", (self.factory.vtable().CreateFormatConverter)(self.factory.as_raw(), &mut p))?;
            let conv = IWICFormatConverter::from_raw(p);
            let cv = conv.vtable();
            check(
                "Initialize",
                (cv.Initialize)(conv.as_raw(), self.frame.as_raw(), want, WICBitmapDitherTypeNone, null_mut(), 0.0, WICBitmapPaletteTypeCustom),
            )?;
            let (raw, copy) = (conv.as_raw(), cv.base__.CopyPixels);
            Ok(Source { _conv: Some(conv), raw, copy })
        }
    }
}

impl Source {
    /// Rows `y0..y1` (all of them: `None`), the whole width, into `out`,
    /// rows `stride` bytes apart.
    unsafe fn copy(&self, rows: Option<(u32, u32, u32)>, stride: usize, out: &mut [u8]) -> Result<(), Failed> {
        let rect = rows.map(|(y0, y1, w)| WICRect { X: 0, Y: y0 as i32, Width: w as i32, Height: (y1 - y0) as i32 });
        let (Ok(stride32), Ok(size32)) = (u32::try_from(stride), u32::try_from(out.len())) else {
            return Err(Failed::NotPorted("the picture is 4 GB or more".to_string()));
        };
        let at = rect.as_ref().map_or(std::ptr::null(), |r| r as *const WICRect);
        // SAFETY: `out` holds the rows asked for at `stride` (the callers check).
        check("CopyPixels", unsafe { (self.copy)(self.raw, at, stride32, size32, out.as_mut_ptr()) })
    }
}

/// Decode frame 0 of the file `data` as imagecodecs does. `room(width,
/// height, channels, bits)` is asked before the pixels are given memory
/// (formats.py `_codec_header`'s check); its refusal ends the decode.
pub fn decode<F>(data: &[u8], room: F) -> Result<Frame, Failed>
where
    F: Fn(usize, usize, usize, usize) -> Result<(), String> + Sync,
{
    in_apartment(|ole| unsafe { decode_in_apartment(ole, data, &room) })
}

unsafe fn decode_in_apartment(ole: &Ole, data: &[u8], room: &(dyn Fn(usize, usize, usize, usize) -> Result<(), String> + Sync)) -> Result<Frame, Failed> {
    unsafe {
        let o = Opened::new(ole, data)?;
        let (want, channels, bits) =
            target(&o.native).ok_or_else(|| Failed::NotPorted(format!("a frame format this port does not read ({})", o.layout)))?;
        let (width, height) = (o.width, o.height);
        room(width, height, channels, bits).map_err(Failed::TooBig)?;
        let stride = width * channels * bits / 8;
        let size = stride.checked_mul(height).ok_or_else(|| Failed::NotPorted("too many pixels".to_string()))?;
        let mut samples = Vec::new();
        samples.try_reserve_exact(size).map_err(|_| Failed::Memory)?;
        samples.resize(size, 0);
        o.source(&want)?.copy(None, stride, &mut samples)?;
        Ok(Frame { width, height, channels, bits, family: o.family, layout: o.layout.clone(), native: o.native, samples })
    }
}

/// Frame 0 in the frame's own format, no converter (P5-8: JPEG XR).
pub struct Native {
    pub native: GUID,
    pub width: usize,
    pub height: usize,
    /// Rows of `width * bits / 8` bytes, as the codec stores the format.
    pub bytes: Vec<u8>,
}

/// Decode frame 0 of `data` in its own format. `bits(format)` says how many
/// bits a pixel the formats the caller reads take (None: not read, refused
/// before any pixel is decoded); `room(format, width, height)` is asked
/// before the pixels are given memory.
pub fn decode_native<B, F>(data: &[u8], bits: B, room: F) -> Result<Native, Failed>
where
    B: Fn(&GUID) -> Option<usize> + Sync,
    F: Fn(&GUID, usize, usize) -> Result<(), Failed> + Sync,
{
    in_apartment(|ole| unsafe {
        let o = Opened::new(ole, data)?;
        let per = bits(&o.native).ok_or_else(|| Failed::NotPorted(o.layout.clone()))?;
        let (width, height) = (o.width, o.height);
        room(&o.native, width, height)?;
        let stride = (width * per).div_ceil(8);
        let size = stride.checked_mul(height).ok_or_else(|| Failed::NotPorted("too many pixels".to_string()))?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).map_err(|_| Failed::Memory)?;
        bytes.resize(size, 0);
        let source = o.source(&o.native)?;
        source.copy(None, stride, &mut bytes)?;
        Ok(Native { native: o.native, width, height, bytes })
    })
}

/// What a file Windows' codec finds no frame in is refused with.
pub const NO_FRAME: &str = "the file holds no frame";

/// Windows' friendly name of a pixel format ("24bpp BGR", "32bpp pBGRA").
unsafe fn friendly_name(factory: &IWICImagingFactory, format: &GUID) -> Result<String, Failed> {
    unsafe {
        let mut p = null_mut();
        check("CreateComponentInfo", (factory.vtable().CreateComponentInfo)(factory.as_raw(), format, &mut p))?;
        let info = IWICComponentInfo::from_raw(p);
        let get = info.vtable().GetFriendlyName;
        let mut n = 0u32;
        check("GetFriendlyName", get(info.as_raw(), 0, windows::core::PWSTR(null_mut()), &mut n))?;
        let mut buf = vec![0u16; n as usize + 1];
        check("GetFriendlyName", get(info.as_raw(), buf.len() as u32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n))?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(String::from_utf16_lossy(&buf[..end]))
    }
}

// ---------------------------------------------------------------------------
// formats.py's readers around wic_decode
// ---------------------------------------------------------------------------

use super::{check_room, heic, later, Decoded, Refused, Samples};
use crate::budget::Budget;
use crate::error::Error;
use crate::isobmff::{Heif, Property};
use crate::mapped::Mapped;
use crate::messages;
use crate::rare::tone::{inks_to_rgb8, Values};
use crate::store::{Header, Plan, RowsDone, Whole};
use crate::BAND;

fn samples(frame: Frame) -> Samples {
    if frame.bits == 16 {
        let v = frame.samples.chunks_exact(2).map(|b| u16::from_ne_bytes([b[0], b[1]])).collect();
        Samples::U16(v)
    } else {
        Samples::U8(frame.samples)
    }
}

/// `_codec_header`'s check for wic_info's shape and dtype: `_check_room(w,
/// h, channels * itemsize)`. Its refusal is `_check_room`'s TooBig.
fn room_check(budget: Budget, kind: &str) -> impl Fn(usize, usize, usize, usize) -> Result<(), String> + Sync + '_ {
    move |w, h, c, bits| {
        check_room(w, h, c * bits / 8, budget, kind).map_err(|r| match r {
            Refused::Later(why) | Refused::Said(why) => why,
            Refused::Error(e) => e.reason,
            Refused::Unidentified => "unidentified".into(),
        })
    }
}

/// A failure of Windows' codec as formats.py's readers end: the memory
/// checks are Python's TooBig and MemoryError (no other reader is tried,
/// PHASE5_DESIGN 6.1 row 6); anything else is the next reader's (or the
/// error's) to decide, which this port leaves for later.
pub(crate) fn refused(f: Failed) -> Refused {
    match f {
        Failed::TooBig(why) => Refused::Error(Error::too_big(why).final_()),
        Failed::Memory => Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ)),
        f => later(format!("Windows codecs: {f}")),
    }
}

/// The name `_read_wic` gives the kind from the file's extension.
pub fn kind_from_ext(ext: &str) -> Option<&'static str> {
    if crate::sniff::RAW_EXTS.contains(&ext) {
        Some("camera RAW")
    } else if ext == ".heic" {
        Some("HEIC")
    } else if ext == ".heif" {
        Some("HEIF")
    } else {
        None
    }
}

/// `_read_wic`'s pixels, before `to_rgb8`: the frame with a fourth
/// channel Windows doesn't call alpha left out, and its label (Python's
/// `Decoded.kind`).
///
/// CMYK (a DNG of photometric 5; no camera writes one): imagecodecs has
/// Windows turn the inks into RGBA, but says the file's own layout ("32bpp
/// CMYK"), so `_read_wic` takes red, green, blue and alpha for four inks:
/// where alpha is full, that is all black. Python's picture, black and all,
/// is given here too (found 2026-12-21; PHASE5_DESIGN 11, P5-7).
fn wic_pixels(frame: Frame, kind: Option<&str>) -> Result<(Decoded, String), Refused> {
    let mut channels = frame.channels;
    let layout = frame.layout.clone();
    let mut inks = false;
    if channels >= 4 {
        if layout.contains("CMYK") {
            inks = true;
        } else if !layout.is_empty() && !layout.ends_with('A') {
            channels = 3; // "a fourth channel Windows doesn't call alpha is padding"
        }
    }
    // Python's premultiplied test, case and all. Windows names these layouts
    // "32bpp pBGRA" / "64bpp pRGBA" (small p), so it does not match them, in
    // Python or here: the converter hands back straight RGBA and both read it.
    if channels == 4 && (layout.ends_with("PBGRA") || layout.ends_with("PRGBA")) {
        return Err(later("Windows codecs: premultiplied alpha is not ported"));
    }
    let label = match kind {
        Some(k) => k.to_string(),
        None => match frame.family {
            "heif" => "HEIC".to_string(),
            "wmp" => "JPEG XR".to_string(),
            f => f.to_uppercase(),
        },
    };
    let (width, height, have) = (frame.width, frame.height, frame.channels);
    let mut s = samples(frame);
    if inks {
        let deep = matches!(s, Samples::U16(_));
        let v = match s {
            Samples::U8(v) => Values::U8(v),
            Samples::U16(v) => Values::U16(v),
        };
        let rgb = inks_to_rgb8(width, height, have, &v, if deep { 16 } else { 8 }, false)?;
        // `Decoded(bits=depth)`: 16-bit numbers whose top byte is the picture's.
        s = if deep { Samples::U16(rgb.iter().map(|&v| (v as u16) << 8).collect()) } else { Samples::U8(rgb) };
        channels = 3;
    } else if channels != have {
        s = match s {
            Samples::U8(v) => Samples::U8(v.chunks_exact(have).flat_map(|p| p[..channels].to_vec()).collect()),
            Samples::U16(v) => Samples::U16(v.chunks_exact(have).flat_map(|p| p[..channels].to_vec()).collect()),
        };
    }
    Ok((Decoded { width, height, channels, samples: s, warning: None }, label))
}

/// `formats._read_wic` (formats.py:1228-1248) on the file's bytes, for
/// camera RAW: the picture and its `how`. (HEIC: [`plan_heif`].)
pub fn read_wic(data: &[u8], ext: &str, budget: Budget) -> Result<(Decoded, String), Refused> {
    let kind = kind_from_ext(ext);
    let frame = decode(data, room_check(budget, kind.unwrap_or("picture"))).map_err(refused)?;
    let (decoded, label) = wic_pixels(frame, kind)?;
    Ok((decoded, format!("{label} via Windows codecs")))
}

/// `_read_wic` where Python asks it after other readers (JPEG XR, ICO, CUR):
/// a failure of Windows' codec is its words (`formats.plain`), and the
/// label is Python's `Decoded.kind` ("ICO", "JPEG XR").
pub(crate) fn read_wic_words(data: &[u8], ext: &str, budget: Budget) -> Result<(Decoded, String), Refused> {
    let kind = kind_from_ext(ext);
    let frame = decode(data, room_check(budget, kind.unwrap_or("picture"))).map_err(|f| match f {
        Failed::TooBig(_) | Failed::Memory => refused(f),
        // imagecodecs' wic_decode asks for frame 0 whatever the count: Windows'
        // JPEG XR codec answers E_INVALIDARG for a file of no frame (found
        // 2026-12-21 on jxr_dir_cut60 and jxr_uint8_rgba; the P5-8 review)
        Failed::NotPorted(why) if why == NO_FRAME && ext == ".jxr" => super::said(hresult_words(0x8007_0057)),
        f => super::said(plain_failed(&f)),
    })?;
    wic_pixels(frame, kind)
}

fn le16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn le32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

/// The tags of a JPEG XR file's first directory, as `_jxr_cut_short` reads
/// them (tag -> value or offset); None where `struct.unpack_from` would fail.
pub(crate) fn jxr_tags(data: &[u8]) -> Option<Vec<(u16, u16, u32, u32)>> {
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
pub fn jxr_cut_short(data: &[u8]) -> bool {
    let Some(tags) = jxr_tags(data) else { return true };
    // dict(): the last of a repeated tag wins.
    let get = |t: u16| tags.iter().rev().find(|e| e.0 == t).map_or(0u64, |e| e.3 as u64);
    let n = data.len() as u64;
    get(0xBCC0) + get(0xBCC1) > n || get(0xBCC2) >= n
}

/// The pixel format a JPEG XR file's directory names (tag 0xBC01: 16 bytes,
/// a GUID as Windows stores one).
pub(crate) fn jxr_pixel_format(data: &[u8]) -> Option<GUID> {
    let tags = jxr_tags(data)?;
    let e = tags.iter().find(|e| e.0 == 0xBC01)?;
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

// ---------------------------------------------------------------------------
// HEIC (PHASE5_DESIGN 4.2, P5-2)
// ---------------------------------------------------------------------------

/// `formats._HRESULTS`: Windows' error numbers, as its codecs give them, in words.
fn hresult_words(hr: u32) -> String {
    let known = match hr {
        0x88982F50 | 0x88982F07 => "Windows has no codec installed for this kind of file",
        0x88982F60 => "Windows' codec says the picture data is damaged or of a kind it doesn't know",
        0x88982F61 => "Windows' codec says the file's header is damaged",
        0x88982F48 => "Windows' codec stopped part-way through the file, which looks damaged or incomplete",
        0x88982F62 => "Windows' codec found no picture in the file",
        0x88982F70 => "Windows' codec says the file's data is damaged",
        0x88982F72 => "Windows' codec could not read all of the file, which looks incomplete",
        0x88982F80 => "Windows' codec doesn't support the way this file stores its pixels",
        0x88982F81 => "Windows' codec doesn't support this kind of file",
        0x88982F51 => "Windows' codec says the picture is too large for it",
        0x80070057 => "Windows' codec rejected the file as not valid",
        0x8007000E => "Windows' codec ran out of memory",
        0xC00D5212 => "the HEVC video decoder this file needs isn't installed",
        0xC00D36BE => "Windows' video decoder says the file's data is damaged or incomplete",
        0xC00D36B4 => "Windows' video decoder doesn't support this file's video format",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_string();
    }
    let who = if hr >> 16 == 0xC00D { "video decoder" } else { "codec" };
    format!("Windows' {who} could not decode the file (Windows error 0x{hr:08X})")
}

/// `formats.plain` of a failure of Windows' codec: "... failed (HRESULT
/// 0x...)" in words (imagecodecs says "wic_decode failed (HRESULT ...)",
/// and the words replace the whole of it).
pub fn plain_failed(f: &Failed) -> String {
    match f {
        Failed::Hresult(_, hr) => hresult_words(*hr as u32),
        f => f.to_string(),
    }
}

/// The Store packages of `_unreadable("heif")`, with the names it shows.
pub const HEIF_PACKAGES: [(&str, &str); 2] =
    [("Microsoft.HEIFImageExtension", "HEIF Image Extensions"), ("Microsoft.HEVCVideoExtension", "HEVC Video Extensions")];

type RegOpenKeyExW = unsafe extern "system" fn(isize, *const u16, u32, u32, *mut isize) -> i32;
type RegQueryInfoKeyW = unsafe extern "system" fn(
    isize,
    *mut u16,
    *mut u32,
    *const u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u32,
    *mut u64,
) -> i32;
type RegEnumKeyExW = unsafe extern "system" fn(isize, u32, *mut u16, *mut u32, *const u32, *mut u16, *mut u32, *mut u64) -> i32;
type RegCloseKey = unsafe extern "system" fn(isize) -> i32;

struct Registry {
    open: RegOpenKeyExW,
    info: RegQueryInfoKeyW,
    enumerate: RegEnumKeyExW,
    close: RegCloseKey,
}

/// advapi32.dll's registry functions, loaded the first time they are wanted.
fn registry() -> Option<&'static Registry> {
    static REG: OnceLock<Option<Registry>> = OnceLock::new();
    REG.get_or_init(|| unsafe {
        let lib = system_dll("advapi32.dll").ok()?;
        let get = |f: &[u8]| GetProcAddress(lib, windows::core::PCSTR(f.as_ptr()));
        type Any = unsafe extern "system" fn() -> isize;
        Some(Registry {
            open: std::mem::transmute::<Any, RegOpenKeyExW>(get(b"RegOpenKeyExW\0")?),
            info: std::mem::transmute::<Any, RegQueryInfoKeyW>(get(b"RegQueryInfoKeyW\0")?),
            enumerate: std::mem::transmute::<Any, RegEnumKeyExW>(get(b"RegEnumKeyExW\0")?),
            close: std::mem::transmute::<Any, RegCloseKey>(get(b"RegCloseKey\0")?),
        })
    })
    .as_ref()
}

/// `formats._store_package`: whether a Microsoft Store package whose name
/// starts with `prefix` is installed for this user; None when that can't be
/// found out. (The packages of the user's apps are the subkeys of
/// `HKEY_CURRENT_USER\Software\Classes\Local Settings\...\Repository\Packages`.)
pub fn store_package(prefix: &str) -> Option<bool> {
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const KEY_READ: u32 = 0x20019;
    let reg = registry()?;
    let path: Vec<u16> = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let want = prefix.to_lowercase();
    unsafe {
        let mut key = 0isize;
        if (reg.open)(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return None;
        }
        let (mut count, mut longest) = (0u32, 0u32);
        let n = null_mut();
        let found = if (reg.info)(key, n, n as _, std::ptr::null(), &mut count, &mut longest, n as _, n as _, n as _, n as _, n as _, n as _) != 0 {
            None
        } else {
            let mut name = vec![0u16; longest as usize + 1];
            let mut any = Some(false);
            for i in 0..count {
                let mut len = name.len() as u32;
                let r = (reg.enumerate)(key, i, name.as_mut_ptr(), &mut len, std::ptr::null(), n, n as _, n as _);
                if r != 0 {
                    // winreg.EnumKey raises: _store_package gives None.
                    any = None;
                    break;
                }
                if String::from_utf16_lossy(&name[..len as usize]).to_lowercase().starts_with(&want) {
                    any = Some(true);
                    break;
                }
            }
            any
        };
        (reg.close)(key);
        found
    }
}

/// `_unreadable("heif", said)`: Python's words for a HEIC file Windows'
/// codec could not read, naming the Store extensions that are missing.
pub fn heic_unreadable(said: Vec<String>) -> Error {
    let have = HEIF_PACKAGES.map(|(package, _)| store_package(package));
    Error::unreadable(messages::heic_unreadable(&have, &HEIF_PACKAGES.map(|(_, name)| name)), said)
}

/// `_unreadable("heif")` for a failure of Windows' codec.
fn heic_failed(f: &Failed) -> Error {
    heic_unreadable(vec![format!("Windows codecs: {}", plain_failed(f))])
}

/// What a HEIC file's boxes foresee of the picture Windows' codec gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeicFacts {
    /// The size Windows' codec gives: the coded picture's, turned and cropped.
    pub width: u32,
    pub height: u32,
    /// For a grid that is neither turned nor cropped: the rows of each row
    /// of its tiles, which Windows decodes together.
    pub tile_rows: Option<u32>,
}

/// Whether an HEVC item's stream is 8-bit colour (what Windows' codec gives
/// as "32bpp BGR", the layout this reader foresees).
fn eight_bit_colour(file: &Heif, item: u32) -> bool {
    let Some(h) = file.hvcc(item) else { return false };
    let pixi_ok = file.pixi(item).is_none_or(|bits| bits.len() == 3 && bits.iter().all(|&b| b == 8));
    (1..=3).contains(&h.chroma_format) && h.bit_depth_luma == 8 && h.bit_depth_chroma == 8 && pixi_ok
}

/// The picture Windows' codec gives for the primary item of `file`, when
/// the boxes foresee it; None when they do not, and the file is decoded at
/// open as Python decodes it.
///
/// Foreseen: an `hvc1` item, or a `grid` of `hvc1` tiles of one size, all
/// 8-bit colour, with no alpha picture; its properties `ispe` (and `pixi`,
/// `hvcC`, `colr` and any that are not essential), then at most one `clap`
/// of whole pixels inside the picture, then `irot` and `imir`. Windows'
/// codec applies the crop and the turn, so its picture is upright (checked
/// 2026-12-20 on two iPhone files, one turned, and on files with each
/// `irot`, `imir` and `clap` added): Python's turn is 1.
///
/// Not foreseen either when anything outside the `meta` box is wrong or
/// unusual ([`Heif::outside_meta`]: trailing bytes, a cut last box, two
/// `meta` boxes): libheif still gives such a file's profile, but what
/// Windows' codec makes of the rest is left to it, at open, as in Python.
pub fn heic_facts(file: &Heif) -> Option<HeicFacts> {
    if file.handler != *b"pict" || file.outside_meta.is_some() {
        return None;
    }
    let item = file.primary_item()?;
    if file.has_alpha(item.id) {
        return None;
    }
    let (mut width, mut height, tile_h) = match &item.kind {
        b"hvc1" => {
            if !eight_bit_colour(file, item.id) {
                return None;
            }
            let (w, h) = file.ispe(item.id)?;
            (w, h, None)
        }
        b"grid" => {
            let grid = file.grid(item.id).ok()??;
            let tiles = file.references_from(b"dimg", item.id);
            if tiles.len() as u64 != grid.rows as u64 * grid.columns as u64 {
                return None;
            }
            let size = file.ispe(*tiles.first()?)?;
            for &t in &tiles {
                let tile = file.item(t)?;
                if tile.kind != *b"hvc1" || !eight_bit_colour(file, t) || file.ispe(t)? != size {
                    return None;
                }
            }
            // The tiles must cover the picture, and no tile row or column may lie wholly outside it.
            let (cover_w, cover_h) = (size.0 as u64 * grid.columns as u64, size.1 as u64 * grid.rows as u64);
            let (w, h) = (grid.width as u64, grid.height as u64);
            if w > cover_w || h > cover_h || cover_w - w >= size.0 as u64 || cover_h - h >= size.1 as u64 {
                return None;
            }
            if file.ispe(item.id).is_some_and(|s| s != (grid.width, grid.height)) {
                return None;
            }
            (grid.width, grid.height, Some(size.1))
        }
        _ => return None,
    };
    let mut turned = false;
    let mut cropped = false;
    for (p, essential) in file.properties_of(item.id) {
        match p {
            Property::Ispe { .. } | Property::Pixi(_) | Property::HvcC(_) | Property::Colr(_) => {}
            Property::Clap { width: cw, height: ch, horiz_off, vert_off } => {
                if turned || cropped {
                    return None;
                }
                let whole = |f: (u32, u32)| (f.1 != 0 && f.0 % f.1 == 0).then(|| f.0 / f.1);
                let (Some(cw), Some(ch)) = (whole(*cw), whole(*ch)) else { return None };
                if horiz_off.1 == 0 || vert_off.1 == 0 || cw == 0 || ch == 0 || cw > width || ch > height {
                    return None;
                }
                let left = (width as f64 - cw as f64) / 2.0 + horiz_off.0 as f64 / horiz_off.1 as f64;
                let top = (height as f64 - ch as f64) / 2.0 + vert_off.0 as f64 / vert_off.1 as f64;
                if left < 0.0 || top < 0.0 || left + cw as f64 > width as f64 || top + ch as f64 > height as f64 {
                    return None;
                }
                (width, height) = (cw, ch);
                cropped = true;
            }
            Property::Irot(angle) => {
                if angle % 2 == 1 {
                    (width, height) = (height, width);
                }
                turned = turned || *angle != 0;
            }
            Property::Imir(_) => turned = true,
            _ if essential => return None,
            _ => {}
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    let tile_rows = tile_h.filter(|_| !turned && !cropped);
    Some(HeicFacts { width, height, tile_rows })
}

/// A HEIC picture decoded at load, straight into the frame (PHASE5_DESIGN
/// 4.1, 4.2): Windows' format converter writes 24bpp RGB into the frame's
/// rows. A grid that is neither turned nor cropped is copied one row of
/// tiles at a time, each band marked as it lands (4.2 step 2's route (b));
/// any other picture in one copy (route (a)). Measured on photo.heic
/// 2026-12-20, 7 fresh processes each: (b) 358.5 ms to the last band, its
/// first band at 167.6 ms; (a) 370.9 ms, its first band at its end.
///
/// Since P5-2b this is the second way: a picture the engine can decode
/// itself (`tiles`, `small/heic.rs`: three to four times as fast) comes to
/// Windows' codec only when that fails, and then whole, from the top.
pub(crate) struct HeicWhole {
    data: Mapped,
    facts: HeicFacts,
    tiles: Option<heic::Picture>,
}

impl HeicWhole {
    unsafe fn copy_in_apartment(&self, ole: &Ole, out: &mut [u8], cancel: &AtomicI32, rows: &dyn RowsDone) -> Result<(), Error> {
        let o = unsafe { Opened::new(ole, &self.data) }.map_err(|f| heic_failed(&f))?;
        let (w, h) = (self.facts.width, self.facts.height);
        let rgb = target(&o.native).filter(|t| t.0 == GUID_WICPixelFormat24bppRGB);
        if o.family != "heif" || (o.width, o.height) != (w as usize, h as usize) || rgb.is_none() {
            return Err(Error::internal(format!(
                "Windows' codec gives this HEIC file as a {} picture of {} x {} px ({}), not the {w} x {h} px 8-bit colour its boxes describe",
                o.layout, o.width, o.height, o.family
            )));
        }
        let stride = w as usize * 3;
        if out.len() != stride * h as usize {
            return Err(Error::internal("the frame and the picture differ in size"));
        }
        let source = unsafe { o.source(&GUID_WICPixelFormat24bppRGB) }.map_err(|f| heic_failed(&f))?;
        let step = match self.facts.tile_rows {
            Some(t) if t > 0 => t,
            _ => h,
        };
        let mut y0 = 0u32;
        while y0 < h {
            if cancel.load(Ordering::Acquire) != 0 {
                return Err(Error::cancelled());
            }
            let y1 = h.min(y0.saturating_add(step));
            let part = &mut out[y0 as usize * stride..y1 as usize * stride];
            let rect = (step < h).then_some((y0, y1, w));
            unsafe { source.copy(rect, stride, part) }.map_err(|f| heic_failed(&f))?;
            rows.rows_done(y1);
            y0 = y1;
        }
        Ok(())
    }
}

/// The picture of a HEIC file's bytes as this engine decodes it itself
/// (`small/heic.rs`), with nothing to fall back on: its width, height and
/// RGB, or why it failed; None for a file it leaves to Windows' HEIF codec.
/// For tests and checks: a `Store` does not say which way a picture came.
#[doc(hidden)]
pub fn heic_own(data: &[u8], workers: usize) -> Option<Result<(usize, usize, Vec<u8>), String>> {
    let boxes = Heif::parse(data).ok()?;
    heic_facts(&boxes)?;
    let own = heic::plan(&boxes)?;
    let (w, h) = own.size();
    let mut out = vec![0u8; w * h * 3];
    Some(match own.decode(data, &mut out, &AtomicI32::new(0), workers, &NoRows) {
        Ok(()) => Ok((w, h, out)),
        Err(heic::Stopped::Cancelled) => Err("cancelled".to_string()),
        Err(heic::Stopped::Failed(f)) => Err(f.to_string()),
    })
}

/// Holds a `RowsDone` that is not told anything (a plain `decode`).
struct NoRows;

impl RowsDone for NoRows {
    fn rows_done(&self, _upto: u32) {}
    fn again(&self) {}
}

impl Whole for HeicWhole {
    fn decode(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize) -> Result<Option<String>, Error> {
        self.decode_marking(out, cancel, workers, &NoRows)
    }

    fn decode_marking(&self, out: &mut [u8], cancel: &AtomicI32, workers: usize, rows: &dyn RowsDone) -> Result<Option<String>, Error> {
        if cancel.load(Ordering::Acquire) != 0 {
            return Err(Error::cancelled());
        }
        if let Some(tiles) = &self.tiles {
            match tiles.decode(&self.data, out, cancel, workers, rows) {
                Ok(()) => return Ok(None),
                Err(heic::Stopped::Cancelled) => return Err(Error::cancelled()),
                // Windows' HEIF codec draws all of it again, or says what is wrong.
                Err(heic::Stopped::Failed(_)) => rows.again(),
            }
        }
        let mut got = Ok(());
        let ran = in_apartment(|ole| {
            got = unsafe { self.copy_in_apartment(ole, out, cancel, rows) };
            Ok(())
        });
        ran.map_err(|f| heic_failed(&f))?;
        got.map(|()| None)
    }
}

/// `_read_wic` for a HEIC (kind `heif`): the profile from the file's boxes
/// (Python's `_file_profile`); the header at open and the pixels at load
/// when the boxes foresee the picture ([`heic_facts`]), else the whole
/// decode at open, as Python. Windows' codec's failures give Python's
/// words (`_unreadable("heif")`), its memory checks TooBig and MemoryError.
pub(crate) fn plan_heif(mut header: Header, budget: Budget) -> Result<(Header, Plan), Error> {
    let ext = crate::sniff::extension(&header.file);
    let kind = kind_from_ext(&ext);
    let name = kind.unwrap_or("picture");
    let data = super::slurp(&header.file, budget, name, true).map_err(|r| match r {
        Refused::Later(why) | Refused::Said(why) => Error::unreadable(messages::unreadable_kind(header.kind.display_name()), [why]).fallback(),
        Refused::Error(e) => e,
        Refused::Unidentified => Error::internal("unidentified"),
    })?;
    let boxes = Heif::parse(&data).ok();
    let icc = boxes.as_ref().and_then(|b| b.primary.and_then(|p| b.icc(p))).map(<[u8]>::to_vec);
    let facts = boxes.as_ref().and_then(heic_facts);
    let size = facts.as_ref().map(|f| (f.width as usize, f.height as usize));
    let tiles = boxes.as_ref().filter(|_| facts.is_some()).and_then(heic::plan).filter(|p| Some(p.size()) == size);
    drop(boxes);
    header.icc = icc;
    header.ppi = None;
    header.band_h = BAND;
    header.how = format!("{} via Windows codecs", kind.unwrap_or("HEIC"));
    if let Some(facts) = facts {
        // `_codec_header`'s check, on the size Windows' codec will give (its "32bpp BGR" is 3 channels).
        check_room(facts.width as usize, facts.height as usize, 3, budget, name).map_err(|r| match r {
            Refused::Later(why) | Refused::Said(why) => Error::too_big(why).final_(),
            Refused::Error(e) => e,
            Refused::Unidentified => Error::internal("unidentified"),
        })?;
        header.width = facts.width;
        header.height = facts.height;
        header.bits = 8;
        header.grey = false;
        return Ok((header, Plan::Whole { decode: Box::new(HeicWhole { data, facts, tiles }), scratch: 0 }));
    }
    // Decoded at open, as Python decodes it.
    let frame = decode(&data, room_check(budget, name)).map_err(|f| match f {
        Failed::TooBig(why) => Error::too_big(why).final_(),
        Failed::Memory => Error::memory(messages::NO_MEMORY_TO_READ),
        Failed::NotPorted(why) => {
            Error::unreadable(messages::unreadable_kind(header.kind.display_name()), [format!("Windows codecs: {why}")]).fallback()
        }
        f => heic_failed(&f),
    })?;
    let (decoded, label) = wic_pixels(frame, kind).map_err(|r| match r {
        Refused::Later(why) | Refused::Said(why) => Error::unreadable(messages::unreadable_kind(header.kind.display_name()), [why]).fallback(),
        Refused::Error(e) => e,
        Refused::Unidentified => Error::internal("unidentified"),
    })?;
    if decoded.width == 0 || decoded.height == 0 {
        return Err(heic_unreadable(vec!["Windows codecs: the picture has no pixels".to_string()]));
    }
    header.how = format!("{label} via Windows codecs");
    Ok(super::whole_from_decoded(header, decoded))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_names_follow_read_wic() {
        assert_eq!(kind_from_ext(".cr2"), Some("camera RAW"));
        assert_eq!(kind_from_ext(".heic"), Some("HEIC"));
        assert_eq!(kind_from_ext(".heif"), Some("HEIF"));
        assert_eq!(kind_from_ext(".hif"), None);
    }

    #[test]
    fn short_jxr_directories_count_as_cut() {
        assert!(jxr_cut_short(b"II\xbc\x01"));
        assert!(jxr_cut_short(b"II\xbc\x01\x08\0\0\0\x01\0"));
    }

    #[test]
    fn windows_error_numbers_in_pythons_words() {
        assert_eq!(
            plain_failed(&Failed::Hresult("CopyPixels", 0xC00D36BEu32 as i32)),
            "Windows' video decoder says the file's data is damaged or incomplete"
        );
        assert_eq!(plain_failed(&Failed::Hresult("GetFrame", 0x88982F50u32 as i32)), "Windows has no codec installed for this kind of file");
        assert_eq!(
            plain_failed(&Failed::Hresult("GetFrame", 0xC00D1234u32 as i32)),
            "Windows' video decoder could not decode the file (Windows error 0xC00D1234)"
        );
        assert_eq!(
            plain_failed(&Failed::Hresult("GetFrame", 0x80004005u32 as i32)),
            "Windows' codec could not decode the file (Windows error 0x80004005)"
        );
    }

    /// What a load is told, and when it is to be cancelled.
    struct Told<'a> {
        upto: std::sync::Mutex<Vec<Option<u32>>>,
        cancel: Option<&'a AtomicI32>,
    }

    impl RowsDone for Told<'_> {
        fn rows_done(&self, upto: u32) {
            self.upto.lock().unwrap().push(Some(upto));
            if let Some(c) = self.cancel {
                c.store(1, Ordering::Release);
            }
        }

        fn again(&self) {
            self.upto.lock().unwrap().push(None);
        }
    }

    /// photo.heic from the bench corpus as `plan_heif` plans it.
    fn photo_heic() -> Option<HeicWhole> {
        let data = std::env::var_os("DFV_BENCH_DATA").map(std::path::PathBuf::from);
        let data = data.unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../dfv-bench-data"));
        let path = data.join("corpus/open/photo_heic/photo.heic");
        if !path.is_file() {
            eprintln!("photo.heic not in the corpus: skipped");
            return None;
        }
        let data = Mapped::open(&path, 8 << 30, "HEIC").unwrap();
        let boxes = Heif::parse(&data).unwrap();
        let facts = heic_facts(&boxes).unwrap();
        let tiles = heic::plan(&boxes);
        assert!(tiles.is_some(), "photo.heic is the engine's own to decode");
        Some(HeicWhole { data, facts, tiles })
    }

    #[test]
    fn a_failure_after_rows_were_told_is_drawn_again_by_windows() {
        let Some(mut whole) = photo_heic() else { return };
        let size = whole.facts.width as usize * whole.facts.height as usize * 3;
        let quiet = AtomicI32::new(0);
        // Windows' codec's picture, the engine's own way switched off.
        let tiles = whole.tiles.take().unwrap();
        let mut windows = vec![0u8; size];
        whole.decode(&mut windows, &quiet, 8).unwrap();
        for (spoiled, some_rows) in [(tiles.tiles() - 1, true), (0, false)] {
            let mut bad = tiles.clone();
            bad.spoil(spoiled);
            whole.tiles = Some(bad);
            let told = Told { upto: Default::default(), cancel: None };
            let mut out = vec![77u8; size];
            assert_eq!(whole.decode_marking(&mut out, &quiet, 2, &told).unwrap(), None);
            assert!(out == windows, "tile {spoiled}: the whole picture is Windows' codec's");
            let told = told.upto.into_inner().unwrap();
            let at = told.iter().position(|t| t.is_none()).expect("the rows told are taken back");
            assert_eq!(at > 0, some_rows, "{told:?}");
            assert_eq!(told.last(), Some(&Some(whole.facts.height)), "{told:?}");
        }
    }

    #[test]
    fn a_heic_load_stops_when_told_to() {
        let Some(whole) = photo_heic() else { return };
        let size = whole.facts.width as usize * whole.facts.height as usize * 3;
        let mut out = vec![0u8; size];
        let cancel = AtomicI32::new(0);
        let told = Told { upto: Default::default(), cancel: Some(&cancel) };
        let e = whole.decode_marking(&mut out, &cancel, 4, &told).unwrap_err();
        assert_eq!(e.kind, crate::ErrorKind::Cancelled);
        let told = told.upto.into_inner().unwrap();
        assert!(!told.contains(&None), "a cancel is no failure: {told:?}");
        assert_ne!(told.last(), Some(&Some(whole.facts.height)), "it stopped before the end");
    }

    #[test]
    fn store_packages_are_looked_up_by_prefix() {
        // Whatever is installed, a name no package has is not found, and
        // the check itself works (it is not None) on a user's own PC.
        assert_eq!(store_package("DFV.NoSuchPackage.0f3a"), Some(false));
        // Every package name starts with its publisher's: some "Microsoft." is there.
        assert_eq!(store_package("microsoft."), Some(true), "lower case matches too");
    }
}
