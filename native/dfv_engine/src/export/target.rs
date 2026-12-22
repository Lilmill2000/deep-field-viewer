//! The file a save goes to, and its `.part` (PHASE2_DESIGN §4.6): ports of
//! `imaging._check_target` (imaging.py:2393-2425), `_replace` (2431-2449)
//! and `_remove` (2256-2267).
//!
//! The encoders write `out + ".part"` only; `replace` then puts it in place
//! of `out` with `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`, which is what
//! Python's `os.replace` calls (std's `rename` first tries POSIX-semantics
//! renames, which can replace a file another program holds open). On Linux
//! and macOS a file that is open can be replaced: whoever holds it keeps the
//! old one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::Error;
use crate::paths::{abspath, basename, dirname, long_path, short_path};

/// `imaging._IN_USE`.
pub fn in_use(name: &str) -> String {
    format!("{name} can't be replaced: it is open in another program. Close it there, or save under another name.")
}

/// The read-only refusal of `_check_target` and `_replace`.
pub fn read_only(name: &str) -> String {
    format!(
        "{name} is marked read-only, so it can't be replaced. Save under another name, or clear Read-only in the \
         file's Properties first."
    )
}

/// `out + ".part"`.
pub fn part_path(out: &Path) -> PathBuf {
    let mut s: OsString = out.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `os.path.exists` (os.stat succeeds).
fn exists(p: &Path) -> bool {
    std::fs::metadata(p).is_ok()
}

/// `os.path.isdir`.
fn is_dir(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

/// `imaging._check_target(out, reading)`: Err (a ValueError) before any
/// work is done when the finished file could not be put where it was asked
/// for. `reading`: the file the pixels are being streamed from, if any.
pub fn check_target(out: &Path, reading: Option<&Path>) -> Result<(), Error> {
    let name = text(&basename(out));
    let folder = text(&short_path(&dirname(&abspath(out)))); // (as shown)
    let out = long_path(out); // (as Windows is asked)
    if is_dir(&out) {
        return Err(Error::value(format!("{name} is a folder, not a file. Save under another name.")));
    }
    if !is_dir(&dirname(&out)) {
        return Err(Error::value(format!("The folder {folder} doesn't exist. Pick another place to save.")));
    }
    if exists(&out) {
        if let Some(reading) = reading.filter(|r| !r.as_os_str().is_empty()) {
            if sys::samefile(&out, &long_path(reading)) {
                return Err(Error::value(format!(
                    "{name} is the picture being saved: it is too big for memory, so it is read from that file \
                     while the new one is written. Save under another name."
                )));
            }
        }
        if !sys::writable(&out) {
            return Err(Error::value(read_only(&name)));
        }
        // Windows won't rename a file some program holds open, not even to
        // its own name; and what can't be renamed can't be replaced either.
        if sys::rename_to_itself(&out).is_err() {
            return Err(Error::value(in_use(&name)));
        }
    }
    if let Err(strerror) = sys::probe_part(&part_path(&out)) {
        return Err(Error::value(format!("Can't save into the folder {folder} ({strerror}). Pick another place to save.")));
    }
    Ok(())
}

/// `imaging._replace(part, out)`: put the finished file in place of the old
/// one. Up to 5 tries; after a PermissionError (errno 13) wait 50 ms *
/// (attempt + 1) and try again, any other error stops at once. If Windows
/// won't have it, the part is removed and the reason given.
pub fn replace(part: &Path, out: &Path) -> Result<(), Error> {
    let name = text(&basename(out));
    let (part, out) = (long_path(part), long_path(out));
    let mut why = 0;
    for attempt in 0..5u64 {
        match sys::move_replace(&part, &out) {
            Ok(()) => return Ok(()),
            Err(e) => why = e,
        }
        if why != 13 {
            break;
        }
        std::thread::sleep(Duration::from_millis(50 * (attempt + 1)));
    }
    remove(&part);
    if exists(&out) && !sys::writable(&out) {
        return Err(Error::value(read_only(&name)));
    }
    Err(Error::value(sys::cant_replace(&name, why)))
}

/// `imaging._remove(path)`: delete a half-written file, retrying briefly
/// (20 tries, 100 ms apart) while it is still open. Not there is done.
pub fn remove(path: &Path) {
    let path = long_path(path);
    for _ in 0..20 {
        match sys::delete(&path) {
            Ok(()) | Err(2) => return,
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::fs::OpenOptions;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, DeleteFileW, GetFileAttributesW, GetFileInformationByHandle, MoveFileExW,
        BY_HANDLE_FILE_INFORMATION, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_SHARE_READ,
        FILE_SHARE_WRITE, INVALID_FILE_ATTRIBUTES, MOVEFILE_REPLACE_EXISTING, MOVE_FILE_FLAGS,
    };

    use crate::first_look::crt_errno;
    use crate::messages::crt_strerror;

    /// Lets a folder be opened for its file id.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// The errno Python gives the last Windows error (`_dosmaperr`; CPython's
    /// `winerror_to_errno` agrees on every error these calls give).
    fn last_errno() -> i32 {
        io::Error::last_os_error().raw_os_error().map_or(22, |w| crt_errno(w as u32))
    }

    /// `os.access(path, os.W_OK)` on Windows: the file's attributes can be
    /// read and, for a file, Read-only is not set.
    pub fn writable(path: &Path) -> bool {
        let name = wide(path);
        // SAFETY: a NUL-terminated wide string.
        let attr = unsafe { GetFileAttributesW(PCWSTR(name.as_ptr())) };
        if attr == INVALID_FILE_ATTRIBUTES {
            return false;
        }
        const DIRECTORY: u32 = 0x10;
        attr & DIRECTORY != 0 || attr & FILE_ATTRIBUTE_READONLY.0 == 0
    }

    /// `os.rename(path, path)`: `MoveFileExW(path, path, 0)`.
    pub fn rename_to_itself(path: &Path) -> Result<(), i32> {
        let name = wide(path);
        // SAFETY: NUL-terminated wide strings.
        unsafe { MoveFileExW(PCWSTR(name.as_ptr()), PCWSTR(name.as_ptr()), MOVE_FILE_FLAGS(0)) }
            .map_err(|_| last_errno())
    }

    /// `os.replace(part, out)`: `MoveFileExW(part, out, MOVEFILE_REPLACE_EXISTING)`;
    /// the errno on failure.
    pub fn move_replace(part: &Path, out: &Path) -> Result<(), i32> {
        let (from, to) = (wide(part), wide(out));
        // SAFETY: NUL-terminated wide strings.
        unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_REPLACE_EXISTING) }
            .map_err(|_| last_errno())
    }

    /// Why `move_replace` failed: some program holds the file.
    pub fn cant_replace(name: &str, _errno: i32) -> String {
        super::in_use(name)
    }

    /// `os.remove(path)`: DeleteFileW; the errno on failure (2: not there).
    pub fn delete(path: &Path) -> Result<(), i32> {
        let name = wide(path);
        // SAFETY: a NUL-terminated wide string.
        unsafe { DeleteFileW(PCWSTR(name.as_ptr())) }.map_err(|_| last_errno())
    }

    /// `with open(part, "wb"): pass` then `os.remove(part)`: Err with
    /// Python's `exc.strerror` when either fails. `open` goes through the
    /// CRT (`_wopen`: CREATE_ALWAYS, sharing read and write), so its words
    /// are the CRT's `strerror`; `os.remove`'s are Windows' own message,
    /// trailing full stop and spaces taken off as CPython does.
    pub fn probe_part(part: &Path) -> Result<(), String> {
        let name = wide(part);
        // CreateFileW itself, CREATE_ALWAYS as `_wopen` asks: std's
        // OpenOptions opens with OPEN_ALWAYS and truncates afterwards, which
        // writes over a hidden or system `.part` that `_wopen` (and so
        // Python) is refused (ERROR_ACCESS_DENIED: "Permission denied").
        // SAFETY: a NUL-terminated wide string; the handle is closed below.
        let created = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match created {
            Err(e) => {
                // The Windows error inside the HRESULT (0x8007xxxx).
                let code = e.code().0 as u32;
                let win = if code >> 16 == 0x8007 { code & 0xFFFF } else { 87 };
                let e = io::Error::from_raw_os_error(win as i32);
                let errno = crt_errno(win);
                return Err(crt_strerror(errno).map_or_else(|| e.to_string(), str::to_string));
            }
            // SAFETY: the handle CreateFileW just gave.
            Ok(handle) => unsafe {
                let _ = CloseHandle(handle);
            },
        }
        // SAFETY: a NUL-terminated wide string.
        if unsafe { DeleteFileW(PCWSTR(name.as_ptr())) }.is_err() {
            let e = io::Error::last_os_error();
            let full = e.to_string();
            let words = full.rsplit_once(" (os error").map_or(full.as_str(), |(w, _)| w);
            return Err(words.trim_end_matches(|c: char| c <= ' ' || c == '.').to_string());
        }
        Ok(())
    }

    /// (volume serial, file index) of an existing file or folder.
    fn file_id(path: &Path) -> Option<(u32, u64)> {
        let fh = OpenOptions::new().access_mode(0).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: an open handle and a structure to write into.
        unsafe { GetFileInformationByHandle(HANDLE(fh.as_raw_handle()), &mut info) }.ok()?;
        Some((info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64))
    }

    /// `os.path.samefile`: both are the same file (st_dev, st_ino). False
    /// when either can't be looked at (Python raises; the caller has just
    /// seen `out` exists, and `reading` is the file being read).
    pub fn samefile(a: &Path, b: &Path) -> bool {
        matches!((file_id(a), file_id(b)), (Some(x), Some(y)) if x == y)
    }
}

#[cfg(not(windows))]
mod sys {
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use crate::sys::words;

    /// `os.access(path, os.W_OK)`. (A file that is not ours to write could
    /// still be replaced in a folder that is; it is not.)
    pub fn writable(path: &Path) -> bool {
        // SAFETY: a name with its NUL.
        std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) } == 0)
    }
    /// (A file that is open can be renamed and replaced.)
    pub fn rename_to_itself(_path: &Path) -> Result<(), i32> {
        Ok(())
    }
    /// `os.replace(part, out)`; the new file may be read by those who could
    /// read the old one, no others.
    pub fn move_replace(part: &Path, out: &Path) -> Result<(), i32> {
        if let Ok(old) = std::fs::metadata(out) {
            let _ = std::fs::set_permissions(part, old.permissions());
        }
        std::fs::rename(part, out).map_err(|e| e.raw_os_error().unwrap_or(22))
    }
    pub fn cant_replace(name: &str, errno: i32) -> String {
        format!("{name} can't be replaced ({}). Save under another name.", words(&io::Error::from_raw_os_error(errno)))
    }
    pub fn delete(path: &Path) -> Result<(), i32> {
        std::fs::remove_file(path).map_err(|e| e.raw_os_error().unwrap_or(22))
    }
    pub fn probe_part(part: &Path) -> Result<(), String> {
        std::fs::File::create(part).map_err(|e| words(&e))?;
        std::fs::remove_file(part).map_err(|e| words(&e))
    }
    pub fn samefile(a: &Path, b: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        matches!((std::fs::metadata(a), std::fs::metadata(b)), (Ok(x), Ok(y)) if x.dev() == y.dev() && x.ino() == y.ino())
    }
}

