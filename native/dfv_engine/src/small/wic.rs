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
//! checked against imagecodecs (tests/wic.rs); any other is refused.
//!
//! **HEIC** (PHASE5_DESIGN 4.2, P5-2). `heif.rs` plans it on every system; here
//! is what it asks Windows' HEIF codec for: a picture whose size the boxes
//! foresee, that the engine's own way (`heic.rs`) leaves or fails on, decoded
//! into the frame from its first row ([`heic_into`]), and any other, decoded
//! at open as Python decodes it ([`heic_at_open`]). Where Windows' codec
//! fails, the words are Python's, naming the Store extensions that are
//! missing ([`store_package`]).
//!
//! Only Windows compiles this file, `mf.rs` and `rare/jxr/wic.rs` (P6-S4).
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
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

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

pub(crate) struct Ole {
    init: CoInitializeEx,
    uninit: CoUninitialize,
    create: CoCreateInstance,
}

impl Ole {
    /// WIC's factory. (Within `in_apartment`.)
    pub(crate) unsafe fn factory(&self) -> Result<IWICImagingFactory, Failed> {
        unsafe {
            let mut p = null_mut();
            check(
                "CoCreateInstance",
                (self.create)(&CLSID_WICImagingFactory, null_mut(), CLSCTX_INPROC_SERVER, &IWICImagingFactory::IID, &mut p),
            )?;
            Ok(IWICImagingFactory::from_raw(p))
        }
    }

    /// From now on the multithreaded apartment stays, and with it the DLLs loaded there,
    /// for a thread that is left in one of them (`crew.rs`). False: there was no memory for it.
    pub(super) fn pin(&self) -> bool {
        type Increment = unsafe extern "system" fn(*mut isize) -> HRESULT;
        let Ok(lib) = system_dll("ole32.dll") else { return false };
        // SAFETY: ole32.dll's function of this name; what it gives is never given back.
        unsafe {
            GetProcAddress(lib, windows::core::PCSTR(c"CoIncrementMTAUsage".as_ptr().cast()))
                .is_some_and(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Increment>(f)(&mut 0).is_ok())
        }
    }
}

