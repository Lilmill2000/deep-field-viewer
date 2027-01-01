//! Windows' HEVC decoder (Media Foundation's, from the Store's HEVC Video
//! Extensions) driven as plain functions: a coded picture in, NV12 out, or P010
//! where it has 10 bits (PHASE5_DESIGN 4.2, P5-2b; PHASE6_DESIGN 5.1, P6-F11).
//!
//! mfplat.dll is loaded the first time a HEIC is loaded, never at start-up,
//! and every call goes straight through an interface's table (`wic.rs` says
//! why). [`Running`] is Media Foundation running: it finds the decoder once
//! and makes as many instances as asked. All of it is let go when the
//! picture is done, and Media Foundation shut down, so nothing runs while no
//! HEIC is loading.
//!
//! Refused memory the decoder may wait for ever, so each call into it is a call of the
//! thread's `Seat` (`crew.rs`), and uses nothing but what is that thread's own.
//!
//! Every failure here is a [`Failed`] whose words hardly anybody sees: the next
//! decoder there is reads the picture instead (`hevc_decoder.rs`), or Windows'
//! HEIF codec.

use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::LibraryLoader::GetProcAddress;

use super::crew::{Held, Seat, DECODERS};
use super::heif::{Coded, Failed, Nv12, Take};
use super::wic::{check, system_dll};
use crate::sys::spare;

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
/// edition of Windows) has no mfplat.dll. (That it couldn't be loaded isn't kept:
/// it may have been for want of memory.)
fn platform() -> Result<&'static Platform, Failed> {
    static MF: OnceLock<Platform> = OnceLock::new();
    if let Some(mf) = MF.get() {
        return Ok(mf);
    }
    let load = || unsafe {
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
    };
    let mf = load().map_err(Failed::NoCom)?;
    Ok(MF.get_or_init(|| mf))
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

/// As if no decoder were installed (`hevc_decoder::windows_decoder_missing`).
pub static FAILS: AtomicBool = AtomicBool::new(false);
/// So many starts more find none, and so many pictures more are refused, as when memory is for a
/// moment (`hevc_decoder::windows_decoder_falters`).
pub static MISSED: AtomicUsize = AtomicUsize::new(0);
pub static REFUSED: AtomicUsize = AtomicUsize::new(0);

fn one_less(of: &AtomicUsize) -> bool {
    of.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok()
}

/// Media Foundation running, and the HEVC decoder found. Used on threads of
/// one multithreaded apartment, which must outlive it.
pub struct Running {
    mf: &'static Platform,
    /// Makes the decoders; one thread at a time.
    maker: Mutex<Option<IMFActivate>>,
    /// False: it began, and something was missing then.
    whole: bool,
}

// SAFETY: the activation object is used by one thread at a time (the lock),
// all in the multithreaded apartment, where COM objects may change threads.
unsafe impl Send for Running {}
// SAFETY: as above.
unsafe impl Sync for Running {}

