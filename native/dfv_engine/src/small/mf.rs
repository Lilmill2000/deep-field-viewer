//! Windows' HEVC decoder (Media Foundation's, from the Store's HEVC Video
//! Extensions) driven as plain functions: a coded picture in, NV12 out
//! (PHASE5_DESIGN 4.2, P5-2b).
//!
//! mfplat.dll is loaded the first time a HEIC is loaded, never at start-up,
//! and every call goes straight through an interface's table (`wic.rs` says
//! why). [`Session`] is Media Foundation running: it finds the decoder once
//! and makes as many instances as asked. All of it is let go when the
//! picture is done, and Media Foundation shut down, so nothing runs while no
//! HEIC is loading.
//!
//! Every failure here is a [`Failed`] whose words nobody sees: the caller
//! has Windows' HEIF codec read the picture instead.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr::null_mut;
use std::sync::{Mutex, OnceLock};

use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::LibraryLoader::GetProcAddress;

use super::heif::{Failed, Nv12, Take};
use super::wic::{check, in_apartment, system_dll};

type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type Shutdown = unsafe extern "system" fn() -> HRESULT;
type Create = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type CreateBuffer = unsafe extern "system" fn(u32, *mut *mut c_void) -> HRESULT;
type EnumEx = unsafe extern "system" fn(
    GUID,
    u32,
    *const MFT_REGISTER_TYPE_INFO,
    *const MFT_REGISTER_TYPE_INFO,
    *mut *mut *mut c_void,
    *mut u32,
) -> HRESULT;
type TaskMemFree = unsafe extern "system" fn(*mut c_void);

struct Platform {
    startup: Startup,
    shutdown: Shutdown,
    media_type: Create,
    sample: Create,
    buffer: CreateBuffer,
    enumerate: EnumEx,
    free: TaskMemFree,
}

/// mfplat.dll's functions (and ole32.dll's `CoTaskMemFree`), loaded the
/// first time they are wanted. A PC without Media Foundation (an "N"
/// edition of Windows) has no mfplat.dll.
fn platform() -> Result<&'static Platform, Failed> {
    static MF: OnceLock<Result<Platform, String>> = OnceLock::new();
    MF.get_or_init(|| unsafe {
        type Any = unsafe extern "system" fn() -> isize;
        let (mf, ole) = (system_dll("mfplat.dll")?, system_dll("ole32.dll")?);
        let get = |lib, f: &[u8]| {
            GetProcAddress(lib, windows::core::PCSTR(f.as_ptr())).ok_or_else(|| "mfplat.dll lacks a function".to_string())
        };
        Ok(Platform {
            startup: std::mem::transmute::<Any, Startup>(get(mf, b"MFStartup\0")?),
            shutdown: std::mem::transmute::<Any, Shutdown>(get(mf, b"MFShutdown\0")?),
            media_type: std::mem::transmute::<Any, Create>(get(mf, b"MFCreateMediaType\0")?),
            sample: std::mem::transmute::<Any, Create>(get(mf, b"MFCreateSample\0")?),
            buffer: std::mem::transmute::<Any, CreateBuffer>(get(mf, b"MFCreateMemoryBuffer\0")?),
            enumerate: std::mem::transmute::<Any, EnumEx>(get(mf, b"MFTEnumEx\0")?),
            free: std::mem::transmute::<Any, TaskMemFree>(get(ole, b"CoTaskMemFree\0")?),
        })
    })
    .as_ref()
    .map_err(|e| Failed::NoCom(e.clone()))
}

/// `CODECAPI_AVDecNumWorkerThreads`: a decoder's threads of its own.
const WORKER_THREADS: GUID = GUID::from_u128(0x9561C3E8_EA9E_4435_9B1E_A93E691894D8);
/// A synchronous decoder, registered for all or for this user (the Store's
/// extension is found among these), the best first.
const FLAGS: u32 = (MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_LOCALMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0) as u32;
/// Pictures are told apart by their sample time, this far apart (100 ns units).
const TICK: i64 = 400_000;

fn wrong(what: &str) -> Failed {
    Failed::NotPorted(format!("the HEVC decoder {what}"))
}

/// This system decodes HEVC (`heif::plan` asks it of every decoder).
pub const READY: bool = true;

