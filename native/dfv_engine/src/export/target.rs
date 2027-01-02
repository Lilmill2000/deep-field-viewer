//! The file a save goes to, and its `.part` (PHASE2_DESIGN §4.6): ports of
//! `imaging._check_target` (imaging.py:2393-2425), `_replace` (2431-2449)
//! and `_remove` (2256-2267).
//!
//! The encoders write a file of another name only (`part_path`); `replace`
//! then puts it in place of `out` with `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`,
//! which is what Python's `os.replace` calls (std's `rename` first tries
//! POSIX-semantics renames, which can replace a file another program holds
//! open). On Linux and macOS a file that is open can be replaced: whoever
//! holds it keeps the old one. `put_new` puts it in place only where there is
//! nothing yet.

use std::ffi::OsStr;
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use crate::error::Error;
use crate::messages::NO_MEMORY_SAVE;
use crate::paths::{abspath, basename, dirname, long_path, short_path};

/// The errno of a call that found no memory, on every system.
const ENOMEM: i32 = 12;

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

/// A name in `out`'s folder to write it under until it is finished:
/// "dfv-1f2e3d4c5b6a7988-1.part", another one each time, that no other program
/// and no other run of this one uses. (Python's is `out + ".part"`: two saves
/// of one name wrote into one file, a person's own file of that name was
/// lost, and a long name got too long.)
pub fn part_path(out: &Path) -> PathBuf {
    static RUN: OnceLock<u64> = OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let run = RUN.get_or_init(|| RandomState::new().hash_one(std::process::id()));
    dirname(out).join(format!("dfv-{run:016x}-{}.part", LAST.fetch_add(1, Ordering::Relaxed) + 1))
}

/// Whether a file's name is one of `part_path`'s.
pub fn is_part(name: &OsStr) -> bool {
    let middle = name.to_str().and_then(|name| name.strip_prefix("dfv-")?.strip_suffix(".part"));
    middle.and_then(|m| m.split_once('-')).is_some_and(|(run, n)| {
        run.len() == 16 && run.bytes().all(|b| b.is_ascii_hexdigit()) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
    })
}

fn text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `os.path.exists` (os.stat succeeds).
fn exists(p: &Path) -> bool {
    std::fs::metadata(p).is_ok()
}

/// What is at `p`, if anything. Err: the system can't look for want of memory. (That is no
/// "it isn't there": a save was told that its folder doesn't exist. P6-N3i.)
fn look(p: &Path) -> Result<Option<std::fs::Metadata>, Error> {
    match std::fs::metadata(p) {
        Ok(m) => Ok(Some(m)),
        Err(e) if crate::sys::no_memory(&e) => Err(Error::memory(NO_MEMORY_SAVE)),
        Err(_) => Ok(None),
    }
}

/// `imaging._check_target(out, reading)`: Err (a ValueError) before any
/// work is done when the finished file could not be put where it was asked
/// for. `reading`: the file the pixels are being streamed from, if any.
pub fn check_target(out: &Path, reading: Option<&Path>) -> Result<(), Error> {
    check_target_in(out, reading, false)
}

/// `check_target`; when its folder was `tried` just before, without making a
/// file in it. (Windows makes and removes the files of a folder one at a time:
/// with 200 small pictures on 28 threads that trial was a third of all they
/// waited for it, 2026-12-21.)
pub fn check_target_in(out: &Path, reading: Option<&Path>, tried: bool) -> Result<(), Error> {
    check_there(out, reading)?;
    check_folder(out, tried)
}

