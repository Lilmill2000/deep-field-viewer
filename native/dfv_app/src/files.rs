//! Files the command line writes: the `.part` file and its replace
//! (PHASE2_DESIGN §4.6, the rules `decode --raw` follows too), `samefile`,
//! and removing a file.
//!
//! The export's own `target.rs` (P2-5) ports the whole of `_check_target`;
//! this is the part `decode --raw` needs.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dfv_engine::first_look::crt_errno;
use dfv_engine::paths::long_path;
use dfv_engine::Error;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    DeleteFileW, GetFileInformationByHandle, MoveFileExW, BY_HANDLE_FILE_INFORMATION, MOVEFILE_REPLACE_EXISTING,
};

/// ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND.
const NOT_FOUND: [i32; 2] = [2, 3];
/// errno 13 (EACCES), what Python's PermissionError is.
const EACCES: i32 = 13;
/// Lets a folder be opened for its file id.
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

/// `path` with `.part` added to its name (`out + ".part"`).
pub fn part_name(path: &Path) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// (volume serial, file index) of an existing file or folder.
fn file_id(path: &Path) -> Option<(u32, u64)> {
    let fh = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(long_path(path))
        .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: an open handle and a structure to write into.
    unsafe { GetFileInformationByHandle(HANDLE(fh.as_raw_handle()), &mut info) }.ok()?;
    Some((info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64))
}

/// `os.path.samefile`: both exist and are the same file (st_dev, st_ino).
/// False when either can't be looked at.
pub fn samefile(a: &Path, b: &Path) -> bool {
    match (file_id(a), file_id(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Python's errno for an io::Error from Windows (the UCRT's `_dosmaperr`).
pub fn errno_of(e: &io::Error) -> Option<i32> {
    e.raw_os_error().map(|w| crt_errno(w as u32))
}

/// An engine error for a failed write, as Python would raise it
/// (`OSError(errno, strerror)`), for `plain_words(e, Save)`.
pub fn save_error(e: &io::Error) -> Error {
    match errno_of(e) {
        Some(errno) => Error::from_errno(errno),
        None => Error::new(dfv_engine::ErrorKind::Os, e.to_string()),
    }
}

/// `imaging._remove`: up to 20 tries of DeleteFileW; not there is success;
/// any other failure waits 100 ms and tries again.
pub fn remove(path: &Path) -> io::Result<()> {
    let name = wide(&long_path(path));
    let mut last = Ok(());
    for attempt in 0..20 {
        // SAFETY: a NUL-terminated wide string.
        match unsafe { DeleteFileW(PCWSTR(name.as_ptr())) } {
            Ok(()) => return Ok(()),
            Err(_) => {
                let e = io::Error::last_os_error();
                if e.raw_os_error().is_some_and(|w| NOT_FOUND.contains(&w)) {
                    return Ok(());
                }
                last = Err(e);
                if attempt < 19 {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    last
}

/// `imaging._replace`: up to 5 tries of `MoveFileExW(part, out,
/// MOVEFILE_REPLACE_EXISTING)` (`os.replace`); after a PermissionError
/// (errno 13) wait 50 ms * (attempt + 1) and try again, any other error
/// stops at once. On failure the part is removed.
pub fn replace(part: &Path, out: &Path) -> io::Result<()> {
    let from = wide(&long_path(part));
    let to = wide(&long_path(out));
    let mut last = io::Error::other("not tried");
    for attempt in 0..5 {
        // SAFETY: NUL-terminated wide strings.
        match unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_REPLACE_EXISTING) } {
            Ok(()) => return Ok(()),
            Err(_) => {
                last = io::Error::last_os_error();
                if errno_of(&last) != Some(EACCES) {
                    break;
                }
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(50 * (attempt + 1)));
                }
            }
        }
    }
    let _ = remove(part);
    Err(last)
}

/// Write `out` whole or not at all: `write` fills `out.part` (created anew,
/// so a stale one is overwritten), which then replaces `out`. On any error
/// the part is removed and `out` is as it was.
pub fn write_via_part(out: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let part = part_name(out);
    let result = (|| {
        let mut fh = File::create(long_path(&part))?;
        write(&mut fh)?;
        fh.flush()?;
        Ok(())
    })();
    // The handle is closed here, before the part is moved or removed.
    if let Err(e) = result {
        let _ = remove(&part);
        return Err(e);
    }
    replace(&part, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dfv-app-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn part_name_adds_to_the_name() {
        assert_eq!(part_name(Path::new(r"C:\x\a.raw")), PathBuf::from(r"C:\x\a.raw.part"));
        assert_eq!(part_name(Path::new("a")), PathBuf::from("a.part"));
    }

    #[test]
    fn samefile_like_python() {
        let dir = scratch("same");
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        std::fs::write(&a, b"1").unwrap();
        std::fs::write(&b, b"1").unwrap();
        assert!(samefile(&a, &a));
        assert!(samefile(&a, &dir.join(".").join("a.bin")));
        assert!(samefile(&a, &dir.join("A.BIN")));
        assert!(!samefile(&a, &b));
        assert!(!samefile(&a, &dir.join("missing")));
        assert!(samefile(&dir, &dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_via_part_replaces_and_leaves_no_part() {
        let dir = scratch("part");
        let out = dir.join("o.raw");
        std::fs::write(&out, b"old").unwrap();
        std::fs::write(part_name(&out), b"stale").unwrap();
        write_via_part(&out, |f| f.write_all(b"new")).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"new");
        assert!(!part_name(&out).exists());
        // A failing writer leaves the old file and no part.
        let e = write_via_part(&out, |f| {
            f.write_all(b"half")?;
            Err(io::Error::other("stop"))
        });
        assert!(e.is_err());
        assert_eq!(std::fs::read(&out).unwrap(), b"new");
        assert!(!part_name(&out).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_into_a_missing_folder_fails_cleanly() {
        let dir = scratch("nofolder");
        let out = dir.join("no").join("o.raw");
        let e = write_via_part(&out, |f| f.write_all(b"x")).unwrap_err();
        assert_eq!(errno_of(&e), Some(2));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn remove_missing_is_fine() {
        let dir = scratch("remove");
        assert!(remove(&dir.join("nothing")).is_ok());
        let f = dir.join("f");
        std::fs::write(&f, b"1").unwrap();
        remove(&f).unwrap();
        assert!(!f.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
