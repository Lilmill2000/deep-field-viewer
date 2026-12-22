//! Ctrl+O and drag and drop (PHASE3_DESIGN §6.2), through the lazy DLLs of
//! §1.2: nothing here is linked at start-up.
//!
//! - The open dialog (`choose_image`): `IFileOpenDialog` from ole32's
//!   `CoCreateInstance`, COM started on the window's thread
//!   (`COINIT_APARTMENTTHREADED`) the first time. Its title, start folder and
//!   filters are the question's (`os::Ask::Open`, asked by `app_events`). The
//!   interface's methods are called through its vtable (the `windows`
//!   crate's wrappers would build an `Error` from a failed HRESULT, which
//!   imports oleaut32 at start-up).
//! - Drag and drop (`dragEnterEvent` / `dropEvent`, 2896-2903): turned on
//!   after the first frame with shell32's `DragAcceptFiles`; `WM_DROPFILES`
//!   opens the first file dropped (`DragQueryFileW`, `DragFinish`).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{Interface, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IFileOpenDialog_Vtbl, IShellItem, IShellItem_Vtbl, FILEOPENDIALOGOPTIONS,
    FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH,
};

use super::lazy::{OLE32, SHELL32};
use super::os::Filter;

const CLSCTX_INPROC_SERVER: u32 = 0x1;
const COINIT_APARTMENTTHREADED: u32 = 0x2;
const COINIT_DISABLE_OLE1DDE: u32 = 0x4;

static COM_STARTED: AtomicBool = AtomicBool::new(false);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Each filter's words and its pattern list (`*.tif;*.tiff;...`), as the
/// dialog takes them.
fn specs(filters: &[Filter]) -> Vec<(Vec<u16>, Vec<u16>)> {
    filters.iter().map(|f| (wide(&f.label), wide(&f.patterns.join(";")))).collect()
}

/// A COM object's vtable.
///
/// # Safety
/// `p` is a live interface pointer whose vtable starts with `V`.
unsafe fn vt<V>(p: *mut c_void) -> &'static V {
    // SAFETY: the caller's promise; the vtable outlives the object's use here.
    unsafe { &**(p as *const *const V) }
}

/// IUnknown::Release.
///
/// # Safety
/// `p` is a live interface pointer we hold a reference on.
unsafe fn release(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: every COM vtable starts with IUnknown's.
        unsafe { (vt::<windows::core::IUnknown_Vtbl>(p).Release)(p) };
    }
}