impl Running {
    /// Start Media Foundation and find the HEVC decoder.
    ///
    /// # Safety
    /// The calling thread is in the multithreaded apartment.
    pub unsafe fn start(pin: &dyn Fn() -> bool) -> Result<Arc<Running>, Failed> {
        if FAILS.load(Ordering::Relaxed) || one_less(&MISSED) {
            return Err(wrong("is not installed"));
        }
        unsafe {
            let mf = platform()?;
            let owes = OWED.load(Ordering::Acquire) > 0;
            let pays = owes && !spare::short() && pin();
            STALE.store(owes && !pays, Ordering::Release);
            if pays {
                for _ in 0..OWED.swap(0, Ordering::AcqRel) {
                    let _ = (mf.shutdown)();
                }
            }
            check("MFStartup", (mf.startup)(MF_VERSION, MFSTARTUP_LITE))?;
            // (From here on, dropping it shuts Media Foundation down.)
            let mut running = Running { mf, maker: Mutex::new(None), whole: false };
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
            *running.lock() = Some(first.ok_or_else(|| wrong("is not installed"))?);
            running.whole = true;
            Ok(Arc::new(running))
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<IMFActivate>> {
        self.maker.lock().unwrap_or_else(|p| p.into_inner())
    }
}

/// The same for one thread. (One that was left in a call keeps it running.)
pub struct Session {
    pub running: Arc<Running>,
    pub(super) seat: Arc<Seat>,
}

impl Session {
    /// A new decoder for pictures of `width` x `height` with 8 or 10 `bits`, with
    /// `threads` threads of its own (0: as many as it likes). It must be dropped
    /// before the session.
    ///
    /// # Safety
    /// The calling thread is in the multithreaded apartment.
    pub unsafe fn decoder(&self, width: u32, height: u32, bits: u8, threads: u32) -> Result<Decoder<'_>, Failed> {
        // SAFETY: the caller's.
        self.seat.call(|| unsafe { self.decoder_that((width, height), bits, threads, true) })?
    }

    /// `at_once`: a picture out for every picture in. That takes less memory than
    /// many at once, and the first rows are there sooner; no picture of several
    /// slices comes then (`give`). To be called in a call of the seat's.
    unsafe fn decoder_that(&self, need: (u32, u32), bits: u8, threads: u32, at_once: bool) -> Result<Decoder<'_>, Failed> {
        let (width, height) = need;
        unsafe {
            let t = {
                let guard = self.running.lock();
                let maker = guard.as_ref().ok_or_else(|| wrong("is not installed"))?;
                let mut p = null_mut();
                check("ActivateObject", (maker.vtable().ActivateObject)(maker.as_raw(), &IMFTransform::IID, &mut p))?;
                let t = Held::new(IMFTransform::from_raw(there(p)?), &self.seat);
                DECODERS.fetch_add(1, Ordering::Relaxed);
                // Else the next call would give this very decoder again.
                check("DetachObject", (maker.vtable().DetachObject)(maker.as_raw()))?;
                t
            };
            let v = t.vtable();
            let mut p = null_mut();
            check("GetAttributes", (v.GetAttributes)(t.as_raw(), &mut p))?;
            let settings = IMFAttributes::from_raw(there(p)?);
            // (Without either setting the decoder works all the same, so a refusal is
            // not a failure.)
            if at_once {
                let _ = (settings.vtable().SetUINT32)(settings.as_raw(), &MF_LOW_LATENCY, 1);
            }
            if threads > 0 {
                let _ = (settings.vtable().SetUINT32)(settings.as_raw(), &WORKER_THREADS, threads);
            }
            let mut p = null_mut();
            check("MFCreateMediaType", (self.running.mf.media_type)(&mut p))?;
            let ty = IMFMediaType::from_raw(there(p)?);
            let tv = &ty.vtable().base__;
            check("SetGUID", (tv.SetGUID)(ty.as_raw(), &MF_MT_MAJOR_TYPE, &MFMediaType_Video))?;
            check("SetGUID", (tv.SetGUID)(ty.as_raw(), &MF_MT_SUBTYPE, &MFVideoFormat_HEVC))?;
            check("SetUINT64", (tv.SetUINT64)(ty.as_raw(), &MF_MT_FRAME_SIZE, u64::from(width) << 32 | u64::from(height)))?;
            check("SetInputType", (v.SetInputType)(t.as_raw(), 0, ty.as_raw(), 0))?;
            let mut d = Decoder { t, session: self, out: None, size: (0, 0, 0), need, bits, threads, at_once, next: 0 };
            d.layout()?;
            d.message(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING)?;
            d.message(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;
            Ok(d)
        }
    }
}

/// How many times Media Foundation is still to be shut down. Without memory its end waits
/// for ever, for a thread of COM's that never started or one of the system's pool that can't
/// (`wic::tests`; P6-H1). So that is done at the next `start` with memory, which else would
/// find the empty list of decoders again that was made without; COM's apartment is held first,
/// and nobody waits for its thread.
static OWED: AtomicUsize = AtomicUsize::new(0);
/// The last start couldn't pay it: that no decoder was found may still be the shortage's word.
pub static STALE: AtomicBool = AtomicBool::new(false);

impl Drop for Running {
    fn drop(&mut self) {
        *self.lock() = None;
        if !self.whole || spare::short() {
            OWED.fetch_add(1, Ordering::AcqRel);
            return;
        }
        // SAFETY: started in `start`; the decoders are gone (they borrow their session).
        unsafe {
            let _ = (self.mf.shutdown)();
        }
    }
}

/// One HEVC decoder, with a buffer for one picture out.
pub struct Decoder<'a> {
    t: Held<IMFTransform>,
    session: &'a Session,
    /// The sample its pictures are written into, with its one buffer.
    out: Option<(IMFSample, IMFMediaBuffer)>,
    /// Its pictures' width, height and stride (the output type's).
    size: (u32, u32, usize),
    /// The size its pictures must at least have, and their depth: 8 bits come as
    /// NV12, 10 as P010.
    need: (u32, u32),
    bits: u8,
    /// How it was made.
    threads: u32,
    at_once: bool,
    /// Pictures given to it so far.
    next: i64,
}

