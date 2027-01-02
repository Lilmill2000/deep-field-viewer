//! The first look at a file (design §4.2; imaging.py:716-738): its first
//! bytes, or a plain sentence when it is missing, a folder, locked or empty,
//! before any reader has its own say.
//!
//! Python's `open()` and `read()` go through the C runtime (`_wopen`,
//! `_read`), which turn the Windows error into an errno; the errno picks the
//! Python class (FileNotFoundError, PermissionError, OSError) and the CRT's
//! `strerror` text. Both mappings are ported here. They were checked on
//! 2026-12-12 by making ucrtbase's CreateFileW and ReadFile fail with every
//! Windows error from 0 to 69,999 and reading what Python's `open()` and
//! `read()` raised (design Appendix A.3, plus 1113 -> EILSEQ, which the
//! appendix lacked, and `_read`'s own rules for 5, 109, 232 and EAGAIN).
//! Linux and macOS give an errno themselves; the words are then the system's.

use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::error::{Error, ErrorKind};
use crate::messages;

/// Enough of a file to tell what it is (formats.py:127).
pub const HEAD_BYTES: usize = 4096;

/// Python's own words for a file name with a NUL in it (a ValueError raised
/// by `open()` before Windows is asked).
pub const EMBEDDED_NUL: &str = "embedded null character";

// The CRT's errno numbers (MSVC/UCRT).
const EPERM: i32 = 1;
const ENOENT: i32 = 2;
const E2BIG: i32 = 7;
const ENOEXEC: i32 = 8;
const EBADF: i32 = 9;
const ECHILD: i32 = 10;
const EAGAIN: i32 = 11;
const ENOMEM: i32 = 12;
const EACCES: i32 = 13;
const EEXIST: i32 = 17;
const EXDEV: i32 = 18;
const EINVAL: i32 = 22;
const EMFILE: i32 = 24;
const ENOSPC: i32 = 28;
const EPIPE: i32 = 32;
const ENOTEMPTY: i32 = 41;
const EILSEQ: i32 = 42;

/// The UCRT's `_dosmaperr`: the errno `_wopen` gives for a Windows error.
pub fn crt_errno(win: u32) -> i32 {
    match win {
        2 | 3 | 15 | 18 | 53 | 67 | 161 | 206 => ENOENT,
        5 | 16 | 19..=36 | 65 | 82 | 83 | 108 | 132 | 158 | 167 => EACCES,
        4 => EMFILE,
        6 | 114 | 130 => EBADF,
        7 | 8 | 9 | 1816 => ENOMEM,
        10 => E2BIG,
        11 | 188..=202 => ENOEXEC,
        17 => EXDEV,
        80 | 183 => EEXIST,
        89 | 164 | 215 => EAGAIN,
        109 => EPIPE,
        112 => ENOSPC,
        128 | 129 => ECHILD,
        145 => ENOTEMPTY,
        1113 => EILSEQ,
        _ => EINVAL,
    }
}

/// The errno the UCRT's `_read` gives for a Windows error from ReadFile, or
/// None when Python's `read()` raises nothing: a broken pipe reads as the
/// end of the file, and EAGAIN (232 included) makes the buffered read
/// return what it has (None when it has nothing, which the first look
/// takes as an empty file, as it does b"").
pub fn crt_read_errno(win: u32) -> Option<i32> {
    match win {
        5 => Some(EBADF),
        109 | 232 => None,
        w => match crt_errno(w) {
            EAGAIN => None,
            e => Some(e),
        },
    }
}

/// The first look's sentence for an errno (imaging.py:722-736): ENOENT is
/// "no longer there"; EACCES/EPERM is a folder or a locked file; ENOMEM says
/// nothing of the file (Python had "Windows couldn't read this file (Not enough
/// space). Check that its drive is connected"); anything else is Windows' own
/// words in brackets.
fn from_errno(errno: i32, file: &Path) -> Error {
    match errno {
        ENOENT => Error::new(ErrorKind::FileNotFound, messages::GONE),
        EACCES | EPERM => permission(file),
        ENOMEM => no_memory(),
        #[cfg(windows)]
        e => Error::new(
            ErrorKind::Os,
            messages::system_couldnt_read(messages::crt_strerror(e).unwrap_or("Unknown error")),
        ),
        #[cfg(not(windows))]
        e => Error::new(ErrorKind::Os, messages::system_couldnt_read(&crate::sys::words(&io::Error::from_raw_os_error(e)))),
    }
}

