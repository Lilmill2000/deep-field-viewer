//! The user's own Pictures folder, asked for only when it is needed.

use std::path::PathBuf;

/// Where the user keeps pictures, whether it is there or not (it may be on another
/// drive, or have another name).
#[cfg(windows)]
pub fn pictures() -> Option<PathBuf> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;

    use crate::viewer::lazy::{OLE32, SHELL32};
    type Known = unsafe extern "system" fn(*const (u32, u16, u16, [u8; 8]), u32, *mut c_void, *mut *mut u16) -> i32;
    type Free = unsafe extern "system" fn(*const c_void);
    /// `FOLDERID_Pictures`.
    const PICTURES: (u32, u16, u16, [u8; 8]) = (0x33E2_8130, 0x4E1E, 0x4676, [0x83, 0x5A, 0x98, 0x39, 0x5C, 0x3B, 0xC3, 0xBB]);
    /// `KF_FLAG_DONT_VERIFY`: its name will do.
    const NAME_ONLY: u32 = 0x4000;
    let (known, free) = (SHELL32.proc(b"SHGetKnownFolderPath\0")?, OLE32.proc(b"CoTaskMemFree\0")?);
    let mut name: *mut u16 = std::ptr::null_mut();
    // SAFETY: the documented signatures of the two functions; a text that ends with 0
    // when it succeeds, read before it is given back.
    let path = unsafe {
        let (known, free): (Known, Free) = (std::mem::transmute(known), std::mem::transmute(free));
        let ok = known(&PICTURES, NAME_ONLY, std::ptr::null_mut(), &mut name) >= 0 && !name.is_null();
        let path = ok.then(|| {
            let long = (0..).take_while(|&i| *name.add(i) != 0).count();
            PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(name, long)))
        });
        free(name.cast());
        path
    };
    path.filter(|p| p.is_absolute())
}

#[cfg(target_os = "macos")]
pub fn pictures() -> Option<PathBuf> {
    Some(std::env::home_dir().filter(|h| h.is_absolute())?.join("Pictures"))
}

/// (`xdg-user-dirs` writes its name into a file of settings.)
#[cfg(all(unix, not(target_os = "macos")))]
pub fn pictures() -> Option<PathBuf> {
    let home = std::env::home_dir().filter(|h| h.is_absolute())?;
    let settings = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let said = std::fs::read_to_string(settings.unwrap_or_else(|| home.join(".config")).join("user-dirs.dirs"));
    Some(said.ok().and_then(|said| named(&said, &home)).unwrap_or_else(|| home.join("Pictures")))
}

/// `XDG_PICTURES_DIR="$HOME/Bilder"`, or a whole path. (The home folder itself: there is none.)
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn named(said: &str, home: &std::path::Path) -> Option<PathBuf> {
    let name = said.lines().find_map(|l| l.trim().strip_prefix("XDG_PICTURES_DIR=\"")?.strip_suffix('"'))?;
    let path = match name.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(name),
    };
    Some(path).filter(|p| p.has_root() && p != home)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_has_a_name() {
        let home = std::path::Path::new("/home/a");
        let named = |line: &str| named(&format!("# x\nXDG_MUSIC_DIR=\"$HOME/M\"\n{line}\n"), home);
        assert_eq!(named("XDG_PICTURES_DIR=\"$HOME/My Bilder\""), Some("/home/a/My Bilder".into()));
        assert_eq!(named("XDG_PICTURES_DIR=\"/data/p\""), Some("/data/p".into()));
        assert_eq!(named("XDG_PICTURES_DIR=\"$HOME/\""), None);
        assert_eq!(named(""), None);
        #[cfg(windows)]
        assert!(pictures().is_some_and(|p| p.is_absolute() && p.file_name().is_some()));
    }
}
