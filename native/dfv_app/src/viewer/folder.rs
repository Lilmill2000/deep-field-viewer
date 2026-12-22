//! The next picture in the folder (PHASE3_DESIGN §6.3): an exact port of
//! `neighbour()` (deep_field_viewer.py:169-196) and of `formats.READ_EXTS`
//! (formats.py:78-95) less the kinds this version drops (PHASE5_DESIGN 4.10).
//!
//! Python works on `str` paths with `ntpath.split` / `ntpath.join`, sorts the
//! folder's names by `str.lower` (a stable sort: names whose lower-case forms
//! are equal keep `os.listdir`'s order, which is the order `FindFirstFileW`
//! gives, as `std::fs::read_dir` does) and steps round at the ends. Rust's
//! `str::to_lowercase` is the same Unicode default case mapping as Python's
//! `str.lower` (both with the final-sigma rule), and both compare strings by
//! code point; `tests_native/test_viewer_paging.py` checks the two on random
//! names with mixed case and letters outside ASCII. A name that is not valid
//! UTF-16 (a lone surrogate) is taken with U+FFFD in its place, where Python
//! would keep the surrogate: such names are not made by Windows' own tools.

/// `formats.READ_EXTS`: TIFF_EXTS + FITS_EXTS + VIPS_EXTS + ARRAY_FIRST, in
/// order, less the extensions of the kinds this version drops (PHASE5_DESIGN
/// 4.10, P5-8): SVG (resvg, 9.C3, not taken), JPEG-LS and the 12 kinds only
/// Pillow reads (`.icns .sgi .rgb .bw .xbm .xpm .ras .im .msp .dcx .blp
/// .pcd`). The viewer pages onto, and the open dialog offers, only files it
/// can show; such a file opened by name gets the dropped-kind message.
/// `.jph` (High-Throughput JPEG 2000), which Python does not list, is read too (P6-W4).
pub const READ_EXTS: [&str; 66] = [
    // TIFF_EXTS
    ".tif", ".tiff", ".btf", ".tf8",
    // FITS_EXTS
    ".fits", ".fit", ".fts",
    // VIPS_EXTS (less .svg)
    ".jpg", ".jpeg", ".jpe", ".jfif", ".png", ".webp", ".gif",
    // ARRAY_FIRST = HEIF_EXTS + JXL_EXTS + JP2_EXTS + CODEC_EXTS + PILLOW_EXTS + RAW_EXTS (less the dropped)
    ".avif", ".heic", ".heif",
    ".jxl",
    ".jp2", ".j2k", ".j2c", ".jpc", ".jpf", ".jpx", ".jph",
    ".jxr", ".wdp", ".hdp", ".qoi", ".bmp", ".dib", ".tga", ".dds", ".exr", ".hdr", ".pcx", ".apng",
    ".psd", ".psb", ".ico", ".cur", ".ppm", ".pgm", ".pbm", ".pnm", ".pfm", ".pam",
    ".dng", ".cr2", ".cr3", ".nef", ".nrw", ".arw", ".srf", ".sr2", ".raf", ".orf", ".rw2", ".pef", ".srw", ".erf",
    ".kdc", ".dcr", ".mrw", ".3fr", ".x3f",
];

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// `ntpath.splitroot`: the byte lengths of the drive and of the root.
fn split_root(p: &str) -> (usize, usize) {
    let norm: String = p.chars().map(|c| if c == '/' { '\\' } else { c }).collect();
    let b = norm.as_bytes();
    if b.first() == Some(&b'\\') {
        if b.get(1) == Some(&b'\\') {
            // UNC or a device path: \\server\share, \\?\UNC\server\share, \\?\C:
            let start = if norm.len() >= 8 && norm[2..8].eq_ignore_ascii_case("?\\UNC\\") { 8 } else { 2 };
            let Some(i) = norm[start..].find('\\').map(|i| i + start) else { return (p.len(), 0) };
            let Some(j) = norm[i + 1..].find('\\').map(|j| j + i + 1) else { return (p.len(), 0) };
            return (j, 1);
        }
        return (0, 1);
    }
    if b.get(1) == Some(&b':') && b[0].is_ascii() {
        let root = usize::from(b.get(2) == Some(&b'\\'));
        return (2, root);
    }
    (0, 0)
}