/// `check_target`'s first half: whether what there is of the name `out` can be
/// replaced. (Nothing is there: it can.)
pub fn check_there(out: &Path, reading: Option<&Path>) -> Result<(), Error> {
    let name = text(&basename(out));
    let out = long_path(out); // (as Windows is asked)
    let there = look(&out)?;
    if there.as_ref().is_some_and(|m| m.is_dir()) {
        return Err(Error::value(format!("{name} is a folder, not a file. Save under another name.")));
    }
    if there.is_some() {
        if let Some(reading) = reading.filter(|r| !r.as_os_str().is_empty()) {
            if one_file(&out, &long_path(reading))? {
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
        if let Err(why) = sys::rename_to_itself(&out) {
            return Err(if why == ENOMEM { Error::memory(NO_MEMORY_SAVE) } else { Error::value(in_use(&name)) });
        }
    }
    Ok(())
}

/// Whether both names are there and are of one file (`os.path.samefile`). Err: the system can't
/// look for want of memory. (That is no "no": whether a save would throw away the other
/// pages of its own file is asked so. P6-N3i.)
pub fn same_file(a: &Path, b: &Path) -> Result<bool, Error> {
    one_file(&long_path(a), &long_path(b))
}

fn one_file(a: &Path, b: &Path) -> Result<bool, Error> {
    let id = |p: &Path| match sys::file_id(p) {
        Ok(id) => Ok(Some(id)),
        Err(e) if crate::sys::no_memory(&e) => Err(Error::memory(NO_MEMORY_SAVE)),
        Err(_) => Ok(None),
    };
    Ok(match id(a)? {
        Some(a) => id(b)? == Some(a),
        None => false,
    })
}

/// `check_target`'s second half: whether a file `out` can be made in its folder.
pub fn check_folder(out: &Path, tried: bool) -> Result<(), Error> {
    let asked = long_path(out);
    if !look(&dirname(&asked))?.is_some_and(|m| m.is_dir()) {
        return Err(Error::value(format!("The folder {} doesn't exist. Pick another place to save.", folder_of(out))));
    }
    // (The trial is with another name: one that can't be is told of here.)
    match std::fs::symlink_metadata(&asked) {
        Err(e) if e.kind() == std::io::ErrorKind::InvalidFilename => return Err(cant_save_into(out, &sys::strerror(&e))),
        _ => {}
    }
    if tried {
        return Ok(());
    }
    sys::probe_part(&part_path(&asked)).map_err(|why| cant_save_into(out, &why))
}

/// Make `folder` if it isn't there. Err: why it can't be, for people.
pub fn make_folder(folder: &Path) -> Result<(), String> {
    let folder = long_path(folder);
    // One that was removed just before may still be going, while a virus
    // scanner looks at it: until then Windows denies a new one.
    let mut why = String::new();
    for wait in [0, 20, 40, 80, 160, 320] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        match std::fs::create_dir_all(&folder) {
            Ok(()) => return Ok(()),
            Err(_) if exists(&folder) => return Err("a file of that name is there".into()),
            Err(e) => {
                why = sys::strerror(&e);
                if e.kind() != std::io::ErrorKind::PermissionDenied {
                    break;
                }
            }
        }
    }
    Err(why)
}

/// Whether a file can be made in `folder`, which is there. Err: why not.
pub fn try_folder(folder: &Path) -> Result<(), String> {
    sys::probe_part(&part_path(&long_path(folder).join("a")))
}

/// The folder of `out`, as it is shown.
fn folder_of(out: &Path) -> String {
    text(&short_path(&dirname(&abspath(out))))
}

/// (Without memory another place is no better.)
fn cant_save_into(out: &Path, why: &str) -> Error {
    if why == NO_MEMORY_SAVE {
        return Error::memory(why);
    }
    Error::value(format!("Can't save into the folder {} ({why}). Pick another place to save.", folder_of(out)))
}

/// Put the finished file in its place if nothing is there yet: whether it is
/// in place now. (Looking first whether something is there wouldn't do:
/// another program may save its own file of that name in between.) Tried
/// again as `replace` does; if the system won't have it, the part is removed
/// and the reason given.
pub fn put_new(part: &Path, out: &Path) -> Result<bool, Error> {
    let (from, to) = (long_path(part), long_path(out));
    let mut attempt = 0;
    loop {
        match sys::move_new(&from, &to) {
            Ok(put) => return Ok(put),
            Err((13, _)) if attempt < 4 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(50 * attempt));
            }
            Err((_, why)) => {
                remove(part);
                return Err(cant_save_into(out, &why));
            }
        }
    }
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
    if why == ENOMEM {
        return Err(Error::memory(NO_MEMORY_SAVE));
    }
    if exists(&out) && !sys::writable(&out) {
        return Err(Error::value(read_only(&name)));
    }
    Err(Error::value(sys::cant_replace(&name, why)))
}