/// The errno for the system's error `e` from opening a file.
fn open_errno(e: i32) -> i32 {
    #[cfg(windows)]
    return crt_errno(e as u32);
    #[cfg(not(windows))]
    match e {
        // A file where the path needs a folder, or a name longer than the
        // system takes: no such file, as Windows' errors 3 and 206.
        libc::ENOTDIR | libc::ENAMETOOLONG => ENOENT,
        e => e,
    }
}

/// The errno for the system's error `e` from reading a file; None: see `crt_read_errno`.
fn read_errno(e: i32) -> Option<i32> {
    #[cfg(windows)]
    return crt_read_errno(e as u32);
    #[cfg(not(windows))]
    Some(e)
}

/// A PermissionError: a folder (Python cannot open one), or a file someone
/// else holds or we may not read (imaging.py:725-731).
fn permission(file: &Path) -> Error {
    if file.is_dir() {
        Error::value(messages::FOLDER)
    } else {
        Error::new(ErrorKind::Permission, messages::LOCKED)
    }
}

/// The system had no memory for it: whoever hears that waits, tries again or gives some back.
#[cold]
#[inline(never)]
fn no_memory() -> Error {
    Error::memory(messages::NO_MEMORY_TO_READ)
}

/// An error that did not come from the system (no raw OS error): Python's
/// `exc.strerror or exc`, which here is the error's own words.
fn not_windows(err: &io::Error) -> Error {
    Error::new(ErrorKind::Os, messages::system_couldnt_read(&err.to_string()))
}

/// What the first look makes of an error from opening `file` (or from
/// asking about it once it is open).
#[cold]
#[inline(never)]
pub fn open_failed(err: &io::Error, file: &Path) -> Error {
    match err.raw_os_error() {
        _ if crate::sys::no_memory(err) => no_memory(),
        Some(e) => from_errno(open_errno(e), file),
        None => not_windows(err),
    }
}

/// Whether a file that was open can't be read on because its drive or its server went
/// away, or because the disk is bad there: Windows' errors of a device, a medium or a
/// network that is no longer there, of a wait that was in vain, and of data that don't come.
#[cfg(windows)]
pub(crate) fn drive_went(e: i32) -> bool {
    matches!(e, 21 | 23 | 34 | 51 | 53 | 54 | 55 | 59 | 64 | 67 | 121 | 433 | 483 | 1006 | 1110 | 1112 | 1117 | 1167 | 1231 | 1232 | 1236)
}

/// What the first look makes of an error from reading `file`: None when
/// Python's read would have stopped quietly (see `crt_read_errno`).
#[cold]
#[inline(never)]
pub fn read_failed(err: &io::Error, file: &Path) -> Option<Error> {
    match err.raw_os_error() {
        // (Python has "Invalid argument" for most of these, and "another program has it
        // open" for a card that was taken out: P6-S6.)
        #[cfg(windows)]
        Some(e) if drive_went(e) => {
            crate::mapped::note_lost();
            Some(Error::new(ErrorKind::Os, messages::DRIVE_WENT))
        }
        _ if crate::sys::no_memory(err) => Some(no_memory()),
        Some(e) => read_errno(e).map(|e| from_errno(e, file)),
        None => Some(not_windows(err)),
    }
}

/// A file's length and when it was written to last. With another one it may
/// hold another picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    len: u64,
    written: Option<SystemTime>,
}

impl Stamp {
    pub fn of(meta: &Metadata) -> Stamp {
        Stamp { len: meta.len(), written: meta.modified().ok() }
    }

    /// Whether whoever writes the file from now on gives it another time: the clocks of file
    /// systems go in steps, FAT's of two seconds. To be asked before the file is read.
    pub fn settled(&self) -> bool {
        const STEP: Duration = Duration::from_secs(2);
        let now = SystemTime::now();
        // (One from days to come is another time too.)
        self.written.is_some_and(|then| now.duration_since(then).unwrap_or_else(|e| e.duration()) > STEP)
    }
}

