//! File names as Windows and the user see them (design §4.1; formats.py:40-65).
//!
//! Windows refuses paths of MAX_PATH (260) characters or more in a program
//! that isn't marked long-path aware. A `\\?\` prefix lifts the limit, so
//! `long_path` adds it once a path is long enough to need it. Rust's std
//! adds the verbatim prefix by itself when opening, so the engine uses
//! `long_path` for parity with the Python engine and for display only.

use std::path::{Path, PathBuf};

/// Paths this long (in code points, as Python's `len()`) get the prefix:
/// room for the ".part" and temp names put after them (formats.py:44).
pub const LONG_PATH_FROM: usize = 200;

/// `path` made absolute as Python's `os.path.abspath` does on Windows
/// (ntpath.py:529-532): `normpath` first (which also takes off a trailing
/// `\`, and works inside `\\?\` paths too), then GetFullPathNameW, called
/// directly: `std::path::absolute` skips it for a `\\?\` path, but Python
/// does not, and Windows then also drops trailing dots and spaces from
/// each part (`\\?\C:\x .` gives `\\?\C:\x`). Checked against the .venv
/// Python on 6,000 generated paths, 2026-12-12. If Windows refuses the name
/// (Python's fallback, ntpath.py:533-551), std's `absolute` is used.
#[cfg(windows)]
pub fn abspath(path: &Path) -> PathBuf {
    let norm = imp::normpath(&imp::wide(path));
    if let Some(full) = imp::full_path_name(&norm) {
        return imp::from_wide(&full);
    }
    let norm = imp::from_wide(&norm);
    std::path::absolute(&norm).unwrap_or(norm)
}

