//! Taskbar identity and the window icon (PHASE3_DESIGN §6.10), after the
//! first frame.
//!
//! - The window's property store (`SHGetPropertyStoreForWindow`, lazy
//!   shell32) gets the four properties the Python app sets
//!   (`windows_relaunch_info`, deep_field_viewer.py:2980-3034), in its order,
//!   the AppUserModel ID last: RelaunchCommand `"{exe}"`,
//!   RelaunchIconResource `{icon.ico},0` (else `{exe},0`),
//!   RelaunchDisplayNameResource `Deep Field Viewer`, ID
//!   `DeepFieldViewer.Viewer`. The store is called through its vtable, as
//!   Python's ctypes code does (no COM bindings, nothing at load time).
//! - COM: the call is tried first with nothing initialised on the main
//!   thread. Only if it answers `CO_E_NOTINITIALIZED` is an STA made
//!   (`CoInitializeEx` from lazy ole32) and the call tried again. The
//!   outcome (and whether that was needed) is in the test pipe's state.
//!   VERIFIED (P3-8, Windows 11 10.0.26200, test_viewer_placement.py):
//!   `SHGetPropertyStoreForWindow` answers S_OK on the main thread with no
//!   COM initialised, so no STA is made and ole32 is not loaded by this
//!   step; the four values read back from another process. The fallback is
//!   kept for other Windows builds.
//! - `SetCurrentProcessExplicitAppUserModelID` is not used: it has to come
//!   before any window, which would put shell32 on the start-up path.
//! - The icon: `icon.ico` from the exe's folder, else (in a build folder) the
//!   repository root (three folders up from `native\target\release`), loaded
//!   with `LoadImageW(LR_LOADFROMFILE)`, else the one in the program itself
//!   (P6-R2, `resource.rs`: the shipped one has no icon beside it), at the
//!   window's DPI, and set with `WM_SETICON` (big and small).

use std::path::{Path, PathBuf};

#[cfg(windows)]
pub use window::{destroy_icons, identify, set_icon};

/// `deep_field_viewer.APP_ID`.
#[cfg_attr(not(windows), allow(dead_code))]
pub const APP_ID: &str = "DeepFieldViewer.Viewer";
/// `deep_field_viewer.APP_NAME`.
pub const APP_NAME: &str = "Deep Field Viewer";

/// What the identity step did (the test pipe's `taskbar`).
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    /// `SHGetPropertyStoreForWindow`'s first HRESULT (None: shell32 or the
    /// function missing).
    pub first_hr: Option<i32>,
    /// An STA had to be made, and `CoInitializeEx`'s HRESULT.
    pub coinit: Option<i32>,
    /// The HRESULT the store was got with in the end.
    pub hr: Option<i32>,
    /// Each `SetValue`'s HRESULT, in order (pids 2, 3, 4, 5).
    pub set: Vec<i32>,
    pub commit: Option<i32>,
    /// The four values, in order.
    pub values: Vec<String>,
    /// The icon file used for the window, or the program that holds it.
    pub icon: Option<PathBuf>,
}

/// The exe's own path.
#[cfg_attr(not(windows), allow(dead_code))]
fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

/// `icon.ico` beside the exe, else in the repository root (the exe's folder's
/// third parent, `native\target\release` -> the root) for a program as it was
/// built, else None.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn icon_file(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let here = dir.join("icon.ico");
    if here.is_file() {
        return Some(here);
    }
    if exe.file_stem()? != "dfv_app" {
        return None;
    }
    let root = dir.parent()?.parent()?.parent()?.join("icon.ico");
    root.is_file().then_some(root)
}

/// The four values, as Python's `windows_relaunch_info` makes them, with
/// this exe: `"{exe}"`, `{icon},0` (else `{exe},0`), the name, the ID.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn values(exe: &Path, icon: Option<&Path>) -> [String; 4] {
    let exe = exe.to_string_lossy();
    let icon_res = match icon {
        Some(i) => format!("{},0", i.to_string_lossy()),
        None => format!("{exe},0"),
    };
    [format!("\"{exe}\""), icon_res, APP_NAME.to_string(), APP_ID.to_string()]
}