/// `imaging._remove(path)`: delete a half-written file, retrying briefly
/// (20 tries, 100 ms apart) while it is still open. Not there is done.
///
/// A large one only loses its name here, on Unix: what is in it goes on a thread of its own,
/// which takes as long as giving back as much memory.
pub fn remove(path: &Path) {
    let path = long_path(path);
    #[cfg(unix)]
    let _goes = Goes::of(&path);
    for _ in 0..20 {
        match sys::delete(&path) {
            Ok(()) | Err(2) => return,
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// (P6-N3g: "Can't save into the folder ... (Not enough space). Pick another place to save.")
#[test]
fn no_memory_is_no_fault_of_the_folder() {
    let why = |code| cant_save_into(Path::new("a/b.png"), &sys::strerror(&std::io::Error::from_raw_os_error(code)));
    for code in if cfg!(windows) { &[8, 14, 1450, 1455][..] } else { &[ENOMEM] } {
        assert_eq!((why(*code).kind, why(*code).reason.as_str()), (crate::ErrorKind::Memory, NO_MEMORY_SAVE), "{code}");
    }
    assert_eq!(why(if cfg!(windows) { 112 } else { 28 }).kind, crate::ErrorKind::Value);
}

#[test]
fn names_of_parts() {
    assert!(is_part(part_path(Path::new("a/b.png")).file_name().unwrap()));
    for not in ["dfv-0123456789abcdef-.part", "dfv-0123456789abcde-1.part", "dfv-0123456789abcdeg-1.part", "dfv-0123456789abcdef-1.png"] {
        assert!(!is_part(not.as_ref()), "{not}");
    }
}

/// A file that is held open until it has no name any more (`remove`).
#[cfg(unix)]
struct Goes(Option<std::fs::File>);

#[cfg(unix)]
impl Goes {
    fn of(path: &Path) -> Goes {
        use std::os::unix::fs::OpenOptionsExt;
        // (Neither a link nor what would be waited for.)
        Goes(std::fs::File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok())
    }
}

#[cfg(unix)]
impl Drop for Goes {
    fn drop(&mut self) {
        let Some(file) = self.0.take() else { return };
        let bytes = file.metadata().map_or(0, |is| is.len());
        crate::room::given_back(file, usize::try_from(bytes).unwrap_or(usize::MAX));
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
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, FILE_SHARE_READ,
        FILE_SHARE_WRITE, INVALID_FILE_ATTRIBUTES, MOVEFILE_REPLACE_EXISTING, MOVE_FILE_FLAGS,
    };

    use crate::first_look::crt_errno;
    use crate::messages::crt_strerror;
    use crate::sys::no_memory;

    /// Lets a folder be opened for its file id.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    /// The errno Python gives the last Windows error (`_dosmaperr`; CPython's
    /// `winerror_to_errno` agrees on every error these calls give).
    fn last_errno() -> i32 {
        let e = io::Error::last_os_error();
        if no_memory(&e) { super::ENOMEM } else { e.raw_os_error().map_or(22, |w| crt_errno(w as u32)) }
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

    /// Rename `part` to `out` unless there is an `out` (or a folder of that
    /// name): whether it was. The errno and its words on failure.
    pub fn move_new(part: &Path, out: &Path) -> Result<bool, (i32, String)> {
        const FILE_EXISTS: i32 = 80;
        const ALREADY_EXISTS: i32 = 183;
        let (from, to) = (wide(part), wide(out));
        // SAFETY: NUL-terminated wide strings.
        match unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)) } {
            Ok(()) => Ok(true),
            Err(_) => {
                let e = io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(FILE_EXISTS | ALREADY_EXISTS) => Ok(false),
                    code => Err((code.map_or(22, |w| crt_errno(w as u32)), strerror(&e))),
                }
            }
        }
    }

    /// The CRT's words for a Windows error, as Python's `exc.strerror`.
    pub fn strerror(e: &io::Error) -> String {
        if no_memory(e) {
            return super::NO_MEMORY_SAVE.into();
        }
        let words = e.raw_os_error().and_then(|w| crt_strerror(crt_errno(w as u32)));
        words.map_or_else(|| e.to_string(), str::to_string)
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
    /// CRT (`_wopen`, sharing read and write; here never over a file that is
    /// there), so its words are the CRT's `strerror`; `os.remove`'s are Windows' own message,
    /// trailing full stop and spaces taken off as CPython does.
    pub fn probe_part(part: &Path) -> Result<(), String> {
        let name = wide(part);
        // SAFETY: a NUL-terminated wide string; the handle is closed below.
        let created = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match created {
            Err(e) => {
                // The Windows error inside the HRESULT (0x8007xxxx).
                let code = e.code().0 as u32;
                let win = if code >> 16 == 0x8007 { code & 0xFFFF } else { 87 };
                return Err(strerror(&io::Error::from_raw_os_error(win as i32)));
            }
            // SAFETY: the handle CreateFileW just gave.
            Ok(handle) => unsafe {
                let _ = CloseHandle(handle);
            },
        }
        // SAFETY: a NUL-terminated wide string.
        if unsafe { DeleteFileW(PCWSTR(name.as_ptr())) }.is_err() {
            let e = io::Error::last_os_error();
            if no_memory(&e) {
                return Err(strerror(&e));
            }
            let full = e.to_string();
            let words = full.rsplit_once(" (os error").map_or(full.as_str(), |(w, _)| w);
            return Err(words.trim_end_matches(|c: char| c <= ' ' || c == '.').to_string());
        }
        Ok(())
    }

    /// (volume serial, file index) of an existing file or folder.
    pub fn file_id(path: &Path) -> io::Result<(u32, u64)> {
        let fh = OpenOptions::new().access_mode(0).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: an open handle and a structure to write into.
        unsafe { GetFileInformationByHandle(HANDLE(fh.as_raw_handle()), &mut info) }.map_err(|_| io::Error::last_os_error())?;
        Ok((info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64))
    }
}

#[cfg(not(windows))]
mod sys {
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use crate::sys::{no_memory, words};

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
    /// Rename `part` to `out` unless there is an `out`: whether it was. The
    /// errno and its words on failure.
    pub fn move_new(part: &Path, out: &Path) -> Result<bool, (i32, String)> {
        let failed = |e: io::Error| match e.raw_os_error() {
            Some(libc::EEXIST) => Ok(false),
            code => Err((code.unwrap_or(22), strerror(&e))),
        };
        match rename_new(part, out) {
            Ok(()) => return Ok(true),
            // Not on this disk, or not in this system: a second name for the
            // finished file, which there can't be where one is, and the first
            // one taken from it.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP | libc::EPERM)) => {}
            Err(e) => return failed(e),
        }
        match link(part, out) {
            Ok(()) => {
                let _ = std::fs::remove_file(part);
                return Ok(true);
            }
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => return Ok(false),
            Err(_) => {}
        }
        // Nor that (a memory card's disk, some network drives): a file that
        // another program makes between these two calls is replaced. (To take
        // the name first with an empty file left that file behind for a
        // program killed there, in the place of a picture.)
        if std::fs::symlink_metadata(out).is_ok() {
            return Ok(false);
        }
        std::fs::rename(part, out).map(|()| true).or_else(failed)
    }

    #[cfg(test)]
    thread_local! {
        /// What the disk lacks, for the tests: 1 the rename that never
        /// replaces, 2 second names too.
        pub static LACKS: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    }

    fn link(part: &Path, out: &Path) -> io::Result<()> {
        #[cfg(test)]
        if LACKS.get() > 1 {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        std::fs::hard_link(part, out)
    }

    /// The system's own rename that never replaces.
    fn rename_new(part: &Path, out: &Path) -> io::Result<()> {
        #[cfg(test)]
        if LACKS.get() > 0 {
            return Err(io::Error::from_raw_os_error(libc::EINVAL));
        }
        let name = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::from_raw_os_error(22));
        let (from, to) = (name(part)?, name(out)?);
        // SAFETY: names with their NULs. (Linux: the call itself, as older C
        // libraries have no name for it; 1 is RENAME_NOREPLACE.)
        #[cfg(target_os = "linux")]
        let done = unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), 1) };
        // SAFETY: names with their NULs.
        #[cfg(not(target_os = "linux"))]
        let done = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
        if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
    pub fn strerror(e: &io::Error) -> String {
        if no_memory(e) {
            return super::NO_MEMORY_SAVE.into();
        }
        words(e)
    }
    pub fn cant_replace(name: &str, errno: i32) -> String {
        format!("{name} can't be replaced ({}). Save under another name.", words(&io::Error::from_raw_os_error(errno)))
    }
    pub fn delete(path: &Path) -> Result<(), i32> {
        std::fs::remove_file(path).map_err(|e| e.raw_os_error().unwrap_or(22))
    }
    pub fn probe_part(part: &Path) -> Result<(), String> {
        std::fs::File::create_new(part).map_err(|e| strerror(&e))?;
        std::fs::remove_file(part).map_err(|e| strerror(&e))
    }
    /// (st_dev, st_ino) of an existing file or folder.
    pub fn file_id(path: &Path) -> io::Result<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).map(|m| (m.dev(), m.ino()))
    }
}

