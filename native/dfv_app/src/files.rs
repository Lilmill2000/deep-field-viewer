//! Files the command line writes: the `.part` file and its replace
//! (PHASE2_DESIGN §4.6, the rules `decode --raw` follows too), removing a
//! file, and which file a name leads to.
//!
//! The export's own `target.rs` (P2-5) ports the whole of `_check_target`;
//! this is the part `decode --raw` needs.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dfv_engine::messages::NO_MEMORY_SAVE;
use dfv_engine::paths::long_path;
use dfv_engine::Error;

/// errno 13 (EACCES), what Python's PermissionError is.
const EACCES: i32 = 13;

/// Which file or folder it is, whatever name leads to it: its disk, and its
/// number there.
pub type FileId = (u64, u128);

#[cfg(windows)]
mod sys {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use dfv_engine::first_look::crt_errno;
    use dfv_engine::paths::long_path;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        DeleteFileW, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, MoveFileExW, BY_HANDLE_FILE_INFORMATION,
        FILE_ID_INFO, MOVEFILE_REPLACE_EXISTING,
    };

    use super::FileId;

    /// Lets a folder be opened for its file id.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn file_id(path: &Path) -> io::Result<Option<FileId>> {
        let fh = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(7)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(long_path(path))?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: an open handle and a structure to write into.
        unsafe { GetFileInformationByHandle(HANDLE(fh.as_raw_handle()), &mut info) }.map_err(|_| io::Error::last_os_error())?;
        Ok(match (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64 {
            // No number, or (ReFS) one that is too long for this.
            0 | u64::MAX => {
                let mut info = FILE_ID_INFO::default();
                let size = size_of::<FILE_ID_INFO>() as u32;
                // SAFETY: as above.
                unsafe { GetFileInformationByHandleEx(HANDLE(fh.as_raw_handle()), FileIdInfo, (&raw mut info).cast(), size) }.map_err(|_| io::Error::last_os_error())?;
                Some((info.VolumeSerialNumber, u128::from_le_bytes(info.FileId.Identifier))).filter(|id| id.1 != 0)
            }
            index => Some((info.dwVolumeSerialNumber.into(), index.into())),
        })
    }

    /// The name itself where `path` may be the short one that Windows gives a
    /// file besides its own ("HOLIDA~1.JPG").
    pub fn own_name(path: &Path) -> Option<std::ffi::OsString> {
        if !path.file_name()?.as_encoded_bytes().contains(&b'~') || std::fs::symlink_metadata(long_path(path)).ok()?.is_symlink() {
            return None;
        }
        std::fs::canonicalize(long_path(path)).ok()?.file_name().map(Into::into)
    }

    /// Python's errno for an io::Error from Windows (the UCRT's `_dosmaperr`).
    pub fn errno(code: i32) -> i32 {
        crt_errno(code as u32)
    }

    /// `DeleteFileW`.
    pub fn delete(path: &Path) -> io::Result<()> {
        let name = wide(path);
        // SAFETY: a NUL-terminated wide string.
        unsafe { DeleteFileW(PCWSTR(name.as_ptr())) }.map_err(|_| io::Error::last_os_error())
    }

    /// `os.replace`: `MoveFileExW(part, out, MOVEFILE_REPLACE_EXISTING)`.
    pub fn move_replace(part: &Path, out: &Path) -> io::Result<()> {
        let (from, to) = (wide(part), wide(out));
        // SAFETY: NUL-terminated wide strings.
        unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVEFILE_REPLACE_EXISTING) }
            .map_err(|_| io::Error::last_os_error())
    }
}

#[cfg(unix)]
mod sys {
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use super::FileId;

    pub fn file_id(path: &Path) -> io::Result<Option<FileId>> {
        std::fs::metadata(path).map(|m| Some((m.dev(), m.ino().into())))
    }

    pub fn own_name(_path: &Path) -> Option<std::ffi::OsString> {
        None
    }

    pub fn errno(code: i32) -> i32 {
        code
    }