/// What a call that went well gave. None: short of memory, Windows' decoder says that all is well
/// and gives nothing (`GetOutputAvailableType`; the program ended there. P6-N3i).
fn there(p: *mut c_void) -> Result<*mut c_void, Failed> {
    if p.is_null() { Err(Failed::Memory) } else { Ok(p) }
}

impl Decoder<'_> {
    unsafe fn message(&self, m: MFT_MESSAGE_TYPE) -> Result<(), Failed> {
        check("ProcessMessage", self.session.seat.call(|| unsafe { (self.t.called().vtable().ProcessMessage)(self.t.called().as_raw(), m, 0) })?)
    }

    /// Bytes of a sample.
    fn wide(&self) -> usize {
        if self.bits > 8 { 2 } else { 1 }
    }

    /// Choose NV12 or P010 for the output, and learn its size. To be called in a call of
    /// the seat's.
    unsafe fn layout(&mut self) -> Result<(), Failed> {
        unsafe {
            let v = self.t.called().vtable();
            let want = if self.bits > 8 { MFVideoFormat_P010 } else { MFVideoFormat_NV12 };
            for i in 0..32 {
                let mut p = null_mut();
                check("GetOutputAvailableType", (v.GetOutputAvailableType)(self.t.called().as_raw(), 0, i, &mut p))?;
                let ty = IMFMediaType::from_raw(there(p)?);
                let tv = &ty.vtable().base__;
                let mut sub = GUID::zeroed();
                check("GetGUID", (tv.GetGUID)(ty.as_raw(), &MF_MT_SUBTYPE, &mut sub))?;
                if sub != want {
                    continue;
                }
                check("SetOutputType", (v.SetOutputType)(self.t.called().as_raw(), 0, ty.as_raw(), 0))?;
                let mut size = 0u64;
                check("GetUINT64", (tv.GetUINT64)(ty.as_raw(), &MF_MT_FRAME_SIZE, &mut size))?;
                let (w, h) = ((size >> 32) as u32, size as u32);
                let mut stride = 0u32;
                if (tv.GetUINT32)(ty.as_raw(), &MF_MT_DEFAULT_STRIDE, &mut stride).0 < 0 {
                    stride = w.saturating_mul(self.wide() as u32);
                }
                // (A stride is signed: a picture upside down has a negative one.)
                if w == 0 || h == 0 || h % 2 != 0 || stride > i32::MAX as u32 || (stride as usize) < w as usize * self.wide() || stride as usize % self.wide() != 0 {
                    return Err(wrong("lays its pictures out in a way this reader does not know"));
                }
                self.size = (w, h, stride as usize);
                self.out = None;
                return Ok(());
            }
            Err(wrong("does not give the layout this reader knows"))
        }
    }

    /// A sample with one buffer of `bytes` bytes.
    unsafe fn sample(&self, bytes: usize) -> Result<(IMFSample, IMFMediaBuffer), Failed> {
        unsafe {
            let mf = self.session.running.mf;
            let bytes = u32::try_from(bytes).map_err(|_| wrong("cannot take a picture of 4 GB"))?;
            let mut p = null_mut();
            check("MFCreateMemoryBuffer", (mf.buffer)(bytes, &mut p))?;
            let buffer = IMFMediaBuffer::from_raw(there(p)?);
            let mut p = null_mut();
            check("MFCreateSample", (mf.sample)(&mut p))?;
            let sample = IMFSample::from_raw(there(p)?);
            check("AddBuffer", (sample.vtable().AddBuffer)(sample.as_raw(), buffer.as_raw()))?;
            Ok((sample, buffer))
        }
    }

    /// Give it a coded picture: its parameter sets `head`, then the NAL units, each
    /// after a start code. Every picture that comes out goes to `take`.
    ///
    /// # Safety
    /// As [`Session::decoder`].
    pub unsafe fn give(&mut self, head: &[u8], nals: &[&[u8]], take: &mut Take) -> Result<(), Failed> {
        let mut parts = Vec::new();
        parts.try_reserve_exact(1 + 2 * nals.len()).map_err(|_| Failed::Memory)?;
        parts.push(head);
        nals.iter().for_each(|n| parts.extend([&[0u8, 0, 0, 1][..], n]));
        // (Told to give each picture at once, it gives none of several slices: it
        // refuses the next, or stays silent. Found by F9.)
        let slices = nals.iter().filter(|n| n.first().is_some_and(|b| b >> 1 & 63 < 32)).count();
        // SAFETY: the caller's.
        unsafe {
            if self.at_once && slices > 1 {
                if self.next > 0 {
                    self.finish(take)?;
                }
                let next = self.next;
                let session = self.session;
                *self = session.seat.call(|| session.decoder_that(self.need, self.bits, self.threads, false))??;
                // (Not left while the old one went.)
                session.seat.call(|| ())?;
                self.next = next;
            }
            self.send(&parts, take)
        }
    }

    unsafe fn send(&mut self, parts: &[&[u8]], take: &mut Take) -> Result<(), Failed> {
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
            let seat = &self.session.seat;
            let input = |t: &Held<IMFTransform>| seat.call(|| (t.called().vtable().ProcessInput)(t.called().as_raw(), 0, sample.as_raw(), 0));
            let mut hr = input(&self.t)?;
            if hr == MF_E_NOTACCEPTING {
                while self.picture(take)? {}
                hr = input(&self.t)?;
            }
            // (E_FAIL: what it says itself when it was refused memory.)
            check("ProcessInput", if one_less(&REFUSED) { HRESULT(0x80004005u32 as i32) } else { hr })?;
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
                    let (hr, info) = self.session.seat.call(|| {
                        let mut info = MFT_OUTPUT_STREAM_INFO::default();
                        ((self.t.called().vtable().GetOutputStreamInfo)(self.t.called().as_raw(), 0, &mut info), info)
                    })?;
                    check("GetOutputStreamInfo", hr)?;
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
                let hr = self.session.seat.call(|| (self.t.called().vtable().ProcessOutput)(self.t.called().as_raw(), 0, 1, &mut data, &mut status));
                ManuallyDrop::drop(&mut data.pSample);
                ManuallyDrop::drop(&mut data.pEvents);
                let hr = hr?;
                if hr == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    return Ok(false);
                }
                if hr == MF_E_TRANSFORM_STREAM_CHANGE {
                    let session = self.session;
                    session.seat.call(|| self.layout())??;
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
                    {
                        let (y, uv) = std::slice::from_raw_parts(at, bytes).split_at(uv);
                        let px = Nv12 { y, uv, stride };
                        take((time / TICK) as usize, if self.bits > 8 { Coded::P010(px) } else { Coded::Nv12(px) })
                    }
                };
                check("Unlock", (bv.Unlock)(buffer.as_raw()))?;
                taken?;
                return Ok(true);
            }
            Err(wrong("keeps changing its pictures' layout"))
        }
    }
}