/// `file`, open. A pipe or a device is refused (Linux, macOS), and so is a link
/// to one: opening it can wait for ever.
pub(crate) fn open(file: &Path) -> Result<File, Error> {
    #[cfg(not(windows))]
    if std::fs::metadata(file).is_ok_and(|m| !m.is_file() && !m.is_dir()) {
        return Err(Error::unreadable(messages::NOT_A_PICTURE, Vec::<String>::new()));
    }
    File::open(file).map_err(|e| open_failed(&e, file))
}

/// The file's first `HEAD_BYTES` bytes (fewer for a smaller file), or the
/// sentence that says why there are none (imaging.py:716-738).
///
/// `file` is the name to open (Header::file, `long_path` of the user's path).
pub fn first_look(file: &Path) -> Result<Vec<u8>, Error> {
    look(file).map(|(head, _)| head)
}

/// `first_look`, and what the file's `Stamp` was before it was read.
pub(crate) fn look(file: &Path) -> Result<(Vec<u8>, Stamp), Error> {
    if has_nul(file) {
        return Err(Error::value(EMBEDDED_NUL));
    }
    if let Some(data) = crate::lent::of(file) {
        let head = data[..data.len().min(HEAD_BYTES)].to_vec();
        let stamp = Stamp { len: data.len() as u64, written: None };
        return if head.is_empty() { Err(Error::damaged(messages::EMPTY)) } else { Ok((head, stamp)) };
    }
    let mut fh = open(file)?;
    // The design (§4.2) expected Rust to open a folder here. It does not:
    // File::open fails on one with Windows error 5, as _wopen does, and the
    // folder sentence comes from `permission`. This check stays for Linux
    // and macOS, which do open one, and for any other way of opening.
    let meta = fh.metadata().map_err(|e| open_failed(&e, file))?;
    if meta.is_dir() {
        return Err(Error::value(messages::FOLDER));
    }
    let mut head = vec![0u8; HEAD_BYTES];
    let mut got = 0;
    while got < HEAD_BYTES {
        match fh.read(&mut head[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => match read_failed(&e, file) {
                Some(err) => return Err(err),
                None => break,
            },
        }
    }
    head.truncate(got);
    if head.is_empty() {
        return Err(Error::damaged(messages::EMPTY));
    }
    Ok((head, Stamp::of(&meta)))
}

#[cfg(windows)]
fn has_nul(p: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().any(|c| c == 0)
}

#[cfg(not(windows))]
fn has_nul(p: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str().as_bytes().contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every Windows error the UCRT maps to something other than EINVAL, as
    /// Python's open() reported them on 2026-12-12 (ucrtbase CreateFileW
    /// hooked, codes 0..70000).
    const OPEN_TABLE: &[(i32, &[u32])] = &[
        (ENOENT, &[2, 3, 15, 18, 53, 67, 161, 206]),
        (E2BIG, &[10]),
        (ENOEXEC, &[11, 188, 189, 190, 191, 192, 193, 194, 195, 196, 197, 198, 199, 200, 201, 202]),
        (EBADF, &[6, 114, 130]),
        (ECHILD, &[128, 129]),
        (EAGAIN, &[89, 164, 215]),
        (ENOMEM, &[7, 8, 9, 1816]),
        (EACCES, &[5, 16, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36,
                   65, 82, 83, 108, 132, 158, 167]),
        (EEXIST, &[80, 183]),
        (EXDEV, &[17]),
        (EMFILE, &[4]),
        (ENOSPC, &[112]),
        (EPIPE, &[109]),
        (ENOTEMPTY, &[145]),
        (EILSEQ, &[1113]),
    ];

    #[test]
    fn open_errno_table_matches_python() {
        for code in 0..70_000u32 {
            let want = OPEN_TABLE
                .iter()
                .find(|(_, codes)| codes.contains(&code))
                .map_or(EINVAL, |(e, _)| *e);
            assert_eq!(crt_errno(code), want, "Windows error {code}");
        }
    }

    #[test]
    fn read_errno_table_matches_python() {
        // As Python's read() reported them (ucrtbase ReadFile hooked, 0..3000).
        assert_eq!(crt_read_errno(5), Some(EBADF));
        assert_eq!(crt_read_errno(109), None);
        for code in [89, 164, 215, 232] {
            assert_eq!(crt_read_errno(code), None, "{code}");
        }
        for code in [16, 19, 32, 33, 167] {
            assert_eq!(crt_read_errno(code), Some(EACCES), "{code}");
        }
        assert_eq!(crt_read_errno(2), Some(ENOENT));
        assert_eq!(crt_read_errno(23), Some(EACCES));
        assert_eq!(crt_read_errno(1113), Some(EILSEQ));
        assert_eq!(crt_read_errno(1), Some(EINVAL));
        assert_eq!(crt_read_errno(1117), Some(EINVAL));
    }

    #[cfg(not(windows))]
    #[test]
    fn what_unix_says_in_our_words() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dfv_first_look_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let of = |p: &Path| first_look(p).unwrap_err();
        assert_eq!(of(&dir.join("gone.jpg")).reason, messages::GONE);
        assert_eq!(of(&dir.join("x".repeat(300))).reason, messages::GONE);
        assert_eq!(of(&dir).reason, messages::FOLDER);
        let file = dir.join("a.jpg");
        std::fs::write(&file, b"").unwrap();
        assert_eq!(of(&file).reason, messages::EMPTY);
        assert_eq!(of(&file.join("b.jpg")).reason, messages::GONE);
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(first_look(&file).unwrap(), b"abc");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0)).unwrap();
        if File::open(&file).is_err() {
            // (root reads it all the same)
            assert_eq!((of(&file).kind, of(&file).reason.as_str()), (ErrorKind::Permission, messages::LOCKED));
        }
        let e = open_failed(&io::Error::from_raw_os_error(libc::EIO), &file);
        assert_eq!((e.kind, e.reason), (ErrorKind::Os, messages::system_couldnt_read("Input/output error")));
        // A pipe nobody writes to, and a link to it: refused, not waited for.
        let (pipe, link) = (dir.join("pipe.jpg"), dir.join("link.jpg"));
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        std::os::unix::fs::symlink(&pipe, &link).unwrap();
        for file in [&pipe, &link, Path::new("/dev/zero")] {
            assert_eq!(of(file).reason, messages::NOT_A_PICTURE);
            assert_eq!(crate::identify(file).unwrap_err().reason, messages::NOT_A_PICTURE);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// No memory to open or read a file is no fault of the file or its drive (P6-N3g: it was
    /// "couldn't read this file (Not enough space)", an Os error, for which nobody waits).
    #[test]
    fn no_memory_is_no_fault_of_the_file() {
        let codes: &[i32] = if cfg!(windows) { &[7, 8, 9, 14, 1450, 1455, 1816] } else { &[ENOMEM] };
        let system = codes.iter().map(|&e| io::Error::from_raw_os_error(e));
        for e in system.chain([io::ErrorKind::OutOfMemory.into(), Vec::<u8>::new().try_reserve(usize::MAX).unwrap_err().into()]) {
            for made in [open_failed(&e, Path::new("a.jpg")), read_failed(&e, Path::new("a.jpg")).unwrap()] {
                assert_eq!((made.kind, made.reason.as_str()), (ErrorKind::Memory, messages::NO_MEMORY_TO_READ), "{e:?}");
            }
        }
        // (A full disk, too many open files and a broken drive are other things.)
        for e in if cfg!(windows) { [112, 4, 1117] } else { [ENOSPC, EMFILE, 5] }.map(io::Error::from_raw_os_error) {
            assert_eq!(open_failed(&e, Path::new("a.jpg")).kind, ErrorKind::Os, "{e:?}");
        }
    }

    #[test]
    fn every_mapped_errno_has_a_strerror() {
        for (e, _) in OPEN_TABLE {
            assert!(messages::crt_strerror(*e).is_some(), "errno {e}");
        }
        assert_eq!(messages::crt_strerror(EINVAL), Some("Invalid argument"));
        assert_eq!(messages::crt_strerror(EILSEQ), Some("Illegal byte sequence"));
    }
}
