//! The file dialogs and drag and drop on Windows (PHASE3_DESIGN §6.2), through
//! the lazy DLLs of §1.2: nothing here is linked at start-up.
//!
//! - The dialogs (`choose_file`): `IFileOpenDialog` and `IFileSaveDialog` from
//!   ole32's `CoCreateInstance`, COM started on the window's thread
//!   (`COINIT_APARTMENTTHREADED`) the first time. Title, start and filters are
//!   the question's (`os::Ask`, asked by `app_events`). The interfaces' methods
//!   are called through their vtable (the `windows` crate's wrappers would
//!   build an `Error` from a failed HRESULT, which imports oleaut32 at
//!   start-up).
//! - Drag and drop (`dragEnterEvent` / `dropEvent`, 2896-2903): turned on
//!   after the first frame with shell32's `DragAcceptFiles`; `WM_DROPFILES`
//!   brings the files dropped (`DragQueryFileW`, `DragFinish`).

use std::ffi::{c_void, OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{Interface, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileDialog_Vtbl, IFileOpenDialog, IFileSaveDialog, IShellItem, IShellItem_Vtbl,
    FILEOPENDIALOGOPTIONS, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};

use super::lazy::{OLE32, SHELL32};
use super::os::{Ask, Filter};

const CLSCTX_INPROC_SERVER: u32 = 0x1;
const COINIT_APARTMENTTHREADED: u32 = 0x2;
const COINIT_DISABLE_OLE1DDE: u32 = 0x4;

static COM_STARTED: AtomicBool = AtomicBool::new(false);

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(Some(0)).collect()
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
fn folder_item(path: &Path) -> *mut c_void {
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

/// A file dialog, filled in: let go when dropped. (The open and the save
/// dialog's vtables both begin with `IFileDialog`'s, which has all that is used.)
struct Dialog(*mut c_void);

impl Drop for Dialog {
    fn drop(&mut self) {
        // SAFETY: the reference `new` was given.
        unsafe { release(self.0) };
    }
}

impl Dialog {
    /// The dialog of an `Ask::Open`, `Folder` or `Save`, not shown yet.
    fn new(question: &Ask) -> Option<Dialog> {
        let (class, id, title, folder, filters) = match question {
            Ask::Open { title, folder, filters } => (&FileOpenDialog, &IFileOpenDialog::IID, title, folder.as_path(), filters),
            Ask::Folder { title, folder } => (&FileOpenDialog, &IFileOpenDialog::IID, title, folder.as_path(), &Vec::new()),
            Ask::Save { title, start, filters, .. } => {
                (&FileSaveDialog, &IFileSaveDialog::IID, title, start.parent().unwrap_or(Path::new("")), filters)
            }
            Ask::Message { .. } => return None,
        };
        if !start_com() {
            return None;
        }
        type CoCreateInstance = unsafe extern "system" fn(*const GUID, *mut c_void, u32, *const GUID, *mut *mut c_void) -> HRESULT;
        // SAFETY: the documented signature.
        let create: CoCreateInstance = unsafe { std::mem::transmute(OLE32.proc(b"CoCreateInstance\0")?) };
        let mut dlg: *mut c_void = std::ptr::null_mut();
        // SAFETY: the dialog's CLSID and IID and an out pointer.
        let hr = unsafe { create(class, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, id, &mut dlg) };
        if hr.0 < 0 || dlg.is_null() {
            return None;
        }
        let dialog = Dialog(dlg);
        let fd = dialog.calls();
        let texts = specs(filters);
        let specs: Vec<COMDLG_FILTERSPEC> =
            texts.iter().map(|(name, spec)| COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) }).collect();
        let title = wide(title);
        // SAFETY: vtable calls on the live dialog with arguments that outlive them.
        unsafe {
            let _ = (fd.SetFileTypes)(dlg, specs.len() as u32, specs.as_ptr());
            let _ = (fd.SetFileTypeIndex)(dlg, 1);
            let _ = (fd.SetTitle)(dlg, PCWSTR(title.as_ptr()));
            let mut opts = FILEOPENDIALOGOPTIONS(0);
            if (fd.GetOptions)(dlg, &mut opts).0 >= 0 {
                let folders = if matches!(question, Ask::Folder { .. }) { FOS_PICKFOLDERS.0 } else { 0 };
                let _ = (fd.SetOptions)(dlg, FILEOPENDIALOGOPTIONS(opts.0 | FOS_FORCEFILESYSTEM.0 | folders));
            }
            let folder = folder_item(folder);
            if !folder.is_null() {
                let _ = (fd.SetFolder)(dlg, folder);
                release(folder);
            }
            if let Ask::Save { start, chosen, .. } = question {
                let _ = (fd.SetFileTypeIndex)(dlg, *chosen as u32 + 1);
                // With an extension of its own to add, the dialog gives a name
                // typed without one the type's, before it asks whether to
                // replace a file, and follows when another type is picked.
                if let Some(e) = filters.get(*chosen).and_then(|f| f.patterns.first()).and_then(|p| p.strip_prefix("*.")) {
                    let e = wide(e);
                    let _ = (fd.SetDefaultExtension)(dlg, PCWSTR(e.as_ptr()));
                }
                let name = wide(start.file_name().unwrap_or_default());
                let _ = (fd.SetFileName)(dlg, PCWSTR(name.as_ptr()));
            }
        }
        Some(dialog)
    }

    fn calls(&self) -> &'static IFileDialog_Vtbl {
        // SAFETY: a live IFileOpenDialog or IFileSaveDialog, both IFileDialogs.
        unsafe { vt::<IFileDialog_Vtbl>(self.0) }
    }

    /// Show it over `owner`: the file chosen, and which filter is picked in the end.
    fn show(&self, owner: HWND) -> Option<(PathBuf, usize)> {
        let fd = self.calls();
        // SAFETY: vtable calls on the live dialog; the item is ours to release.
        unsafe {
            if (fd.base__.Show)(self.0, owner).0 < 0 {
                return None;
            }
            let mut item: *mut c_void = std::ptr::null_mut();
            if (fd.GetResult)(self.0, &mut item).0 < 0 || item.is_null() {
                return None;
            }
            let path = item_path(item);
            release(item);
            Some((path?, self.filter()))
        }
    }

    /// The filter picked now.
    fn filter(&self) -> usize {
        let mut n = 0u32;
        // SAFETY: a vtable call on the live dialog with a number to fill.
        let _ = unsafe { (self.calls().GetFileTypeIndex)(self.0, &mut n) };
        (n as usize).saturating_sub(1)
    }
}

