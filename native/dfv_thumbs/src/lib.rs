//! The Explorer's small pictures of files (docs/EXPLORER_THUMBNAILS.md): a DLL that
//! Windows loads into a process of its own, asks for one picture after the other, and ends a
//! few seconds after the last. It has one class, with a stream to begin with and a bitmap in
//! the end. What DFV can't make, whoever made that type's pictures before is asked for.
//!
//! No log, no window, no network. Nothing is registered here: `keys.rs`.
#![cfg(windows)]

#[allow(dead_code)] // (the program's: here it is only asked who was there before)
mod keys;
mod picture;

use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use dfv_engine::{kinds::KINDS, sys};
use dfv_jobs::service::{Code, Fault, Pixels};
use windows::core::{Error, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, ERROR_ALREADY_INITIALIZED, E_ACCESSDENIED, E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, E_POINTER,
    E_UNEXPECTED, HMODULE, S_FALSE, S_OK,
};
use windows::Win32::Graphics::Gdi::{CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP};
use windows::Win32::System::Com::{CoCreateInstance, IClassFactory, IClassFactory_Impl, IStream, CLSCTX_INPROC_SERVER, STREAM_SEEK_SET};
use windows::Win32::System::LibraryLoader::{GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithStream, IInitializeWithStream_Impl};
use windows::Win32::UI::Shell::{IThumbnailProvider, IThumbnailProvider_Impl, WTSAT_ARGB, WTSAT_RGB, WTS_ALPHATYPE, WTS_E_FAILEDEXTRACTION};

/// Memory that isn't there: large requests are refused, small ones never (PHASE6_DESIGN 3).
#[global_allocator]
static ALLOC: sys::alloc::Alloc = sys::alloc::Alloc;

/// `keys::CLASS`.
const CLASS: GUID = GUID::from_u128(0x409607bc_907d_4fb2_89cb_37adfffef8f7);
/// The longest side that is made. (The Explorer asks for up to 1280.)
const LARGEST: u32 = 4096;

// -------------------------------------------------------------------------- the picture

#[windows_core::implement(IInitializeWithStream, IThumbnailProvider, Agile = false)]
#[derive(Default)]
struct Thumbnail {
    stream: Mutex<Option<Given>>,
}

/// The stream we were given.
struct Given(IStream);

// SAFETY: registered as "Apartment" and not agile: COM lets only the thread that made the
// object at it, and the stream is that thread's, too.
unsafe impl Send for Given {}

impl IInitializeWithStream_Impl for Thumbnail_Impl {
    fn Initialize(&self, stream: Ref<IStream>, _mode: u32) -> Result<()> {
        caught(|| {
            let mut held = self.stream.lock().map_err(|_| E_UNEXPECTED)?;
            if held.is_some() {
                return Err(ERROR_ALREADY_INITIALIZED.into());
            }
            *held = Some(Given(stream.ok()?.clone()));
            Ok(())
        })
    }
}

impl IThumbnailProvider_Impl for Thumbnail_Impl {
    fn GetThumbnail(&self, side: u32, bitmap: *mut HBITMAP, alpha: *mut WTS_ALPHATYPE) -> Result<()> {
        if bitmap.is_null() || alpha.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: there is room for both, as the caller says.
        unsafe {
            bitmap.write(HBITMAP::default());
            alpha.write(WTSAT_RGB);
        }
        caught(|| {
            if side == 0 {
                return Err(E_INVALIDARG.into());
            }
            let stream = self.stream.lock().ok().and_then(|s| s.as_ref().map(|s| s.0.clone())).ok_or(E_UNEXPECTED)?;
            let (made, kind) = made(&stream, side)?;
            // SAFETY: as above.
            unsafe {
                bitmap.write(made);
                alpha.write(kind);
            }
            Ok(())
        })
    }
}

/// Nothing of ours ends the process it is a guest in.
fn caught<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(E_FAIL.into()))
}

/// Ours, or that of whoever made them before.
fn made(stream: &IStream, side: u32) -> Result<(HBITMAP, WTS_ALPHATYPE)> {
    let about = picture::about(stream);
    let ours = match &about {
        // (It comes to us by the key of a program that one of our types belongs to, too.)
        Ok(about) if !KINDS.iter().any(|k| k.ready() && k.exts.contains(&&*about.ext)) => Err(Fault::new(Code::Unsupported, "none of our types")),
        Ok(about) => picture::make(stream, about, side.min(LARGEST), &picture::LIMITS).and_then(|p| bitmap(&p)),
        Err(fault) => Err(fault.clone()),
    };
    let fault = match ours {
        Ok(ours) => return Ok(ours),
        Err(fault) => fault,
    };
    // (Another would fetch a file that is online only as well.)
    if let (Ok(about), true) = (&about, fault.code != Code::NotAvailable) {
        if let Some(theirs) = keys::before(&about.ext).and_then(|class| theirs(&class, stream, side).ok()) {
            return Ok(theirs);
        }
    }
    Err(Error::from_hresult(match fault.code {
        Code::NoMemory => E_OUTOFMEMORY,
        Code::NotAvailable => E_ACCESSDENIED,
        _ => WTS_E_FAILEDEXTRACTION,
    }))
}