/// `work` with a session, on a thread of the multithreaded apartment.
pub fn with_session(work: impl FnOnce(&Session) + Send) -> Result<(), Failed> {
    in_apartment(|_| {
        // SAFETY: this thread is in the multithreaded apartment, and so,
        // while it is, is every pool thread (none enters another).
        let session = unsafe { Session::start() }?;
        work(&session);
        Ok(())
    })
}

/// Media Foundation running, and the HEVC decoder found. Used on threads of
/// one multithreaded apartment, which must outlive it.
pub struct Session {
    mf: &'static Platform,
    /// Makes the decoders; one thread at a time.
    maker: Mutex<Option<IMFActivate>>,
}

// SAFETY: the activation object is used by one thread at a time (the lock),
// all in the multithreaded apartment, where COM objects may change threads.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Session {
    /// Start Media Foundation and find the HEVC decoder.
    ///
    /// # Safety
    /// The calling thread is in the multithreaded apartment.
    pub unsafe fn start() -> Result<Session, Failed> {
        unsafe {
            let mf = platform()?;
            check("MFStartup", (mf.startup)(MF_VERSION, MFSTARTUP_LITE))?;
            // (From here on, dropping it shuts Media Foundation down.)
            let session = Session { mf, maker: Mutex::new(None) };
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_HEVC };
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
            let (mut list, mut n) = (null_mut(), 0u32);
            check("MFTEnumEx", (mf.enumerate)(MFT_CATEGORY_VIDEO_DECODER, FLAGS, &input, &output, &mut list, &mut n))?;
            let mut first = None;
            if !list.is_null() {
                for i in 0..n as usize {
                    let p = *list.add(i);
                    if !p.is_null() {
                        // (Each is taken over, and all but the first let go.)
                        let a = IMFActivate::from_raw(p);
                        first.get_or_insert(a);
                    }
                }
                (mf.free)(list as *mut c_void);
            }
            *session.lock() = Some(first.ok_or_else(|| wrong("is not installed"))?);
            Ok(session)
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<IMFActivate>> {
        self.maker.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A new decoder for pictures of `width` x `height`, with `threads`
    /// threads of its own (0: as many as it likes). It must be dropped
    /// before the session.
    ///
    /// # Safety
    /// The calling thread is in the multithreaded apartment.
    pub unsafe fn decoder(&self, width: u32, height: u32, threads: u32) -> Result<Decoder<'_>, Failed> {
        unsafe {
            let t = {
                let guard = self.lock();
                let maker = guard.as_ref().ok_or_else(|| wrong("is not installed"))?;
                let mut p = null_mut();
                check("ActivateObject", (maker.vtable().ActivateObject)(maker.as_raw(), &IMFTransform::IID, &mut p))?;
                let t = IMFTransform::from_raw(p);
                // Else the next call would give this very decoder again.
                check("DetachObject", (maker.vtable().DetachObject)(maker.as_raw()))?;
                t
            };
            let v = t.vtable();
            let mut p = null_mut();
            check("GetAttributes", (v.GetAttributes)(t.as_raw(), &mut p))?;
            let settings = IMFAttributes::from_raw(p);
            // A picture out for every picture in. (Without either setting the
            // decoder works all the same, so a refusal is not a failure.)
            let _ = (settings.vtable().SetUINT32)(settings.as_raw(), &MF_LOW_LATENCY, 1);
            if threads > 0 {
                let _ = (settings.vtable().SetUINT32)(settings.as_raw(), &WORKER_THREADS, threads);
            }
            let mut p = null_mut();
            check("MFCreateMediaType", (self.mf.media_type)(&mut p))?;
            let ty = IMFMediaType::from_raw(p);
            let tv = &ty.vtable().base__;
            check("SetGUID", (tv.SetGUID)(ty.as_raw(), &MF_MT_MAJOR_TYPE, &MFMediaType_Video))?;
            check("SetGUID", (tv.SetGUID)(ty.as_raw(), &MF_MT_SUBTYPE, &MFVideoFormat_HEVC))?;
            check("SetUINT64", (tv.SetUINT64)(ty.as_raw(), &MF_MT_FRAME_SIZE, u64::from(width) << 32 | u64::from(height)))?;
            check("SetInputType", (v.SetInputType)(t.as_raw(), 0, ty.as_raw(), 0))?;
            let mut d = Decoder { t, session: self, out: None, size: (0, 0, 0), need: (width, height), next: 0 };
            d.nv12()?;
            d.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
            d.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;
            Ok(d)
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        *self.lock() = None;
        // SAFETY: started in `start`; the decoders are gone (they borrow it).
        unsafe {
            let _ = (self.mf.shutdown)();
        }
    }
}

/// One HEVC decoder, with a buffer for one picture out.
pub struct Decoder<'a> {
    t: IMFTransform,
    session: &'a Session,
    /// The sample its pictures are written into, with its one buffer.
    out: Option<(IMFSample, IMFMediaBuffer)>,
    /// Its pictures' width, height and stride (the output type's).
    size: (u32, u32, usize),
    /// The size its pictures must at least have.
    need: (u32, u32),
    /// Pictures given to it so far.
    next: i64,
}