/// CoInitializeEx on this thread, once.
fn start_com() -> bool {
    if COM_STARTED.load(Ordering::Acquire) {
        return true;
    }
    type CoInitializeEx = unsafe extern "system" fn(*const c_void, u32) -> HRESULT;
    let Some(f) = OLE32.proc(b"CoInitializeEx\0") else { return false };
    // SAFETY: the documented signature of CoInitializeEx.
    let f: CoInitializeEx = unsafe { std::mem::transmute(f) };
    // SAFETY: no reserved pointer; the window's own thread.
    let hr = unsafe { f(std::ptr::null(), COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    // S_OK, S_FALSE (already), or RPC_E_CHANGED_MODE (another model: COM is up anyway).
    let ok = hr.0 >= 0 || hr.0 as u32 == 0x8001_0106;
    COM_STARTED.store(ok, Ordering::Release);
    ok
}

/// The shell item of a folder, or null.
fn folder_item(path: &str) -> *mut c_void {
    type Create = unsafe extern "system" fn(PCWSTR, *mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
    let Some(f) = SHELL32.proc(b"SHCreateItemFromParsingName\0") else { return std::ptr::null_mut() };
    // SAFETY: the documented signature of SHCreateItemFromParsingName.
    let f: Create = unsafe { std::mem::transmute(f) };
    let w = wide(path);
    let mut item: *mut c_void = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path, no bind context, IShellItem's IID and an out pointer.
    let hr = unsafe { f(PCWSTR(w.as_ptr()), std::ptr::null_mut(), &IShellItem::IID, &mut item) };
    if hr.0 < 0 {
        return std::ptr::null_mut();
    }
    item
}

/// The open dialog over `owner`, starting in `start`: the path chosen, or
/// None (cancelled, or the dialog could not be made). Runs a modal loop:
/// call it with no borrow of the window's state held.
pub fn choose_image(owner: HWND, title: &str, start: &str, filters: &[Filter]) -> Option<String> {
    if !start_com() {
        return None;
    }
    type CoCreateInstance = unsafe extern "system" fn(*const GUID, *mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT;
    type CoTaskMemFree = unsafe extern "system" fn(*const c_void);
    let create = OLE32.proc(b"CoCreateInstance\0")?;
    let free = OLE32.proc(b"CoTaskMemFree\0")?;
    // SAFETY: the documented signatures.
    let (create, free): (CoCreateInstance, CoTaskMemFree) = unsafe { (std::mem::transmute(create), std::mem::transmute(free)) };
    let mut dlg: *mut c_void = std::ptr::null_mut();
    // SAFETY: the dialog's CLSID and IID and an out pointer.
    let hr = unsafe { create(&FileOpenDialog, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &IFileOpenDialog::IID, &mut dlg) };
    if hr.0 < 0 || dlg.is_null() {
        return None;
    }
    // SAFETY: `dlg` is a live IFileOpenDialog until released below.
    let v = unsafe { vt::<IFileOpenDialog_Vtbl>(dlg) };
    let fd = &v.base__;
    let texts = specs(filters);
    let specs: Vec<COMDLG_FILTERSPEC> =
        texts.iter().map(|(name, spec)| COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }).collect();
    let title = wide(title);
    let mut chosen = None;
    // SAFETY: vtable calls on the live dialog with arguments that outlive them.
    unsafe {
        let _ = (fd.SetFileTypes)(dlg, specs.len() as u32, specs.as_ptr());
        let _ = (fd.SetFileTypeIndex)(dlg, 1);
        let _ = (fd.SetTitle)(dlg, PCWSTR(title.as_ptr()));
        let mut opts = FILEOPENDIALOGOPTIONS(0);
        if (fd.GetOptions)(dlg, &mut opts).0 >= 0 {
            let _ = (fd.SetOptions)(dlg, FILEOPENDIALOGOPTIONS(opts.0 | FOS_FORCEFILESYSTEM.0));
        }
        let folder = folder_item(start);
        if !folder.is_null() {
            let _ = (fd.SetFolder)(dlg, folder);
            release(folder);
        }
        if (fd.base__.Show)(dlg, owner).0 >= 0 {
            let mut item: *mut c_void = std::ptr::null_mut();
            if (fd.GetResult)(dlg, &mut item).0 >= 0 && !item.is_null() {
                let iv = vt::<IShellItem_Vtbl>(item);
                let mut name = PWSTR::null();
                if (iv.GetDisplayName)(item, SIGDN_FILESYSPATH, &mut name).0 >= 0 && !name.is_null() {
                    chosen = name.to_string().ok();
                    free(name.0 as *const c_void);
                }
                release(item);
            }
        }
        release(dlg);
    }
    chosen.filter(|p| !p.is_empty())
}

/// Turn drag and drop on for `hwnd` (after the first frame, §3.5 step 3).
pub fn accept_files(hwnd: HWND) -> bool {
    type DragAcceptFiles = unsafe extern "system" fn(HWND, i32);
    let Some(f) = SHELL32.proc(b"DragAcceptFiles\0") else { return false };
    // SAFETY: the documented signature; our own window.
    unsafe {
        let f: DragAcceptFiles = std::mem::transmute(f);
        f(hwnd, 1);
    }
    true
}

/// The first file of a `WM_DROPFILES`'s HDROP (and the drop is finished).
///
/// # Safety
/// `hdrop` is the wParam of a `WM_DROPFILES` sent to this process.
pub unsafe fn dropped(hdrop: usize) -> Option<String> {
    type DragQueryFileW = unsafe extern "system" fn(usize, u32, *mut u16, u32) -> u32;
    type DragFinish = unsafe extern "system" fn(usize);
    let query = SHELL32.proc(b"DragQueryFileW\0")?;
    let finish = SHELL32.proc(b"DragFinish\0")?;
    // SAFETY: the documented signatures; the HDROP is the caller's.
    unsafe {
        let query: DragQueryFileW = std::mem::transmute(query);
        let finish: DragFinish = std::mem::transmute(finish);
        let count = query(hdrop, u32::MAX, std::ptr::null_mut(), 0);
        let mut first = None;
        if count > 0 {
            let n = query(hdrop, 0, std::ptr::null_mut(), 0);
            let mut buf = vec![0u16; n as usize + 1];
            let got = query(hdrop, 0, buf.as_mut_ptr(), buf.len() as u32);
            if got > 0 {
                first = Some(String::from_utf16_lossy(&buf[..got as usize]));
            }
        }
        finish(hdrop);
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_as_the_dialog_takes_it() {
        let f = Filter { label: "Images (*.tif *.png)".into(), patterns: vec!["*.tif".into(), "*.png".into()] };
        assert_eq!(specs(&[f]), [(wide("Images (*.tif *.png)"), wide("*.tif;*.png"))]);
    }
}