#[cfg(all(test, not(windows)))]
mod unix_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_save_on_unix() {
        let dir = std::env::temp_dir().join(format!("dfv_target_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let out = dir.join("a.jpg");
        let part = part_path(&out);
        let mode = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        check_target(&out, None).unwrap();
        assert!(!out.exists() && !part.exists(), "the check leaves nothing");
        // Over an open file: whoever holds it keeps the old one, and the new
        // one is as private as the old was.
        fs::write(&out, b"old").unwrap();
        mode(&out, 0o600);
        let mut held = fs::File::open(&out).unwrap();
        check_target(&out, None).unwrap();
        fs::write(&part, b"new").unwrap();
        replace(&part, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"new");
        assert_eq!(fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
        let mut old = String::new();
        std::io::Read::read_to_string(&mut held, &mut old).unwrap();
        assert_eq!(old, "old");
        assert!(!part.exists());
        // The file being read, also under another name for it.
        fs::hard_link(&out, dir.join("b.jpg")).unwrap();
        let e = check_target(&out, Some(&dir.join("b.jpg"))).unwrap_err();
        assert!(e.reason.contains("is the picture being saved"), "{e}");
        // A folder in the place of the file.
        fs::write(&part, b"new").unwrap();
        let e = replace(&part, &dir).unwrap_err();
        assert!(e.reason.contains("can't be replaced (") && !e.reason.contains("os error"), "{e}");
        assert!(!part.exists(), "the part goes when it can't be put in place");
        // Read-only files and folders (root may write to them all the same).
        mode(&out, 0o444);
        if fs::OpenOptions::new().write(true).open(&out).is_err() {
            assert_eq!(check_target(&out, None).unwrap_err().reason, read_only("a.jpg"));
            mode(&dir, 0o555);
            let e = check_target(&dir.join("c.jpg"), None).unwrap_err();
            assert!(e.reason.ends_with("(Permission denied). Pick another place to save."), "{e}");
            mode(&dir, 0o755);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