/// Where the file of a shell item is.
///
/// # Safety
/// `item` is a live IShellItem.
unsafe fn item_path(item: *mut c_void) -> Option<PathBuf> {
    let mut name = PWSTR::null();
    // SAFETY: the caller's item; an out pointer.
    let hr = unsafe { (vt::<IShellItem_Vtbl>(item).GetDisplayName)(item, SIGDN_FILESYSPATH, &mut name) };
    // SAFETY: a NUL-terminated string of COM's.
    (hr.0 >= 0).then(|| unsafe { take(name) }).flatten().map(PathBuf::from)
}

/// A string COM made for us, and its memory given back. None: empty, or none.
///
/// # Safety
/// `s` is null or a NUL-terminated string from CoTaskMemAlloc.
unsafe fn take(s: PWSTR) -> Option<OsString> {
    if s.is_null() {
        return None;
    }
    type CoTaskMemFree = unsafe extern "system" fn(*const c_void);
    // SAFETY: the caller's string; the documented signature.
    unsafe {
        let text = OsString::from_wide(s.as_wide());
        if let Some(free) = OLE32.proc(b"CoTaskMemFree\0") {
            std::mem::transmute::<*const c_void, CoTaskMemFree>(free)(s.0 as *const c_void);
        }
        Some(text).filter(|t| !t.is_empty())
    }
}