    pub fn delete(path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    pub fn move_replace(part: &Path, out: &Path) -> io::Result<()> {
        std::fs::rename(part, out)
    }
}

pub use sys::own_name;

/// `sys::file_id`; in tests one look can find no memory (`tests::no_memory_at`).
fn look(path: &Path) -> io::Result<Option<FileId>> {
    #[cfg(test)]
    if tests::is_refused() {
        return Err(io::Error::from_raw_os_error(if cfg!(windows) { 1455 } else { 12 }));
    }
    sys::file_id(path)
}

/// None: it isn't there, its disk numbers no files, or it can't be looked at.
pub fn file_id(path: &Path) -> Option<FileId> {
    look(path).ok().flatten()
}

/// `file_id` for whoever goes on to replace the file. Err: there is no memory to look, and the file
/// may be one that must stay.
pub fn sure_id(path: &Path) -> Result<Option<FileId>, Error> {
    match look(path) {
        Err(e) if dfv_engine::sys::no_memory(&e) => Err(Error::memory(NO_MEMORY_SAVE)),
        id => Ok(id.ok().flatten()),
    }
}

/// `path` with `.part` added to its name (`out + ".part"`).
pub fn part_name(path: &Path) -> PathBuf {
    let mut s: OsString = path.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// `os.path.samefile`: both exist and are the same file (st_dev, st_ino).
/// False when either can't be looked at.
pub fn samefile(a: &Path, b: &Path) -> bool {
    match (file_id(a), file_id(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// `samefile` for whoever goes on to replace or remove one of them. Err: as of `sure_id`.
pub fn sure_same(a: &Path, b: &Path) -> Result<bool, Error> {
    Ok(match sure_id(a)? {
        Some(a) => sure_id(b)? == Some(a),
        None => false,
    })
}

/// Python's errno for an io::Error.
pub fn errno_of(e: &io::Error) -> Option<i32> {
    e.raw_os_error().map(sys::errno)
}

/// An engine error for a failed write, as Python would raise it
/// (`OSError(errno, strerror)`), for `plain_words(e, Save)`.
pub fn save_error(e: &io::Error) -> Error {
    if dfv_engine::sys::no_memory(e) {
        return Error::from_errno(12);
    }
    match errno_of(e) {
        Some(errno) => Error::from_errno(errno),
        None => Error::new(dfv_engine::ErrorKind::Os, e.to_string()),
    }
}

/// `imaging._remove`: up to 20 tries to delete it; not there is success;
/// any other failure waits 100 ms and tries again.
pub fn remove(path: &Path) -> io::Result<()> {
    let name = long_path(path);
    let mut last = Ok(());
    for attempt in 0..20 {
        match sys::delete(&name) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last = Err(e);
                if attempt < 19 {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
    last
}

/// `imaging._replace`: up to 5 tries of `os.replace`; after a
/// PermissionError (errno 13) wait 50 ms * (attempt + 1) and try again, any
/// other error stops at once. On failure the part is removed.
pub fn replace(part: &Path, out: &Path) -> io::Result<()> {
    let (from, to) = (long_path(part), long_path(out));
    let mut last = io::Error::other("not tried");
    for attempt in 0..5 {
        match sys::move_replace(&from, &to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = e;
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
pub mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// How many looks from now on is the one that finds no memory; 0: none.
        static REFUSED: Cell<usize> = const { Cell::new(0) };
    }

    /// On this thread the `n`th look from now on, from 1, finds no memory.
    pub fn no_memory_at(n: usize) {
        REFUSED.set(n);
    }

    /// Whether that look has been, and none is to come. (Then none is any more.)
    pub fn was_refused() -> bool {
        REFUSED.replace(0) == 0
    }

    pub fn is_refused() -> bool {
        let n = REFUSED.get();
        REFUSED.set(n.saturating_sub(1));
        n == 1
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dfv-app-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn part_name_adds_to_the_name() {
        assert_eq!(part_name(Path::new("x/a.raw")), PathBuf::from("x/a.raw.part"));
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
        #[cfg(windows)]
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