/// Windows' side: the property store and the icons.
#[cfg(windows)]
mod window {
    use std::ffi::c_void;
    use std::path::Path;

    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, LoadImageW, SendMessageW, HICON, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LR_LOADFROMFILE, SM_CXICON,
        SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
    };

    use super::{exe, icon_file, values, Outcome};
    use crate::viewer::lazy::{OLE32, SHELL32};
    use crate::viewer::startup::instance;

    /// The program's icon in its resources (`resource.rs`).
    const ICON: usize = 1;

    const IID_IPROPERTYSTORE: GUID = GUID::from_u128(0x886D8EEB_8CF2_4446_8D02_CDBA1DBDCF99);
    /// `PKEY_AppUserModel_*`'s format id; pids 2 to 5.
    const APPUSERMODEL: GUID = GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3);
    const VT_LPWSTR: u16 = 31;
    const CO_E_NOTINITIALIZED: i32 = 0x800401F0_u32 as i32;
    const COINIT_APARTMENTTHREADED: u32 = 0x2;

    #[repr(C)]
    struct PropertyKey {
        fmtid: GUID,
        pid: u32,
    }

    /// A PROPVARIANT holding a VT_LPWSTR (24 bytes on x64).
    #[repr(C)]
    struct PropVariant {
        vt: u16,
        r1: u16,
        r2: u16,
        r3: u16,
        value: *const u16,
        pad: usize,
    }

    const _: () = assert!(std::mem::size_of::<PropVariant>() == 24 && std::mem::size_of::<PropertyKey>() == 20);

    type GetStore = unsafe extern "system" fn(HWND, *const GUID, *mut *mut c_void) -> i32;
    type SetValue = unsafe extern "system" fn(*mut c_void, *const PropertyKey, *const PropVariant) -> i32;
    type Commit = unsafe extern "system" fn(*mut c_void) -> i32;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;
    type CoInitializeEx = unsafe extern "system" fn(*const c_void, u32) -> i32;

    /// Set the window's relaunch properties and AppUserModel ID (§6.10).
    pub fn identify(hwnd: HWND) -> Outcome {
        let mut out = Outcome::default();
        let exe = exe();
        let icon = icon_file(&exe);
        let vals = values(&exe, icon.as_deref());
        out.values = vals.to_vec();
        out.icon = icon.or(Some(exe));
        let Some(get) = SHELL32.proc(b"SHGetPropertyStoreForWindow\0") else { return out };
        // SAFETY: the documented signature.
        let get: GetStore = unsafe { std::mem::transmute(get) };
        let mut store: *mut c_void = std::ptr::null_mut();
        // SAFETY: our own window; an out pointer.
        let mut hr = unsafe { get(hwnd, &IID_IPROPERTYSTORE, &mut store) };
        out.first_hr = Some(hr);
        if hr == CO_E_NOTINITIALIZED {
            if let Some(init) = OLE32.proc(b"CoInitializeEx\0") {
                // SAFETY: the documented signature; the STA lives as long as the
                // thread (never uninitialised: the window's thread).
                let r = unsafe { (std::mem::transmute::<*const c_void, CoInitializeEx>(init))(std::ptr::null(), COINIT_APARTMENTTHREADED) };
                out.coinit = Some(r);
                // SAFETY: as above.
                hr = unsafe { get(hwnd, &IID_IPROPERTYSTORE, &mut store) };
            }
        }
        out.hr = Some(hr);
        if hr < 0 || store.is_null() {
            return out;
        }
        // SAFETY: `store` is an IPropertyStore: IUnknown's three methods, then
        // GetCount, GetAt, GetValue, SetValue (6), Commit (7).
        unsafe {
            let vtable = *(store as *const *const *const c_void);
            let set: SetValue = std::mem::transmute(*vtable.add(6));
            let commit: Commit = std::mem::transmute(*vtable.add(7));
            let release: Release = std::mem::transmute(*vtable.add(2));
            for (pid, text) in (2u32..=5).zip(vals.iter()) {
                let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
                let key = PropertyKey { fmtid: APPUSERMODEL, pid };
                let value = PropVariant { vt: VT_LPWSTR, r1: 0, r2: 0, r3: 0, value: wide.as_ptr(), pad: 0 };
                out.set.push(set(store, &key, &value));
            }
            out.commit = Some(commit(store));
            release(store);
        }
        out
    }

    /// The window's icons from `icon` (a program: this one) at `dpi` (big and small); the ones they
    /// replace are destroyed. Gives the new handles (0 where loading failed).
    pub fn set_icon(hwnd: HWND, icon: &Path, dpi: u32, old: [isize; 2]) -> [isize; 2] {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = icon.as_os_str().encode_wide().chain(Some(0)).collect();
        let (module, name, how) = if icon.extension().is_some_and(|e| e.eq_ignore_ascii_case("ico")) {
            (None, PCWSTR(wide.as_ptr()), LR_LOADFROMFILE)
        } else {
            // (Its number stands for a name.)
            (Some(instance()), PCWSTR(std::ptr::without_provenance(ICON)), LR_DEFAULTCOLOR)
        };
        let load = |cx, cy| -> isize {
            // SAFETY: a NUL-terminated file name, or a resource's number.
            unsafe { LoadImageW(module, name, IMAGE_ICON, GetSystemMetricsForDpi(cx, dpi), GetSystemMetricsForDpi(cy, dpi), how) }
            .map_or(0, |h| h.0 as isize)
        };
        let new = [load(SM_CXICON, SM_CYICON), load(SM_CXSMICON, SM_CYSMICON)];
        for (i, which) in [ICON_BIG, ICON_SMALL].into_iter().enumerate() {
            if new[i] != 0 {
                // SAFETY: our own window and an icon we loaded.
                unsafe {
                    SendMessageW(hwnd, WM_SETICON, Some(WPARAM(which as usize)), Some(LPARAM(new[i])));
                }
                destroy_icons([old[i], 0]);
            }
        }
        [if new[0] != 0 { new[0] } else { old[0] }, if new[1] != 0 { new[1] } else { old[1] }]
    }

    /// The icons `set_icon` gave, once no window has them any more.
    pub fn destroy_icons(icons: [isize; 2]) {
        for i in icons.into_iter().filter(|i| *i != 0) {
            // SAFETY: an icon this module loaded, no longer any window's.
            unsafe {
                let _ = DestroyIcon(HICON(i as *mut c_void));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn values_as_python_makes_them() {
        let exe = Path::new(r"C:\x\native\target\release\dfv_app.exe");
        let icon = Path::new(r"C:\x\icon.ico");
        assert_eq!(
            values(exe, Some(icon)),
            [
                r#""C:\x\native\target\release\dfv_app.exe""#.to_string(),
                r"C:\x\icon.ico,0".to_string(),
                "Deep Field Viewer".to_string(),
                "DeepFieldViewer.Viewer".to_string()
            ]
        );
        assert_eq!(values(exe, None)[1], r"C:\x\native\target\release\dfv_app.exe,0");
    }

    #[test]
    fn the_icon_is_found_beside_the_exe_or_at_the_root() {
        let scratch = std::env::temp_dir().join(format!("dfv-taskbar-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let release = scratch.join("native").join("target").join("release");
        std::fs::create_dir_all(&release).unwrap();
        let exe = release.join("dfv_app.exe");
        let none = icon_file(&exe);
        std::fs::write(scratch.join("icon.ico"), b"x").unwrap();
        // (What lies three folders above a program that was installed is none of its business.)
        assert_eq!(icon_file(&exe.with_file_name("Deep Field Viewer.exe")), None);
        let root = icon_file(&exe);
        std::fs::write(release.join("icon.ico"), b"x").unwrap();
        let here = icon_file(&exe);
        let _ = std::fs::remove_dir_all(&scratch);
        assert_eq!(none, None);
        assert_eq!(root, Some(scratch.join("icon.ico")));
        assert_eq!(here, Some(release.join("icon.ico")));
    }
}