/// The same stream for the class that was asked before us.
fn theirs(class: &str, stream: &IStream, side: u32) -> Result<(HBITMAP, WTS_ALPHATYPE)> {
    let hex: String = class.chars().filter(char::is_ascii_hexdigit).collect();
    let class = u128::from_str_radix(&hex, 16).ok().filter(|_| hex.len() == 32).map(GUID::from_u128).filter(|c| *c != CLASS).ok_or(E_INVALIDARG)?;
    let (mut bitmap, mut alpha) = (HBITMAP::default(), WTS_ALPHATYPE::default());
    // SAFETY: COM, on the thread that Windows gave us the stream on; room for both answers.
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let maker: IUnknown = CoCreateInstance(&class, None::<&IUnknown>, CLSCTX_INPROC_SERVER)?;
        maker.cast::<IInitializeWithStream>()?.Initialize(stream, 0)?;
        maker.cast::<IThumbnailProvider>()?.GetThumbnail(side, &mut bitmap, &mut alpha)?;
    }
    if bitmap.is_invalid() { Err(E_FAIL.into()) } else { Ok((bitmap, alpha)) }
}

/// The form the Explorer takes: 32 bits, from the top down, straight alpha.
fn bitmap(p: &Pixels) -> std::result::Result<(HBITMAP, WTS_ALPHATYPE), Fault> {
    let header = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: p.width as i32,
        biHeight: -(p.height as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let (info, mut bits) = (BITMAPINFO { bmiHeader: header, ..Default::default() }, std::ptr::null_mut());
    // SAFETY: a header that lives, and a place for the address.
    let made = unsafe { CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) };
    let Some(made) = made.ok().filter(|_| !bits.is_null()) else { return Err(Fault::new(Code::NoMemory, "no bitmap")) };
    // SAFETY: that many bytes, width x height of 4 (`picture::make` has looked), and nobody else has them yet.
    let to = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), p.rgba.len()) };
    for (to, from) in to.chunks_exact_mut(4).zip(p.rgba.chunks_exact(4)) {
        to.copy_from_slice(&[from[2], from[1], from[0], from[3]]);
    }
    let clear = p.rgba.chunks_exact(4).any(|p| p[3] != 255);
    Ok((made, if clear { WTSAT_ARGB } else { WTSAT_RGB }))
}

// ------------------------------------------------------------------- what COM asks for

#[windows_core::implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, interface: *const GUID, object: *mut *mut c_void) -> Result<()> {
        if object.is_null() || interface.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: as the caller says.
        unsafe { object.write(std::ptr::null_mut()) };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        caught(|| {
            let made: IUnknown = Thumbnail::default().into();
            // SAFETY: as above.
            unsafe { made.query(interface, object).ok() }
        })
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// Once the class has been asked for, the DLL stays: its threads go on.
static STAYS: AtomicBool = AtomicBool::new(false);

fn stay() {
    if !STAYS.swap(true, Ordering::AcqRel) {
        let (mut us, how) = (HMODULE::default(), GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN);
        // SAFETY: an address in this DLL, and a place for the answer.
        let _ = unsafe { GetModuleHandleExW(how, PCWSTR(stay as fn() as *const u16), &mut us) };
        // (Stacks can grow when there is no memory left, as in the program's `main`.)
        sys::guard();
    }
}

/// # Safety
/// COM's: `object` is null, or there is room for a pointer; the other two are GUIDs.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(class: *const GUID, interface: *const GUID, object: *mut *mut c_void) -> HRESULT {
    if object.is_null() || class.is_null() || interface.is_null() {
        return E_POINTER;
    }
    // SAFETY: as the caller says.
    unsafe {
        object.write(std::ptr::null_mut());
        if *class != CLASS {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        caught(|| {
            stay();
            let made: IUnknown = Factory.into();
            made.query(interface, object).ok()
        })
        .into()
    }
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if STAYS.load(Ordering::Acquire) { S_FALSE } else { S_OK }
}

#[cfg(test)]
mod com_tests;