#[cfg(all(test, not(windows)))]
mod unix_tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    /// Large or small, a file is gone when `remove` is back; of a link, the link alone.
    #[test]
    fn what_is_removed_is_gone_at_once() {
        let d = std::env::temp_dir().join(format!("dfv-target-goes-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let (large, small, link) = (d.join("large"), d.join("small"), d.join("link"));
        fs::write(&large, vec![1u8; 40 << 20]).unwrap();
        fs::write(&small, b"1").unwrap();
        std::os::unix::fs::symlink(&small, &link).unwrap();
        remove(&link);
        assert!(small.exists() && link.symlink_metadata().is_err());
        remove(&large);
        remove(&small);
        remove(&small); // (Not there is done.)
        // (The folder can go as well: nothing is in it.)
        fs::remove_dir(&d).unwrap();
    }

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
        // Only where nothing is: what is there stays as it is.
        fs::write(&part, b"other").unwrap();
        assert!(!put_new(&part, &out).unwrap());
        assert_eq!((fs::read(&out).unwrap(), fs::read(&part).unwrap()), (b"new".to_vec(), b"other".to_vec()));
        assert!(put_new(&part, &dir.join("new.jpg")).unwrap());
        assert!(!part.exists() && fs::read(dir.join("new.jpg")).unwrap() == b"other");
        let e = put_new(&part, &dir.join("no/x.jpg")).unwrap_err();
        assert!(e.reason.ends_with("(No such file or directory). Pick another place to save."), "{e}");
        let e = check_target(&dir.join("x".repeat(300)), None).unwrap_err();
        assert!(e.reason.ends_with("(File name too long). Pick another place to save."), "{e}");
        // Also on a disk that lacks the rename for it, and at no time is there
        // an empty or a half-made file of the new name.
        for lacks in [1, 2] {
            sys::LACKS.set(lacks);
            fs::write(&part, b"other").unwrap();
            assert!(!put_new(&part, &out).unwrap() && fs::read(&out).unwrap() == b"new");
            let to = dir.join(format!("lacks{lacks}.jpg"));
            let whole = vec![7u8; 1 << 20];
            let stop = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|s| {
                let whole_always = s.spawn(|| {
                    let mut always = true;
                    while !stop.load(Ordering::Relaxed) {
                        always &= fs::metadata(&to).map_or(true, |m| m.len() == whole.len() as u64);
                    }
                    always
                });
                let put = (0..200).all(|_| {
                    fs::write(&part, &whole).is_ok()
                        && put_new(&part, &to).is_ok_and(|put| put && !part.exists())
                        && fs::remove_file(&to).is_ok()
                });
                stop.store(true, Ordering::Relaxed);
                assert!(put && whole_always.join().unwrap(), "{lacks}");
            });
            sys::LACKS.set(0);
        }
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