/// `ntpath.split`: (head, tail).
pub fn split(p: &str) -> (String, String) {
    let (d, r) = split_root(p);
    let (dr, rest) = p.split_at(d + r);
    let i = rest.rfind(is_sep).map_or(0, |i| i + 1);
    let (head, tail) = rest.split_at(i);
    (format!("{dr}{}", head.trim_end_matches(is_sep)), tail.to_string())
}

/// `ntpath.join(folder, name)` for a plain name (no drive, no root).
pub fn join(folder: &str, name: &str) -> String {
    let (d, r) = split_root(folder);
    let (drive, rest) = folder.split_at(d);
    let (root, path) = rest.split_at(r);
    let mut path = path.to_string();
    if path.chars().last().is_some_and(|c| !is_sep(c)) {
        path.push('\\');
    }
    path.push_str(name);
    if !path.is_empty() && root.is_empty() && drive.chars().last().is_some_and(|c| c != ':' && !is_sep(c)) {
        return format!("{drive}\\{path}");
    }
    format!("{drive}{root}{path}")
}

/// `str.lower`.
pub fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// The names in `folder` (`os.listdir`), or None when it can't be listed.
fn list(folder: &str) -> Option<Vec<String>> {
    if folder.is_empty() {
        return None; // os.listdir('') raises FileNotFoundError
    }
    let dir = std::fs::read_dir(folder).ok()?;
    Some(dir.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
}

/// The core of `neighbour` on a listing: `names` in `os.listdir` order.
pub fn neighbour_in(folder: &str, name: &str, names: Vec<String>, step: i64, exts: &[&str]) -> Option<String> {
    let mut named: Vec<(String, String)> = names
        .into_iter()
        .filter_map(|n| {
            let k = lower(&n);
            exts.iter().any(|e| k.ends_with(e)).then_some((k, n))
        })
        .collect();
    // sorted(..., key=str.lower): stable, by the lower-case form.
    named.sort_by(|a, b| a.0.cmp(&b.0));
    let n = named.len() as i64;
    let lname = lower(name);
    let at = if let Some(i) = named.iter().position(|(_, x)| x == name) {
        if n < 2 {
            return None;
        }
        i as i64
    } else if let Some(i) = named.iter().position(|(k, _)| *k == lname) {
        if n < 2 {
            return None;
        }
        i as i64
    } else if n > 0 {
        // Not there: the next is the first name that sorts after it, the
        // previous the last one before it (bisect_left on the keys).
        let b = named.partition_point(|(k, _)| k.as_str() < lname.as_str()) as i64;
        b - i64::from(step > 0)
    } else {
        return None;
    };
    let i = (at + step).rem_euclid(n) as usize;
    Some(join(folder, &named[i].1))
}

/// `neighbour(path, step, exts)`: the picture `step` places from `path`
/// among the files of its folder whose names end in one of `exts` (whatever
/// their case), in name order, going round at the ends; None when there is
/// no other.
pub fn neighbour(path: &str, step: i64, exts: &[&str]) -> Option<String> {
    let (folder, name) = split(path);
    let names = list(&folder)?;
    neighbour_in(&folder, &name, names, step, exts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_join_as_ntpath() {
        assert_eq!(split(r"C:\a\b.png"), (r"C:\a".into(), "b.png".into()));
        assert_eq!(split(r"C:\b.png"), (r"C:\".into(), "b.png".into()));
        assert_eq!(split(r"C:b.png"), ("C:".into(), "b.png".into()));
        assert_eq!(split(r"C:\a\\b.png"), (r"C:\a".into(), "b.png".into()));
        assert_eq!(split(r"C:\a\"), (r"C:\a".into(), "".into()));
        assert_eq!(split("C:/a/b.png"), ("C:/a".into(), "b.png".into()));
        assert_eq!(split(r"\\srv\share\x\y.tif"), (r"\\srv\share\x".into(), "y.tif".into()));
        assert_eq!(split(r"\\srv\share\y.tif"), (r"\\srv\share\".into(), "y.tif".into()));
        assert_eq!(split(r"\\?\C:\x\y.tif"), (r"\\?\C:\x".into(), "y.tif".into()));
        assert_eq!(split("b.png"), ("".into(), "b.png".into()));
        assert_eq!(join(r"C:\a", "b.png"), r"C:\a\b.png");
        assert_eq!(join(r"C:\", "b.png"), r"C:\b.png");
        assert_eq!(join("C:", "b.png"), "C:b.png");
        assert_eq!(join("C:/a/", "b.png"), "C:/a/b.png");
        assert_eq!(join(r"\\srv\share", "b.png"), r"\\srv\share\b.png");
        assert_eq!(join(r"\\srv\share\", "b.png"), r"\\srv\share\b.png");
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// The cases of tests/test_window_paging.py on a listing.
    #[test]
    fn neighbour_cases_of_the_python_test() {
        let d = r"C:\pics";
        let list = names(&["a.png", "B.png", "c.tif", "notes.txt", "d.jpg"]);
        let nb = |name: &str, step| neighbour_in(d, name, list.clone(), step, &READ_EXTS);
        let at = |name: &str| Some(join(d, name));
        assert_eq!(nb("a.png", 1), at("B.png"));
        assert_eq!(nb("a.png", -1), at("d.jpg"));
        assert_eq!(nb("d.jpg", 1), at("a.png"));
        assert_eq!(nb("A.PNG", 1), at("B.png"));
        assert_eq!(nb("b.PNG", -1), at("a.png"));
        assert_eq!(nb("bb.png", 1), at("c.tif"));
        assert_eq!(nb("bb.png", -1), at("B.png"));
        assert_eq!(nb("zz.png", 1), at("a.png"));
        assert_eq!(nb("0.png", -1), at("d.jpg"));
        assert_eq!(nb("notes.txt", 1), at("a.png"), "a name that isn't a picture steps from where it would sort");
        assert_eq!(nb("a.png", 2), at("c.tif"));
        assert_eq!(nb("a.png", -6), at("c.tif"));
        let one = names(&["only.png"]);
        assert_eq!(neighbour_in(d, "only.png", one.clone(), 1, &READ_EXTS), None);
        assert_eq!(neighbour_in(d, "ONLY.PNG", one.clone(), 1, &READ_EXTS), None);
        assert_eq!(neighbour_in(d, "other.png", one, 1, &READ_EXTS), at("only.png"));
        assert_eq!(neighbour_in(d, "x.png", names(&["a.txt"]), 1, &READ_EXTS), None);
        assert_eq!(neighbour(r"C:\no\such\folder\dfv\x.png", 1, &READ_EXTS), None);
        assert_eq!(neighbour("x.png", 1, &READ_EXTS), None, "os.listdir('') fails");
    }

    #[test]
    fn stable_by_lower_case_and_by_code_point() {
        // "K.png" and "\u{212a}.png" (Kelvin) are both "k.png" lowered: listing order kept.
        let d = r"C:\p";
        let list = names(&["\u{212a}.png", "K.png", "\u{e9}.png", "z.png", "Z1.PNG"]);
        let order: Vec<String> = {
            let mut cur = "\u{212a}.png".to_string();
            let mut seen = vec![cur.clone()];
            for _ in 0..4 {
                let next = neighbour_in(d, &cur, list.clone(), 1, &READ_EXTS).unwrap();
                cur = split(&next).1;
                seen.push(cur.clone());
            }
            seen
        };
        assert_eq!(order, ["\u{212a}.png", "K.png", "z.png", "Z1.PNG", "\u{e9}.png"]);
        assert_eq!(lower("\u{3a3}A\u{3a3}"), "\u{3c3}a\u{3c2}", "final sigma, as Python's str.lower");
        assert_eq!(lower("\u{130}"), "i\u{307}");
    }

    /// formats.READ_EXTS less READ_EXTS (PHASE5_DESIGN 4.10).
    const DROPPED_EXTS: [&str; 14] =
        [".svg", ".jls", ".icns", ".sgi", ".rgb", ".bw", ".xbm", ".xpm", ".ras", ".im", ".msp", ".dcx", ".blp", ".pcd"];

    #[test]
    fn read_exts_lower_case_with_a_dot() {
        assert!(READ_EXTS.iter().all(|e| e.starts_with('.') && *e == e.to_lowercase()));
        let mut seen = std::collections::HashSet::new();
        assert!(READ_EXTS.iter().chain(&DROPPED_EXTS).all(|e| seen.insert(*e)), "no extension twice");
        // formats.READ_EXTS has 79: these but `.jph`, and the dropped ones
        assert_eq!(READ_EXTS.len() + DROPPED_EXTS.len(), 79 + 1);
    }
}