/// A system DLL, loaded the first time it is wanted.
pub(super) fn system_dll(name: &str) -> Result<windows::Win32::Foundation::HMODULE, String> {
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: a nul-terminated name; only System32 is searched.
    unsafe { LoadLibraryExW(windows::core::PCWSTR(wide.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
        .map_err(|e| format!("{name} could not be loaded (HRESULT 0x{:08X})", e.code().0 as u32))
}

/// ole32.dll's three functions, loaded the first time they are wanted (and
/// kept: COM is not unloaded; not kept is that there was no memory to load it).
fn ole() -> Result<&'static Ole, Failed> {
    static OLE: OnceLock<Ole> = OnceLock::new();
    if let Some(ole) = OLE.get() {
        return Ok(ole);
    }
    let load = || unsafe {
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
    };
    let ole = load().map_err(Failed::NoCom)?;
    Ok(OLE.get_or_init(|| ole))
}

const COINIT_MULTITHREADED: u32 = 0;
const CLSCTX_INPROC_SERVER: u32 = 1;

pub(crate) fn check(what: &'static str, hr: HRESULT) -> Result<(), Failed> {
    match hr.0 as u32 {
        // E_OUTOFMEMORY, and Windows' errors 8, 1450 and 1455 as an HRESULT.
        0x8007000E | 0x80070008 | 0x800705AA | 0x800705AF => Err(Failed::Memory),
        _ if hr.0 < 0 => Err(Failed::Hresult(what, hr.0)),
        _ => Ok(()),
    }
}

/// `work` on a thread of its own in the multithreaded apartment. The thread has a seat
/// (`crew.rs`), which `work` gets for calls of its own: the apartment ends with the codec's
/// DLLs, which wait for their threads then, and one of those may never come back (P6-H1).
/// With `work` in one of those calls it stands before locks of Windows' that everybody needs
/// who comes after: until it is back they are refused, and not left standing there as well.
pub(crate) fn in_apartment<T: Send>(work: impl FnOnce(&'static Ole, &Arc<Seat>) -> Result<T, Failed> + Send) -> Result<T, Failed> {
    in_the_apartment_of(ole()?, work)
}

/// One that was left is back.
struct Back(Arc<Seat>);

impl Drop for Back {
    fn drop(&mut self) {
        if self.0.left() {
            stand().0 -= 1;
        }
    }
}

/// How many threads stand in a call of `in_apartment`'s own that nobody waits for, and since
/// when. (One may be back before it is counted.)
fn stand() -> MutexGuard<'static, (isize, Option<Instant>)> {
    static STAND: Mutex<(isize, Option<Instant>)> = Mutex::new((0, None));
    STAND.lock().unwrap_or_else(|p| p.into_inner())
}

fn in_the_apartment_of<T: Send>(ole: &'static Ole, work: impl FnOnce(&'static Ole, &Arc<Seat>) -> Result<T, Failed> + Send) -> Result<T, Failed> {
    // (A slow PC's may be back in a moment.)
    loop {
        let (n, since) = *stand();
        if n <= 0 {
            break;
        }
        if since.is_none_or(|t| t.elapsed() > crew::SHORT) {
            return Err(Failed::Memory);
        }
        std::thread::sleep(crew::LOOK);
    }
    let (work, got, seats) = (Mutex::new(Some(work)), Mutex::new(None), Mutex::new(None));
    let crew = Crew { n: 1, apart: true, each: 0, pixels: 0, stop: &|| (), cancel: &AtomicI32::new(0) };
    let ran = crew::run(&crew, &|| (), &|seat| {
        let _back = Back(Arc::clone(seat));
        *seats.lock().unwrap_or_else(|p| p.into_inner()) = Some(Arc::clone(seat));
        // SAFETY: COM's own functions, called as they are to be.
        check("CoInitializeEx", seat.call(|| unsafe { (ole.init)(std::ptr::null(), COINIT_MULTITHREADED) })?)?;
        let work = work.lock().unwrap_or_else(|p| p.into_inner()).take().expect("one thread");
        let made = work(ole, seat);
        if seat.left() {
            // (`got` may be gone. Without `uninit` the apartment stays, for whoever is in it.)
            return Err(Failed::Memory);
        }
        *got.lock().unwrap_or_else(|p| p.into_inner()) = Some(made);
        // SAFETY: as above.
        seat.last(|| unsafe { (ole.uninit)() })
    });
    if seats.into_inner().unwrap_or_else(|p| p.into_inner()).is_some_and(|s| s.left()) {
        let mut stand = stand();
        *stand = (stand.0 + 1, Some(Instant::now()));
    }
    got.into_inner().unwrap_or_else(|p| p.into_inner()).unwrap_or(Err(ran.err().unwrap_or(Failed::Memory)))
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
            let factory = ole.factory()?;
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
    in_apartment(|ole, _| unsafe { decode_in_apartment(ole, data, &room, &Arc::default()) })
}

/// `seat`: this thread's, which may be left in one of its calls if `data` stays then, too.
unsafe fn decode_in_apartment(ole: &Ole, data: &[u8], room: &(dyn Fn(usize, usize, usize, usize) -> Result<(), String> + Sync), seat: &Arc<Seat>) -> Result<Frame, Failed> {
    unsafe {
        let o = Held::new(seat.call(|| Opened::new(ole, data))??, seat);
        let (want, channels, bits) =
            target(&o.native).ok_or_else(|| Failed::NotPorted(format!("a frame format this port does not read ({})", o.layout)))?;
        let (width, height) = (o.width, o.height);
        room(width, height, channels, bits).map_err(Failed::TooBig)?;
        let stride = width * channels * bits / 8;
        let size = stride.checked_mul(height).ok_or_else(|| Failed::NotPorted("too many pixels".to_string()))?;
        let mut samples = Vec::new();
        samples.try_reserve_exact(size).map_err(|_| Failed::Memory)?;
        samples.resize(size, 0);
        let source = Held::new(seat.call(|| o.source(&want))??, seat);
        seat.call(|| source.copy(None, stride, &mut samples))??;
        Ok(Frame { width, height, channels, bits, family: o.family, layout: o.layout.clone(), native: o.native, samples })
    }
}

/// Frame 0 in the frame's own format, no converter (P5-8: JPEG XR).
pub struct Native {
    pub native: GUID,
    pub width: usize,
    pub height: usize,
    /// Rows of `width * bits / 8` bytes, as the codec stores the format; none when they are in `into`.
    pub bytes: Vec<u8>,
}

/// Decode frame 0 of `data` in its own format. `bits(format)` says how many
/// bits a pixel the formats the caller reads take (None: not read, refused
/// before any pixel is decoded); `room(format, width, height)` is asked
/// before the pixels are given memory. They go to `into` if they fill it.
pub fn decode_native<B, F>(data: &[u8], bits: B, room: F, into: Option<&mut [u8]>) -> Result<Native, Failed>
where
    B: Fn(&GUID) -> Option<usize> + Sync,
    F: Fn(&GUID, usize, usize) -> Result<(), Failed> + Sync,
{
    in_apartment(|ole, _| unsafe {
        let o = Opened::new(ole, data)?;
        let per = bits(&o.native).ok_or_else(|| Failed::NotPorted(o.layout.clone()))?;
        let (width, height) = (o.width, o.height);
        room(&o.native, width, height)?;
        let stride = (width * per).div_ceil(8);
        let size = stride.checked_mul(height).ok_or_else(|| Failed::NotPorted("too many pixels".to_string()))?;
        let mut bytes = Vec::new();
        let to = match into {
            Some(to) if to.len() == size => to,
            _ => {
                bytes.try_reserve_exact(size).map_err(|_| Failed::Memory)?;
                bytes.resize(size, 0);
                &mut bytes[..]
            }
        };
        o.source(&o.native)?.copy(None, stride, to)?;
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

pub use super::heif::Failed;
use super::crew::{self, Held, Seat};
use super::heif::{codec_copies, decoder_memory, kind_from_ext, HeicFacts};
use super::hevc_decoder::Crew;
use super::mf::FAILS;
use super::{decodes, fits_room, said, with_rgb, Decoded, Refused, Samples};
use crate::budget::Budget;
use crate::error::Error;
use crate::isobmff::Heif;
use crate::mapped::Mapped;
use crate::messages;
use crate::rare::tone::{inks_to_rgb8, Values};
use crate::room::{filled, for_decoders, Room};
use crate::store::{Header, RowsDone};

/// What `how` calls the reader.
pub(crate) const NAME: &str = super::SYSTEM;

/// It is there. (Where the HEVC package from the Store is missing, the refusal says so.)
pub(super) fn ready() -> bool {
    true
}

fn samples(frame: Frame) -> Result<Samples, Error> {
    if frame.bits == 16 {
        let v = frame.samples.chunks_exact(2).map(|b| u16::from_ne_bytes([b[0], b[1]]));
        crate::room::collected(v.len(), v).map(Samples::U16)
    } else {
        Ok(Samples::U8(frame.samples))
    }
}

/// `_codec_header`'s check for wic_info's shape and dtype: `_check_room(w,
/// h, channels * itemsize)`. Its refusal is `_check_room`'s TooBig. `own`: what
/// the codec takes besides, which a look is told (`check_room`).
fn room_check<'a>(
    budget: Budget,
    kind: &'a str,
    own: impl Fn(usize, usize) -> u64 + Sync + 'a,
) -> impl Fn(usize, usize, usize, usize) -> Result<(), String> + Sync + 'a {
    move |w, h, c, bits| {
        let native = c * bits / 8;
        // (The least that `how::decodes` counts for the pixels is six bytes each.)
        let bytes = || w as u128 * h as u128 * with_rgb(native).max(6) as u128 + own(w, h) as u128;
        fits_room(w, h, native, budget, kind).and_then(|()| decodes(w, h, bytes())).map_err(|r| match r {
            Refused::Said(why) => why,
            Refused::Error(e) => e.reason,
            Refused::Unidentified => "unidentified".into(),
        })
    }
}

/// A failure of Windows' codec as formats.py's readers end: the memory
/// checks are Python's TooBig and MemoryError (no other reader is tried,
/// PHASE5_DESIGN 6.1 row 6); anything else is the next reader's (or the
/// error's) to decide.
pub(crate) fn refused(f: Failed) -> Refused {
    match f {
        Failed::TooBig(why) => Refused::Error(Error::too_big(why).final_()),
        Failed::Memory => Refused::Error(Error::memory(messages::NO_MEMORY_TO_READ)),
        f => said(format!("Windows codecs: {f}")),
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
    // (Premultiplied alpha, "32bpp pBGRA" and "64bpp pRGBA": the converter
    // hands back straight RGBA.)
    let label = match kind {
        Some(k) => k.to_string(),
        None => match frame.family {
            "heif" => "HEIC".to_string(),
            "wmp" => "JPEG XR".to_string(),
            f => f.to_uppercase(),
        },
    };
    let (width, height, have) = (frame.width, frame.height, frame.channels);
    let mut s = samples(frame)?;
    if inks {
        let deep = matches!(s, Samples::U16(_));
        let v = match s {
            Samples::U8(v) => Values::U8(v),
            Samples::U16(v) => Values::U16(v),
        };
        let rgb = inks_to_rgb8(width, height, have, &v, if deep { 16 } else { 8 }, false)?;
        // `Decoded(bits=depth)`: 16-bit numbers whose top byte is the picture's.
        s = if deep { Samples::U16(crate::room::collected(rgb.len(), rgb.iter().map(|&v| (v as u16) << 8))?) } else { Samples::U8(rgb) };
        channels = 3;
    } else if channels != have {
        match &mut s {
            Samples::U8(v) => super::keep_channels(v, have, channels),
            Samples::U16(v) => super::keep_channels(v, have, channels),
        }
    }
    Ok((Decoded { width, height, channels, samples: s, warning: None }, label))
}

/// `formats._read_wic` (formats.py:1228-1248) on the file's bytes, for
/// camera RAW: the picture and its `how`. (HEIC: `heif::plan`.)
pub fn read_wic(data: &[u8], ext: &str, budget: Budget) -> Result<(Decoded, String), Refused> {
    let kind = kind_from_ext(ext);
    let frame = decode(data, room_check(budget, kind.unwrap_or("picture"), |_, _| 0)).map_err(refused)?;
    let (decoded, label) = wic_pixels(frame, kind)?;
    Ok((decoded, format!("{label} via Windows codecs")))
}

/// `_read_wic` where Python asks it after other readers (JPEG XR, ICO, CUR):
/// a failure of Windows' codec is its words (`formats.plain`), and the
/// label is Python's `Decoded.kind` ("ICO", "JPEG XR").
pub(crate) fn read_wic_words(data: &[u8], ext: &str, budget: Budget) -> Result<(Decoded, String), Refused> {
    let kind = kind_from_ext(ext);
    let frame = decode(data, room_check(budget, kind.unwrap_or("picture"), |_, _| 0)).map_err(|f| match f {
        Failed::TooBig(_) | Failed::Memory => refused(f),
        // imagecodecs' wic_decode asks for frame 0 whatever the count: Windows'
        // JPEG XR codec answers E_INVALIDARG for a file of no frame (found
        // 2026-12-21 on jxr_dir_cut60 and jxr_uint8_rgba; the P5-8 review)
        Failed::NotPorted(why) if why == NO_FRAME && ext == ".jxr" => super::said(hresult_words(0x8007_0057)),
        f => super::said(plain_failed(&f)),
    })?;
    wic_pixels(frame, kind)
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
type RegEnumValueW = unsafe extern "system" fn(isize, u32, *mut u16, *mut u32, *const u32, *mut u32, *mut u8, *mut u32) -> i32;
type RegCloseKey = unsafe extern "system" fn(isize) -> i32;

struct Registry {
    open: RegOpenKeyExW,
    info: RegQueryInfoKeyW,
    enumerate: RegEnumKeyExW,
    value: RegEnumValueW,
    close: RegCloseKey,
}

/// advapi32.dll's registry functions, loaded the first time they are wanted (and kept; not
/// kept is that there was no memory to load it).
fn registry() -> Option<&'static Registry> {
    static REG: OnceLock<Registry> = OnceLock::new();
    if let Some(reg) = REG.get() {
        return Some(reg);
    }
    let load = || unsafe {
        let lib = system_dll("advapi32.dll").ok()?;
        let get = |f: &[u8]| GetProcAddress(lib, windows::core::PCSTR(f.as_ptr()));
        type Any = unsafe extern "system" fn() -> isize;
        Some(Registry {
            open: std::mem::transmute::<Any, RegOpenKeyExW>(get(b"RegOpenKeyExW\0")?),
            info: std::mem::transmute::<Any, RegQueryInfoKeyW>(get(b"RegQueryInfoKeyW\0")?),
            enumerate: std::mem::transmute::<Any, RegEnumKeyExW>(get(b"RegEnumKeyExW\0")?),
            value: std::mem::transmute::<Any, RegEnumValueW>(get(b"RegEnumValueW\0")?),
            close: std::mem::transmute::<Any, RegCloseKey>(get(b"RegCloseKey\0")?),
        })
    };
    let reg = load()?;
    Some(REG.get_or_init(|| reg))
}

/// The texts in the key `path` of this PC and of this user, by name (the fonts
/// for `svg/fonts.rs`). None: there is no memory to read them all.
pub(crate) fn registry_values(path: &str) -> Option<Vec<(String, String)>> {
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
    const KEY_READ: u32 = 0x20019;
    const REG_SZ: u32 = 1;
    const NO_MORE: i32 = 259;
    // (Windows' errors 8, 14, 1450 and 1455.)
    let no_memory = |e: i32| matches!(e, 8 | 14 | 1450 | 1455);
    let (mut values, mut all) = (Vec::new(), true);
    let reg = registry()?;
    let path: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    // (A name has at most 16,383 characters, a font's file fewer.)
    let (mut name, mut text) = (vec![0u16; 16_384], vec![0u16; 4_096]);
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        // SAFETY: nul-terminated name, live buffers with their sizes, and the
        // key is closed after its last use.
        unsafe {
            let mut key = 0isize;
            let e = (reg.open)(root, path.as_ptr(), 0, KEY_READ, &mut key);
            if e != 0 {
                all &= !no_memory(e);
                continue;
            }
            for i in 0.. {
                let (mut long, mut bytes, mut kind) = (name.len() as u32, text.len() as u32 * 2, 0u32);
                let none = std::ptr::null();
                match (reg.value)(key, i, name.as_mut_ptr(), &mut long, none, &mut kind, text.as_mut_ptr().cast(), &mut bytes) {
                    0 if kind == REG_SZ => {
                        let text = String::from_utf16_lossy(&text[..bytes as usize / 2]);
                        values.push((String::from_utf16_lossy(&name[..long as usize]), text.trim_end_matches('\0').to_string()));
                    }
                    NO_MORE => break,
                    e if no_memory(e) => {
                        all = false;
                        break;
                    }
                    // (Another kind, or too long.)
                    _ if i < 100_000 => {}
                    _ => break,
                }
            }
            (reg.close)(key);
        }
    }
    all.then_some(values)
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
/// codec could not read, naming the Store extensions that are missing. (Where
/// they are and this program decodes HEVC itself, they weren't what it needed.)
pub fn heic_unreadable(said: Vec<String>) -> Error {
    let missing = FAILS.load(Ordering::Relaxed);
    let have = HEIF_PACKAGES.map(|(package, _)| if missing { Some(false) } else { store_package(package) });
    if cfg!(feature = "bundled-hevc") && have.iter().any(|h| *h != Some(true)) {
        return Error::unreadable(messages::unreadable_kind(Some("HEIC")), said);
    }
    Error::unreadable(messages::heic_unreadable(&have, &HEIF_PACKAGES.map(|(_, name)| name)), said)
}

/// `_unreadable("heif")` for a failure of Windows' codec.
fn heic_failed(f: &Failed) -> Error {
    if matches!(f, Failed::Memory) {
        return Error::memory(messages::NO_MEMORY_TO_READ);
    }
    heic_unreadable(vec![format!("Windows codecs: {}", plain_failed(f))])
}

/// As if the extensions weren't there (`hevc_decoder::windows_decoder_missing`):
/// what Windows' imaging component says then.
fn heic_codec() -> Result<(), Error> {
    const WINCODEC_ERR_COMPONENTNOTFOUND: i32 = 0x88982F50u32 as i32;
    if FAILS.load(Ordering::Relaxed) {
        return Err(heic_failed(&Failed::Hresult("wic_decode", WINCODEC_ERR_COMPONENTNOTFOUND)));
    }
    Ok(())
}

/// A HEIC picture whose boxes foresaw it, decoded at load, straight into the
/// frame (PHASE5_DESIGN 4.1, 4.2): Windows' format converter writes 24bpp RGB
/// into the frame's rows. A grid that is neither turned nor cropped is copied
/// one row of tiles at a time, each band marked as it lands (4.2 step 2's
/// route (b)); any other picture in one copy (route (a)). Measured on
/// photo.heic 2026-12-20, 7 fresh processes each: (b) 358.5 ms to the last
/// band, its first band at 167.6 ms; (a) 370.9 ms, its first band at its end.
///
/// Since P5-2b this is the second way: a picture the engine can decode itself
/// (`small/heic.rs`: three to four times as fast) comes to Windows' codec only
/// when that fails, and then whole, from the top. It copies into a buffer of its own
/// thread's, as that may be left (`crew.rs`).
pub(super) fn heic_into(data: &Arc<Mapped>, facts: &HeicFacts, _profile: bool, out: &mut [u8], cancel: &AtomicI32, rows: &dyn RowsDone) -> Result<(), Error> {
    heic_codec()?;
    let _room = room_for_heic(data, facts.width as usize, facts.height as usize, cancel)?;
    let (out, got) = (Mutex::new(out), Mutex::new(Ok(())));
    watched(data, &|ole, data, seat| {
        // (No lock of these is held in a call: a thread that was left mustn't let go of it.)
        let done = unsafe { heic_in_apartment(ole, data, facts, &out, cancel, rows, seat) }?;
        *got.lock().unwrap_or_else(|p| p.into_inner()) = done;
        Ok(())
    })
    .map_err(|f| heic_failed(&f))?;
    got.into_inner().unwrap_or_else(|p| p.into_inner())
}

/// `work` with Windows' codec for the HEIC file `data`, whose HEVC decoder may never come
/// back: with a seat, and the file as its own.
#[inline(never)]
fn watched(data: &Arc<Mapped>, work: &(dyn Fn(&'static Ole, &[u8], &Arc<Seat>) -> Result<(), Failed> + Sync)) -> Result<(), Failed> {
    let boxes = Heif::parse(data).ok();
    let size = boxes.as_ref().and_then(|b| b.ispe(b.primary?)).unwrap_or((8192, 8192));
    crew::DECODERS.fetch_add(1, Ordering::Relaxed);
    let each = decoder_memory(boxes.as_ref(), size.0 as usize, size.1 as usize);
    drop(boxes);
    in_apartment(|ole, _| {
        let crew = Crew { n: 1, apart: true, each, pixels: u64::from(size.0) * u64::from(size.1), stop: &|| (), cancel: &AtomicI32::new(0) };
        crew::run(&crew, &|| _ = ole.pin(), &|seat| {
            let own = Arc::clone(data);
            work(ole, &own, seat)
        })
        .map(drop)
    })
}

/// An error of the codec's is the outer one.
unsafe fn heic_in_apartment(ole: &Ole, data: &[u8], facts: &HeicFacts, out: &Mutex<&mut [u8]>, cancel: &AtomicI32, rows: &dyn RowsDone, seat: &Arc<Seat>) -> Result<Result<(), Error>, Failed> {
    let (w, h) = (facts.width, facts.height);
    let o = Held::new(seat.call(|| unsafe { Opened::new(ole, data) })??, seat);
    let rgb = target(&o.native).filter(|t| t.0 == GUID_WICPixelFormat24bppRGB);
    if o.family != "heif" || (o.width, o.height) != (w as usize, h as usize) || rgb.is_none() {
        return Ok(Err(Error::internal(format!(
            "Windows' codec gives this HEIC file as a {} picture of {} x {} px ({}), not the {w} x {h} px 8-bit colour its boxes describe",
            o.layout, o.width, o.height, o.family
        ))));
    }
    let stride = w as usize * 3;
    if out.lock().unwrap_or_else(|p| p.into_inner()).len() != stride * h as usize {
        return Ok(Err(Error::internal("the frame and the picture differ in size")));
    }
    let source = Held::new(seat.call(|| unsafe { o.source(&GUID_WICPixelFormat24bppRGB) })??, seat);
    let step = match facts.tile_rows {
        Some(t) if t > 0 => t,
        _ => h,
    };
    let mut own = filled(stride * step.min(h) as usize).map_err(|_| Failed::Memory)?;
    let mut y0 = 0u32;
    while y0 < h {
        if cancel.load(Ordering::Acquire) != 0 {
            return Ok(Err(Error::cancelled()));
        }
        let y1 = h.min(y0.saturating_add(step));
        let own = &mut own[..(y1 - y0) as usize * stride];
        let rect = (step < h).then_some((y0, y1, w));
        seat.call(|| unsafe { source.copy(rect, stride, own) })??;
        out.lock().unwrap_or_else(|p| p.into_inner())[y0 as usize * stride..y1 as usize * stride].copy_from_slice(own);
        rows.rows_done(y1);
        y0 = y1;
    }
    Ok(Ok(()))
}

/// Held while Windows' codec decodes a HEIC picture: what its decoder takes, and
/// `codec_copies`. (`Whole::needs` says so beforehand.)
fn room_for_heic(data: &[u8], w: usize, h: usize, cancel: &AtomicI32) -> Result<Room, Error> {
    let own = decoder_memory(Heif::parse(data).ok().as_ref(), w, h) as u128;
    for_decoders(1, own, codec_copies(w, h), cancel).map(|(_, room)| room)
}

/// `room_for_heic`, asked for on the codec's thread while another waits for that one. If
/// not `may_wait`, that is one of the pool, which who holds the room may need: then for a
/// second at most.
fn room_at_open(data: &[u8], w: usize, h: usize, may_wait: bool) -> Result<Room, Error> {
    let mut looks = 0;
    loop {
        match room_for_heic(data, w, h, &AtomicI32::new(i32::from(!may_wait))) {
            // (After one look.)
            Err(e) if e.kind == crate::ErrorKind::Cancelled && looks < 250 => looks += 1,
            got => return got,
        }
    }
}

/// Any other HEIC picture, at open, as Python decodes it, and its label. The
/// failures of Windows' codec give Python's words (`_unreadable("heif")`), its
/// memory checks TooBig and MemoryError.
pub(super) fn heic_at_open(data: &Arc<Mapped>, header: &Header, budget: Budget) -> Result<(Decoded, String), Error> {
    heic_codec()?;
    let ext = crate::sniff::extension(&header.file);
    let kind = kind_from_ext(&ext);
    let own = |w: usize, h: usize| decoder_memory(Heif::parse(data).ok().as_ref(), w, h);
    let check = room_check(budget, kind.unwrap_or("picture"), own);
    let held = Mutex::new(None);
    let may_wait = crate::room::may_wait();
    let room = |w, h, c, bits| {
        check(w, h, c, bits)?;
        let room = room_at_open(data, w, h, may_wait).map_err(|_| messages::NO_MEMORY_TO_READ)?;
        *held.lock().unwrap_or_else(|p| p.into_inner()) = Some(room);
        Ok(())
    };
    let got = Mutex::new(None);
    let ran = watched(data, &|ole, data, seat| {
        let frame = unsafe { decode_in_apartment(ole, data, &room, seat) }?;
        *got.lock().unwrap_or_else(|p| p.into_inner()) = Some(frame);
        Ok(())
    });
    let frame = ran.and_then(|()| got.into_inner().unwrap_or_else(|p| p.into_inner()).ok_or(Failed::Memory)).map_err(|f| match f {
        Failed::TooBig(why) if why != messages::NO_MEMORY_TO_READ => Error::too_big(why).final_(),
        Failed::TooBig(_) | Failed::Memory => Error::memory(messages::NO_MEMORY_TO_READ),
        Failed::NotPorted(why) => {
            Error::unreadable(messages::unreadable_kind(header.kind.display_name()), [format!("Windows codecs: {why}")]).final_()
        }
        f => heic_failed(&f),
    })?;
    drop(held);
    let (decoded, label) = wic_pixels(frame, kind).map_err(|r| match r {
        Refused::Said(why) => Error::unreadable(messages::unreadable_kind(header.kind.display_name()), [why]).final_(),
        Refused::Error(e) => e,
        Refused::Unidentified => Error::internal("unidentified"),
    })?;
    if decoded.width == 0 || decoded.height == 0 {
        return Err(heic_unreadable(vec!["Windows codecs: the picture has no pixels".to_string()]));
    }
    Ok((decoded, label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[path = "../../../../tests/common/job.rs"]
    mod job;
    #[path = "../../../../tests/common/stands.rs"]
    mod stands;

    /// The pool's thread waits for the codec's, that one for room, and who holds that for a
    /// thread of the pool: it is told that there is none, soon.
    #[test]
    fn the_codecs_thread_waits_for_no_room_that_the_pool_holds() {
        crate::room::by_itself("small::wic::tests::room_that_the_pool_holds");
    }

    #[test]
    #[ignore = "promises all memory: the_codecs_thread_waits_for_no_room_that_the_pool_holds runs it"]
    fn room_that_the_pool_holds() {
        let _held = crate::room::made_up(1 << 60);
        let (tell, told) = std::sync::mpsc::channel();
        dfv_core::api::pool_for(1).install(|| {
            let may_wait = crate::room::may_wait();
            std::thread::spawn(move || tell.send(room_at_open(&[], 100, 100, may_wait).err()));
        });
        assert!(told.recv_timeout(Duration::from_secs(10)).expect("it waits for ever").is_some());
    }

    /// Who waits has to wait no longer than this.
    const MOST: Duration = Duration::from_secs(15);

    /// Media Foundation begins with a thread of COM's. With no memory for one it asks COM to
    /// end it all the same, and waits for ever, before a lock of its own (P6-H1: 484 KB to
    /// 1.2 MB before the end of memory, one time in three). So a HEIC never opened, nor did
    /// one after it when there was memory again.
    #[test]
    fn a_decoder_that_cannot_begin_is_not_waited_for() {
        let rooms = Mutex::new((400..1000).step_by(20));
        std::thread::scope(|s| {
            for _ in 0..6 {
                s.spawn(|| {
                    while let Some(kb) = { rooms.lock().unwrap().next() } {
                        let mut run = std::process::Command::new(std::env::current_exe().unwrap());
                        std::os::windows::process::CommandExt::creation_flags(&mut run, 0x0800_0000); // CREATE_NO_WINDOW
                        run.args(["--exact", "--ignored", "--nocapture", "small::wic::tests::begins_with_little_memory"]);
                        run.env("DFV_TEST_LITTLE", kb.to_string()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
                        let mut run = run.spawn().unwrap();
                        let (start, mut ended) = (Instant::now(), None);
                        while ended.is_none() && start.elapsed() < MOST * 3 {
                            std::thread::sleep(Duration::from_millis(20));
                            ended = run.try_wait().unwrap();
                        }
                        _ = run.kill();
                        let said = std::io::read_to_string(run.stdout.take().unwrap()).unwrap();
                        let said: Vec<_> = said.lines().filter(|l| l.contains("KB: ") || l.starts_with("stands")).collect();
                        println!("{}", said.join("\n"));
                        // (One that Windows or Rust ends for want of memory did not wait.)
                        assert!(ended.is_some(), "{kb} KB: it waits for ever");
                        assert!(!said.iter().any(|l| l.contains("too long")), "{said:?}");
                    }
                });
            }
        });
    }

    #[test]
    #[ignore = "holds the process to a limit: a_decoder_that_cannot_begin_is_not_waited_for runs it"]
    fn begins_with_little_memory() {
        let kb: u64 = std::env::var("DFV_TEST_LITTLE").unwrap().parse().unwrap();
        let begin = || {
            let start = Instant::now();
            // (Where it stands when it takes long, before anybody goes on without it.)
            stands::from(Duration::from_secs(2));
            let crew = Crew { n: 1, apart: true, each: 0, pixels: 0, stop: &|| (), cancel: &AtomicI32::new(0) };
            let ran = crate::small::hevc_decoder::with_session(crate::small::hevc_decoder::Road::Windows, &crew, &|_| Ok(()));
            stands::over();
            (ran, start.elapsed())
        };
        stands::watch();
        let job = job::Job::of_this_process();
        job.set(Some(job::committed() + (kb << 10)));
        let little = begin();
        job.set(None);
        let left = crew::THREADS_LEFT.load(Ordering::Relaxed);
        let then = begin();
        let long = if little.1.max(then.1) > MOST { ", too long" } else { "" };
        println!("{kb} KB: {little:?}, {left} left; with memory again {then:?}{long}");
        // (One that stands there holds others up no more.)
        assert!(left == 0 || then.1 < Duration::from_secs(5));
    }

    unsafe extern "system" fn begins(_: *const c_void, _: u32) -> HRESULT {
        HRESULT(0)
    }

    unsafe extern "system" fn never_begins(_: *const c_void, _: u32) -> HRESULT {
        never_ends();
        HRESULT(0)
    }

    unsafe extern "system" fn never_ends() {
        std::thread::sleep(Duration::from_secs(3600));
    }

    /// COM may never come back from its end, which waits for the threads of a codec: the
    /// picture that was made is there all the same, and soon (P6-H1).
    #[test]
    fn an_apartment_that_never_ends_holds_nobody_up() {
        crate::room::by_itself("small::wic::tests::an_apartment_that_never_ends");
    }

    #[test]
    #[ignore = "who comes after is refused: an_apartment_that_never_ends_holds_nobody_up runs it"]
    fn an_apartment_that_never_ends() {
        let ends = |init: CoInitializeEx, work: fn(&Arc<Seat>) -> Result<u8, Failed>| {
            let real = ole().unwrap();
            let ole = Box::leak(Box::new(Ole { init, uninit: never_ends, create: real.create }));
            let (tell, told) = std::sync::mpsc::channel();
            std::thread::spawn(move || tell.send(in_the_apartment_of(ole, |_, seat| work(seat))));
            told.recv_timeout(Duration::from_secs(50)).expect("it waits for ever")
        };
        let before = crew::THREADS_LEFT.load(Ordering::Relaxed);
        std::thread::scope(|s| {
            s.spawn(|| assert!(matches!(ends(begins, |_| Ok(7)), Ok(7))));
            // (Its error stays its own, too.)
            s.spawn(|| assert!(matches!(ends(begins, |_| Err(Failed::NoCom("so".into()))), Err(Failed::NoCom(w)) if w == "so")));
            // Something else that ends before COM does and doesn't come back: what `with_session` does.
            s.spawn(|| assert!(matches!(ends(begins, |seat| seat.last(|| unsafe { never_ends() }).map(|()| 7)), Err(Failed::Memory))));
            s.spawn(|| assert!(matches!(ends(never_begins, |_| Ok(7)), Err(Failed::Memory))));
        });
        assert!(crew::THREADS_LEFT.load(Ordering::Relaxed) >= before + 4);
        // Who comes now isn't left standing there as well.
        let start = Instant::now();
        assert!(matches!(in_apartment(|_, _| Ok(7)), Err(Failed::Memory)));
        assert!(start.elapsed() < Duration::from_secs(5));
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

    #[test]
    fn store_packages_are_looked_up_by_prefix() {
        // Whatever is installed, a name no package has is not found, and
        // the check itself works (it is not None) on a user's own PC.
        assert_eq!(store_package("DFV.NoSuchPackage.0f3a"), Some(false));
        // Every package name starts with its publisher's: some "Microsoft." is there.
        assert_eq!(store_package("microsoft."), Some(true), "lower case matches too");
    }
}