impl Decoder<'_> {
    unsafe fn message(&self, m: MFT_MESSAGE_TYPE) -> Result<(), Failed> {
        check("ProcessMessage", unsafe { (self.t.vtable().ProcessMessage)(self.t.as_raw(), m, 0) })
    }

    /// Choose NV12 for the output, and learn its size.
    unsafe fn nv12(&mut self) -> Result<(), Failed> {
        unsafe {
            let v = self.t.vtable();
            for i in 0..32 {
                let mut p = null_mut();
                check("GetOutputAvailableType", (v.GetOutputAvailableType)(self.t.as_raw(), 0, i, &mut p))?;
                let ty = IMFMediaType::from_raw(p);
                let tv = &ty.vtable().base__;
                let mut sub = GUID::zeroed();
                check("GetGUID", (tv.GetGUID)(ty.as_raw(), &MF_MT_SUBTYPE, &mut sub))?;
                if sub != MFVideoFormat_NV12 {
                    continue;
                }
                check("SetOutputType", (v.SetOutputType)(self.t.as_raw(), 0, ty.as_raw(), 0))?;
                let mut size = 0u64;
                check("GetUINT64", (tv.GetUINT64)(ty.as_raw(), &MF_MT_FRAME_SIZE, &mut size))?;
                let (w, h) = ((size >> 32) as u32, size as u32);
                let mut stride = 0u32;
                if (tv.GetUINT32)(ty.as_raw(), &MF_MT_DEFAULT_STRIDE, &mut stride).0 < 0 {
                    stride = w;
                }
                // (A stride is signed: a picture upside down has a negative one.)
                if w == 0 || h == 0 || h % 2 != 0 || stride > i32::MAX as u32 || stride < w {
                    return Err(wrong("lays its pictures out in a way this reader does not know"));
                }
                self.size = (w, h, stride as usize);
                self.out = None;
                return Ok(());
            }
            Err(wrong("does not give NV12"))
        }
    }

    /// A sample with one buffer of `bytes` bytes.
    unsafe fn sample(&self, bytes: usize) -> Result<(IMFSample, IMFMediaBuffer), Failed> {
        unsafe {
            let mf = self.session.mf;
            let bytes = u32::try_from(bytes).map_err(|_| wrong("cannot take a picture of 4 GB"))?;
            let mut p = null_mut();
            check("MFCreateMemoryBuffer", (mf.buffer)(bytes, &mut p))?;
            let buffer = IMFMediaBuffer::from_raw(p);
            let mut p = null_mut();
            check("MFCreateSample", (mf.sample)(&mut p))?;
            let sample = IMFSample::from_raw(p);
            check("AddBuffer", (sample.vtable().AddBuffer)(sample.as_raw(), buffer.as_raw()))?;
            Ok((sample, buffer))
        }
    }

    /// Give it a coded picture: `parts` joined. Every picture that comes out
    /// goes to `take`.
    ///
    /// # Safety
    /// As [`Session::decoder`].
    pub unsafe fn give(&mut self, parts: &[&[u8]], take: &mut Take) -> Result<(), Failed> {
        unsafe {
            let size: usize = parts.iter().map(|p| p.len()).sum();
            let (sample, buffer) = self.sample(size)?;
            let bv = buffer.vtable();
            let (mut to, mut room) = (null_mut(), 0u32);
            check("Lock", (bv.Lock)(buffer.as_raw(), &mut to, &mut room, null_mut()))?;
            let fits = size <= room as usize;
            if fits {
                let mut at = 0;
                for p in parts {
                    // SAFETY: `size`, the sum of the parts, is at most `room`.
                    std::ptr::copy_nonoverlapping(p.as_ptr(), to.add(at), p.len());
                    at += p.len();
                }
            }
            check("Unlock", (bv.Unlock)(buffer.as_raw()))?;
            if !fits {
                return Err(wrong("was given too small a buffer"));
            }
            check("SetCurrentLength", (bv.SetCurrentLength)(buffer.as_raw(), size as u32))?;
            let sv = sample.vtable();
            check("SetSampleTime", (sv.SetSampleTime)(sample.as_raw(), self.next * TICK))?;
            check("SetSampleDuration", (sv.SetSampleDuration)(sample.as_raw(), TICK))?;
            self.next += 1;
            let input = (self.t.vtable().ProcessInput, self.t.as_raw());
            let mut hr = (input.0)(input.1, 0, sample.as_raw(), 0);
            if hr == MF_E_NOTACCEPTING {
                while self.picture(take)? {}
                hr = (input.0)(input.1, 0, sample.as_raw(), 0);
            }
            check("ProcessInput", hr)?;
            while self.picture(take)? {}
            Ok(())
        }
    }

    /// No more pictures come: hand out those still inside.
    ///
    /// # Safety
    /// As [`Session::decoder`].
    pub unsafe fn finish(&mut self, take: &mut Take) -> Result<(), Failed> {
        unsafe {
            self.message(MFT_MESSAGE_NOTIFY_END_OF_STREAM)?;
            self.message(MFT_MESSAGE_COMMAND_DRAIN)?;
            while self.picture(take)? {}
            Ok(())
        }
    }

    /// The next decoded picture, when there is one.
    unsafe fn picture(&mut self, take: &mut Take) -> Result<bool, Failed> {
        unsafe {
            for _ in 0..8 {
                if self.out.is_none() {
                    let mut info = MFT_OUTPUT_STREAM_INFO::default();
                    check("GetOutputStreamInfo", (self.t.vtable().GetOutputStreamInfo)(self.t.as_raw(), 0, &mut info))?;
                    if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0 {
                        return Err(wrong("gives samples of its own"));
                    }
                    let (_, h, stride) = self.size;
                    self.out = Some(self.sample((info.cbSize as usize).max(stride * h as usize * 3 / 2))?);
                }
                let Some((sample, buffer)) = &self.out else { return Err(wrong("has no buffer")) };
                let mut data = MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(Some(sample.clone())),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                };
                let mut status = 0u32;
                let hr = (self.t.vtable().ProcessOutput)(self.t.as_raw(), 0, 1, &mut data, &mut status);
                ManuallyDrop::drop(&mut data.pSample);
                ManuallyDrop::drop(&mut data.pEvents);
                if hr == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    return Ok(false);
                }
                if hr == MF_E_TRANSFORM_STREAM_CHANGE {
                    self.nv12()?;
                    continue;
                }
                check("ProcessOutput", hr)?;
                if data.dwStatus & MFT_OUTPUT_DATA_BUFFER_INCOMPLETE.0 as u32 != 0 {
                    return Err(wrong("gave a picture in pieces"));
                }
                let sv = sample.vtable();
                let mut corrupt = 0u32;
                let said = (sv.base__.GetUINT32)(sample.as_raw(), &MFSampleExtension_FrameCorruption, &mut corrupt);
                if said.0 >= 0 && corrupt != 0 {
                    return Err(wrong("says the picture data is damaged"));
                }
                let mut time = 0i64;
                check("GetSampleTime", (sv.GetSampleTime)(sample.as_raw(), &mut time))?;
                if time < 0 || time % TICK != 0 || time / TICK >= self.next {
                    return Err(wrong("gave a picture nobody asked for"));
                }
                let (w, h, stride) = self.size;
                if w < self.need.0 || h < self.need.1 {
                    return Err(wrong("gave a picture of another size"));
                }
                let bv = buffer.vtable();
                let (mut at, mut filled) = (null_mut(), 0u32);
                check("Lock", (bv.Lock)(buffer.as_raw(), &mut at, null_mut(), &mut filled))?;
                let uv = stride * h as usize;
                let bytes = uv + uv / 2;
                let taken = if (filled as usize) < bytes {
                    Err(wrong("gave a picture cut short"))
                } else {
                    // SAFETY: the buffer is locked and holds `filled` bytes.
                    take((time / TICK) as usize, Nv12 { bytes: std::slice::from_raw_parts(at, bytes), stride, uv })
                };
                check("Unlock", (bv.Unlock)(buffer.as_raw()))?;
                taken?;
                return Ok(true);
            }
            Err(wrong("keeps changing its pictures' layout"))
        }
    }
}