#[cfg(not(windows))]
pub fn abspath(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        if let Ok(cwd) = std::env::current_dir() {
            return cwd;
        }
    }
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};

    const BS: u16 = b'\\' as u16;
    const DOT: u16 = b'.' as u16;

    fn upper(c: u16) -> u16 {
        if (b'a' as u16..=b'z' as u16).contains(&c) { c - 32 } else { c }
    }

    /// Python's `ntpath.splitroot` (ntpath.py:172-211), on a path whose `/`
    /// are already `\`: (drive, root, tail) as lengths into `p`.
    pub fn splitroot(p: &[u16]) -> (usize, usize) {
        let find = |from: usize| p.iter().skip(from).position(|&c| c == BS).map(|i| i + from);
        if p.first() == Some(&BS) {
            if p.get(1) == Some(&BS) {
                // UNC drives (\\server\share, \\?\UNC\server\share) and
                // device drives (\\.\device, \\?\device).
                let unc = p.len() >= 8
                    && p[..8].iter().zip(r"\\?\UNC\".encode_utf16())
                        .all(|(&a, b)| upper(a) == b);
                let start = if unc { 8 } else { 2 };
                let Some(i1) = find(start) else { return (p.len(), p.len()) };
                let Some(i2) = find(i1 + 1) else { return (p.len(), p.len()) };
                (i2, i2 + 1)
            } else {
                (0, 1) // relative path with a root: \Windows
            }
        } else if p.get(1) == Some(&(b':' as u16)) {
            if p.get(2) == Some(&BS) {
                (2, 3) // X:\Windows
            } else {
                (2, 2) // X:Windows
            }
        } else {
            (0, 0)
        }
    }

    /// Python's `ntpath.normpath` (ntpath.py:475-509, which the C
    /// `nt._path_normpath` used on Windows matches): `/` to `\`, empty and
    /// `.` parts dropped, `..` taken back where it can be, `.` for nothing.
    pub fn normpath(path: &[u16]) -> Vec<u16> {
        let mut p = path.to_vec();
        slash_to_backslash(&mut p);
        let (drive_end, root_end) = splitroot(&p);
        let has_root = root_end > drive_end;
        let prefix = &p[..root_end];
        let mut comps: Vec<&[u16]> = p[root_end..].split(|&c| c == BS).collect();
        let mut i = 0;
        while i < comps.len() {
            let c = comps[i];
            if c.is_empty() || c == [DOT] {
                comps.remove(i);
            } else if c == [DOT, DOT] {
                if i > 0 && comps[i - 1] != [DOT, DOT] {
                    comps.drain(i - 1..=i);
                    i -= 1;
                } else if i == 0 && has_root {
                    comps.remove(i);
                } else {
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
        let dot = [DOT];
        if prefix.is_empty() && comps.is_empty() {
            comps.push(&dot);
        }
        let mut out = prefix.to_vec();
        for (k, c) in comps.iter().enumerate() {
            if k > 0 {
                out.push(BS);
            }
            out.extend_from_slice(c);
        }
        out
    }

    pub fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().collect()
    }

    pub fn from_wide(w: &[u16]) -> PathBuf {
        PathBuf::from(OsString::from_wide(w))
    }

    pub fn ascii(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// Python's `len()` of the decoded name: code points, so a surrogate
    /// pair counts once and a lone surrogate counts once (surrogatepass).
    pub fn code_points(w: &[u16]) -> usize {
        char::decode_utf16(w.iter().copied()).count()
    }

    pub fn slash_to_backslash(w: &mut [u16]) {
        for c in w.iter_mut() {
            if *c == b'/' as u16 {
                *c = BS;
            }
        }
    }

    /// GetFullPathNameW, as Python's `nt._getfullpathname`; None when
    /// Windows refuses the name (or it has a NUL, a ValueError in Python).
    pub fn full_path_name(w: &[u16]) -> Option<Vec<u16>> {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetFullPathNameW;
        if w.contains(&0) {
            return None;
        }
        let mut name = w.to_vec();
        name.push(0);
        let mut buf = vec![0u16; 300.max(w.len() + 1)];
        loop {
            // SAFETY: `name` is NUL-terminated and outlives the call; the
            // buffer is a live slice whose length is passed with it.
            let n = unsafe { GetFullPathNameW(PCWSTR(name.as_ptr()), Some(&mut buf), None) } as usize;
            if n == 0 {
                return None;
            }
            if n < buf.len() {
                buf.truncate(n);
                return Some(buf);
            }
            buf.resize(n, 0); // too small: n is the size needed, NUL included
        }
    }
}

/// Python's `ntpath.split` (ntpath.py:244-256): (head, tail), where tail
/// is everything after the last `\` or `/` (after the drive and root), and
/// head the rest with its trailing separators taken off (never the root's).
/// `os.path.dirname` is the head, `os.path.basename` the tail.
#[cfg(windows)]
pub fn split(path: &Path) -> (PathBuf, PathBuf) {
    use imp::*;
    let p = wide(path);
    let mut seps = p.clone();
    slash_to_backslash(&mut seps);
    let (_, root_end) = splitroot(&seps);
    let is_sep = |c: u16| c == b'\\' as u16 || c == b'/' as u16;
    let mut i = p.len();
    while i > root_end && !is_sep(p[i - 1]) {
        i -= 1;
    }
    let mut head_end = i;
    while head_end > root_end && is_sep(p[head_end - 1]) {
        head_end -= 1;
    }
    (from_wide(&p[..head_end]), from_wide(&p[i..]))
}

/// Not Windows: `posixpath.split`, on the name's bytes (any but NUL and `/`
/// may stand in it, not only UTF-8).
#[cfg(not(windows))]
pub fn split(path: &Path) -> (PathBuf, PathBuf) {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let s = path.as_os_str().as_bytes();
    let (head, tail) = s.split_at(s.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1));
    // (A head of slashes only stays as it is.)
    let end = head.iter().rposition(|&b| b != b'/').map_or(head.len(), |i| i + 1);
    let path = |b| PathBuf::from(OsStr::from_bytes(b));
    (path(&head[..end]), path(tail))
}

/// `os.path.dirname`.
pub fn dirname(path: &Path) -> PathBuf {
    split(path).0
}

/// `os.path.basename`.
pub fn basename(path: &Path) -> PathBuf {
    split(path).1
}

/// The name to hand a library (or Windows) for a file: the absolute path,
/// with the `\\?\` prefix (`\\?\UNC\` for a network path) once it is
/// `LONG_PATH_FROM` code points or longer (formats.py:47-56).
#[cfg(windows)]
pub fn long_path(path: &Path) -> PathBuf {
    use imp::*;
    let mut w = wide(&abspath(path));
    slash_to_backslash(&mut w);
    if code_points(&w) < LONG_PATH_FROM || w.starts_with(&ascii(r"\\?\")) || w.starts_with(&ascii(r"\\.\")) {
        return from_wide(&w);
    }
    let out = if w.starts_with(&ascii(r"\\")) {
        let mut out = ascii(r"\\?\UNC\");
        out.extend_from_slice(&w[2..]);
        out
    } else {
        let mut out = ascii(r"\\?\");
        out.extend_from_slice(&w);
        out
    };
    from_wide(&out)
}

/// Not Windows: the absolute path (formats.py:53, `os.name != "nt"`).
#[cfg(not(windows))]
pub fn long_path(path: &Path) -> PathBuf {
    abspath(path)
}

/// A path as the user knows it: `long_path`'s prefix taken off again
/// (formats.py:59-64). `\\.\` paths are left as they are, as in Python.
#[cfg(windows)]
pub fn short_path(path: &Path) -> PathBuf {
    use imp::*;
    let w = wide(path);
    if w.starts_with(&ascii(r"\\?\UNC\")) {
        let mut out = ascii(r"\\");
        out.extend_from_slice(&w[8..]);
        return from_wide(&out);
    }
    if w.starts_with(&ascii(r"\\?\")) {
        return from_wide(&w[4..]);
    }
    path.to_path_buf()
}

/// Not Windows: unchanged.
#[cfg(not(windows))]
pub fn short_path(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// The code points of `path` as Python's str holds them: Windows' UTF-16
/// decoded, a lone surrogate kept as itself (`surrogatepass`), for
/// `text::py_repr`.
#[cfg(windows)]
pub fn py_code_points(path: &Path) -> Vec<u32> {
    char::decode_utf16(imp::wide(path))
        .map(|c| c.map_or_else(|e| u32::from(e.unpaired_surrogate()), u32::from))
        .collect()
}

/// Not Windows: the name's characters; a byte that is no part of any as
/// U+DC00 and the byte (Python's `surrogateescape`).
#[cfg(not(windows))]
pub fn py_code_points(path: &Path) -> Vec<u32> {
    use std::os::unix::ffi::OsStrExt;
    let mut out = Vec::new();
    for part in path.as_os_str().as_bytes().utf8_chunks() {
        out.extend(part.valid().chars().map(u32::from));
        out.extend(part.invalid().iter().map(|&b| 0xDC00 + u32::from(b)));
    }
    out
}

#[cfg(all(test, not(windows)))]
mod unix_tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn split_like_posixpath() {
        for (path, head, tail) in [
            ("/a/b.jpg", "/a", "b.jpg"),
            ("/b.jpg", "/", "b.jpg"),
            ("b.jpg", "", "b.jpg"),
            ("a//b", "a", "b"),
            ("//b", "//", "b"),
            ("/a/b/", "/a/b", ""),
            ("", "", ""),
        ] {
            assert_eq!(split(Path::new(path)), (PathBuf::from(head), PathBuf::from(tail)), "{path}");
        }
        // A name that is not UTF-8 comes through whole.
        let name = Path::new(OsStr::from_bytes(b"/pictures/caf\xe9/caf\xe9.jpg"));
        assert_eq!(dirname(name).join(basename(name)), name);
        assert_eq!(py_code_points(&basename(name)), [0x63, 0x61, 0x66, 0xDCE9, 0x2E, 0x6A, 0x70, 0x67]);
    }

    #[test]
    fn absolute_paths() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(abspath(Path::new("")), cwd);
        assert_eq!(long_path(Path::new("./x.jpg")), cwd.join("x.jpg"));
        assert_eq!(long_path(Path::new("/a//b.jpg")), Path::new("/a/b.jpg"));
        assert_eq!(short_path(Path::new("/a/b.jpg")), Path::new("/a/b.jpg"));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    // Expected values below were produced by formats.long_path/short_path
    // with the repository's .venv Python on 2026-12-12.

    #[test]
    fn short_paths_are_unchanged() {
        let p = format!(r"C:\{}", "a".repeat(196)); // 199 code points
        assert_eq!(s(&long_path(Path::new(&p))), p);
    }

    #[test]
    fn two_hundred_code_points_get_the_prefix() {
        let p = format!(r"C:\{}", "a".repeat(197)); // 200 code points
        assert_eq!(s(&long_path(Path::new(&p))), format!(r"\\?\{p}"));
        assert_eq!(s(&short_path(&long_path(Path::new(&p)))), p);
    }

    #[test]
    fn length_is_counted_in_code_points_not_utf16_units() {
        // 199 code points, 395 UTF-16 units: Python leaves it alone.
        let p = format!(r"C:\{}", "\u{1F600}".repeat(196));
        assert_eq!(s(&long_path(Path::new(&p))), p);
        // 200 code points: prefixed.
        let p = format!(r"C:\{}", "\u{1F600}".repeat(197));
        assert_eq!(s(&long_path(Path::new(&p))), format!(r"\\?\{p}"));
    }

    #[test]
    fn unc_paths_get_the_unc_prefix() {
        let p = format!(r"\\srv\share\{}", "b".repeat(200));
        let long = long_path(Path::new(&p));
        assert_eq!(s(&long), format!(r"\\?\UNC\srv\share\{}", "b".repeat(200)));
        assert_eq!(s(&short_path(&long)), p);
    }

    #[test]
    fn prefixed_paths_are_left_alone() {
        assert_eq!(s(&long_path(Path::new(r"\\?\C:\x"))), r"\\?\C:\x");
        assert_eq!(s(&long_path(Path::new(r"\\.\C:\x"))), r"\\.\C:\x");
        assert_eq!(s(&short_path(Path::new(r"\\?\C:\x"))), r"C:\x");
        assert_eq!(s(&short_path(Path::new(r"\\?\UNC\srv\x"))), r"\\srv\x");
        assert_eq!(s(&short_path(Path::new(r"\\.\C:\x"))), r"\\.\C:\x");
    }

    #[test]
    fn slashes_and_dots_are_resolved() {
        assert_eq!(s(&long_path(Path::new("C:/x/y"))), r"C:\x\y");
        assert_eq!(s(&long_path(Path::new("C:/x/./y/../z "))), r"C:\x\z");
        let p = format!("C:/a/b/../c{}", "d".repeat(200));
        assert_eq!(s(&long_path(Path::new(&p))), format!(r"\\?\C:\a\c{}", "d".repeat(200)));
    }

    #[test]
    fn absolute_like_python_abspath() {
        // (input, os.path.abspath(input)) from the .venv Python, 2026-12-12.
        let cases = [
            (r"C:\", r"C:\"),
            (r"C:\x\", r"C:\x"),
            (r"C:\x\\", r"C:\x"),
            (r"C:\a\\b", r"C:\a\b"),
            (r"C:\x\.", r"C:\x"),
            (r"C:\x\..\..\..", r"C:\"),
            ("C:/a/b/", r"C:\a\b"),
            (r"\\srv\share", r"\\srv\share"),
            (r"\\srv\share\", r"\\srv\share\"),
            (r"\\srv\share\x\", r"\\srv\share\x"),
            (r"\\?\C:\x\", r"\\?\C:\x"),
            (r"\\?\C:\a\..\b", r"\\?\C:\b"),
            (r"\\?\C:/x", r"\\?\C:\x"),
            (r"\\.\C:\x\", r"\\.\C:\x"),
            (r"C:\x .", r"C:\x"),
            (r"C:\x\y. \", r"C:\x\y"),
            ("//srv/share/x/", r"\\srv\share\x"),
            (r"C:\x\...\y", r"C:\x\...\y"),
            // GetFullPathNameW runs on \\?\ paths too (std::path::absolute
            // would leave these as they are).
            (r"\\?\C:\x .", r"\\?\C:\x"),
            (r"\\?\C:\y.\", r"\\?\C:\y"),
            ("//?/C:/x .", r"\\?\C:\x"),
            (r"\\?\C:\...\", r"\\?\C:\"),
            (r"\\?\UNC\srv\sh\x .\b", r"\\?\UNC\srv\sh\x \b"),
        ];
        for (input, want) in cases {
            assert_eq!(s(&abspath(Path::new(input))), want, "{input}");
        }
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(abspath(Path::new(r".\")), cwd);
        assert_eq!(abspath(Path::new(r"x\")), cwd.join("x"));
        assert_eq!(abspath(Path::new("..")), cwd.parent().unwrap());
    }

    #[test]
    fn code_points_keep_lone_surrogates() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let w = [u16::from(b'C'), 0xD83D, 0xDE00, 0xD800, u16::from(b'x'), 0xDC00];
        let p = PathBuf::from(OsString::from_wide(&w));
        assert_eq!(py_code_points(&p), vec![0x43, 0x1F600, 0xD800, 0x78, 0xDC00]);
    }

    #[test]
    fn relative_and_empty_paths_are_made_absolute() {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(long_path(Path::new("")), cwd);
        assert_eq!(long_path(Path::new("x.png")), cwd.join("x.png"));
    }
}