/// Ask an `Ask::Open`, `Folder` or `Save` over `owner`: the file and the filter
/// picked, or None (cancelled, or the dialog could not be made). Runs a modal
/// loop: call it with no borrow of the window's state held.
pub fn choose_file(owner: HWND, question: &Ask) -> Option<(PathBuf, usize)> {
    Dialog::new(question)?.show(owner)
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

/// The files of a `WM_DROPFILES`'s HDROP (and the drop is finished).
///
/// # Safety
/// `hdrop` is the wParam of a `WM_DROPFILES` sent to this process.
pub unsafe fn dropped(hdrop: usize) -> Vec<PathBuf> {
    type DragQueryFileW = unsafe extern "system" fn(usize, u32, *mut u16, u32) -> u32;
    type DragFinish = unsafe extern "system" fn(usize);
    let (Some(query), Some(finish)) = (SHELL32.proc(b"DragQueryFileW\0"), SHELL32.proc(b"DragFinish\0")) else {
        return Vec::new();
    };
    // SAFETY: the documented signatures; the HDROP is the caller's.
    unsafe {
        let query: DragQueryFileW = std::mem::transmute(query);
        let finish: DragFinish = std::mem::transmute(finish);
        let files = (0..query(hdrop, u32::MAX, std::ptr::null_mut(), 0))
            .filter_map(|i| {
                let mut buf = vec![0u16; query(hdrop, i, std::ptr::null_mut(), 0) as usize + 1];
                let got = query(hdrop, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                (got > 0).then(|| OsString::from_wide(&buf[..got]).into())
            })
            .collect();
        finish(hdrop);
        files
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

    /// The dialogs made and filled in, and what they then say of themselves:
    /// they are never shown here.
    #[test]
    fn the_dialogs_take_the_question() {
        let dir = std::env::temp_dir().join(format!("dfv-dialog-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let filter = |label: &str, p: &[&str]| Filter { label: label.into(), patterns: p.iter().map(|p| p.to_string()).collect() };
        let folder_of = |d: &Dialog| {
            let mut item: *mut c_void = std::ptr::null_mut();
            // SAFETY: the live dialog; an item to release.
            unsafe {
                assert!((d.calls().GetFolder)(d.0, &mut item).0 >= 0);
                let p = item_path(item);
                release(item);
                p.map(|p| p.canonicalize().unwrap())
            }
        };
        let name_of = |d: &Dialog| {
            let mut name = PWSTR::null();
            // SAFETY: the live dialog; a string to take.
            unsafe {
                let _ = (d.calls().GetFileName)(d.0, &mut name);
                take(name)
            }
        };
        let open = Dialog::new(&Ask::Open {
            title: "Open an image".into(),
            folder: dir.clone(),
            filters: vec![filter("Images", &["*.tif", "*.png"]), filter("All files", &["*.*"])],
        });
        let save = Dialog::new(&Ask::Save {
            title: "Save as".into(),
            start: dir.join("Straße \u{2033}.webp"),
            filters: vec![filter("PNG (*.png)", &["*.png"]), filter("WebP (*.webp)", &["*.webp"])],
            chosen: 1,
        });
        let (open, save) = (open.expect("an open dialog"), save.expect("a save dialog"));
        let there = Some(dir.canonicalize().unwrap());
        assert_eq!((folder_of(&open), name_of(&open), open.filter()), (there.clone(), None, 0));
        assert_eq!((folder_of(&save), name_of(&save), save.filter()), (there, Some("Straße \u{2033}.webp".into()), 1));
        let folders = Dialog::new(&Ask::Folder { title: "Folder".into(), folder: dir.clone() }).expect("a dialog for a folder");
        assert_eq!(folder_of(&folders), Some(dir.canonicalize().unwrap()));
        let picks = |d: &Dialog| {
            let mut opts = FILEOPENDIALOGOPTIONS(0);
            // SAFETY: the live dialog; its options to fill.
            assert!(unsafe { (d.calls().GetOptions)(d.0, &mut opts) }.0 >= 0);
            opts.0 & FOS_PICKFOLDERS.0 != 0
        };
        assert_eq!([picks(&folders), picks(&open), picks(&save)], [true, false, false]);
        let mut opts = FILEOPENDIALOGOPTIONS(0);
        // SAFETY: the live dialog; its options to fill.
        assert!(unsafe { (save.calls().GetOptions)(save.0, &mut opts) }.0 >= 0);
        let asks = windows::Win32::UI::Shell::FOS_OVERWRITEPROMPT.0;
        assert_eq!(opts.0 & (FOS_FORCEFILESYSTEM.0 | asks), FOS_FORCEFILESYSTEM.0 | asks, "it asks before a file is replaced");
        drop((open, save));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A drop of several files, as Explorer gives it (DROPFILES, then the
    /// names, each with a NUL, and one more NUL).
    #[test]
    fn every_file_of_a_drop() {
        use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
        let drop_of = |names: &[&str]| {
            // pFiles (20), the point, not in the frame, wide.
            let mut b: Vec<u8> = [20u32, 0, 0, 0, 1].iter().flat_map(|v| v.to_le_bytes()).collect();
            b.extend(names.iter().flat_map(|n| wide(n)).chain(Some(0)).flat_map(|u| u.to_le_bytes()));
            // SAFETY: a block of the size written, which `dropped` frees.
            unsafe {
                let block = GlobalAlloc(GMEM_MOVEABLE, b.len()).unwrap();
                std::ptr::copy_nonoverlapping(b.as_ptr(), GlobalLock(block) as *mut u8, b.len());
                let _ = GlobalUnlock(block);
                dropped(block.0 as usize)
            }
        };
        let names = ["C:\\a\\1.tif", "D:\\b\\\u{4e2d} \u{1f600}.png", "C:\\a\\folder"];
        assert_eq!(drop_of(&names), names.map(PathBuf::from));
        assert_eq!(drop_of(&names[..1]), [PathBuf::from(names[0])]);
        assert!(drop_of(&[]).is_empty());
    }
}
