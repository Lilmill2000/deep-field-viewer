//! What the command line says of one picture (PHASE2_DESIGN §3.3 and Appendix A):
//! the rest of its words is dfv_app's. The texts are the design's, word for word.

use std::ffi::OsString;
use std::path::Path;

/// The name to type to start this program: its own file's.
pub fn program() -> String {
    typed(std::env::args_os().next())
}

/// `first`, the program as it was started, without its folder and without
/// Windows' ".exe" (or its console helper's ".com"); quoted if it has a space.
fn typed(first: Option<OsString>) -> String {
    let path = first.unwrap_or_default();
    let path = Path::new(&path);
    let ending = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"));
    let name = if ending { path.file_stem() } else { path.file_name() };
    let name = name.map_or("dfv_app".into(), |n| n.to_string_lossy());
    if name.contains(' ') {
        format!("\"{name}\"")
    } else {
        name.into_owned()
    }
}

/// The whole usage error line (exit 2, stderr).
pub fn usage(problem: &str) -> String {
    let p = program();
    format!("{p}: {problem}. See {p} --help.")
}

/// A.3 row 1: a format the native code does not write.
pub fn not_yet_format(fmt_name: &str) -> String {
    format!("Not yet: this tool can't save {fmt_name} yet.")
}

/// The window's frame for an error opening the picture (deep_field_viewer.py:2042).
pub fn cant_open(name: &str, words: &str) -> String {
    format!("Can't open {name}:
{words}")
}

/// The window's frame for an error reading the pixels (deep_field_viewer.py:2094).
pub fn couldnt_read(name: &str, words: &str) -> String {
    format!("Couldn't read {name}:
{words}")
}

/// The window's frame for an error saving (deep_field_viewer.py:2809).
pub fn couldnt_save(name: &str, words: &str) -> String {
    format!("Couldn't save {name}:
{words}")
}

/// `convert` of a file of several pages, without `--page`.
pub fn one_page_of(pages: dfv_engine::how::Count) -> String {
    format!("The file has {pages} pages, and the first is saved.{ANOTHER_PAGE}")
}

/// `convert` of one that moves, into a format that has no animation.
pub fn one_of_film(h: &dfv_engine::Header) -> &'static str {
    if h.still_shown() {
        "This picture moves, and only the still picture beside its animation is saved."
    } else {
        "This picture moves, and only its first frame is saved."
    }
}

/// (Left out in the window.)
pub const ANOTHER_PAGE: &str = " --page saves another.";

/// A.4, for `convert`.
pub const CANCELLED_SAVE: &str = "Cancelled: nothing was saved.";

/// `f"{x:,.{places}f}"`: the digits of the whole part grouped by threes.
pub fn grouped(x: f64, places: usize) -> String {
    let text = format!("{x:.places$}");
    let (whole, frac) = match text.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (text.as_str(), None),
    };
    let (sign, digits) = match whole.strip_prefix('-') {
        Some(d) => ("-", d),
        None => ("", whole),
    };
    let mut out = String::from(sign);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// `_fmt_bytes` (deep_field_viewer.py:328-329).
pub fn fmt_bytes(n: u64) -> String {
    const GIB: u64 = 1 << 30;
    if n >= GIB {
        format!("{:.2} GB", n as f64 / GIB as f64)
    } else {
        format!("{} MB", grouped(n as f64 / (1u64 << 20) as f64, 1))
    }
}

/// The window's status line after a save (deep_field_viewer.py:2790-2795),
/// without the print-mode parts.
pub fn saved(name: &str, w: u32, h: u32, bytes: u64, seconds: f64, colour: &str) -> String {
    format!(
        "Saved {name}  \u{b7}  {} \u{d7} {} px  \u{b7}  {}  \u{b7}  {seconds:.1} s  \u{b7}  colour: {colour}",
        grouped(w as f64, 0),
        grouped(h as f64, 0),
        fmt_bytes(bytes)
    )
}

/// After `saved`: how many `pictures` are in the file.
pub fn with_several(pictures: u32, moves: bool) -> String {
    format!("  \u{b7}  {} {}", grouped(pictures as f64, 0), if moves { "frames" } else { "pages" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_by_its_own_file_name() {
        for (started, name) in [
            ("dfv_app", "dfv_app"),
            ("dfv_app.exe", "dfv_app"),
            ("bin/dfv_app.EXE", "dfv_app"),
            ("some folder/Deep Field Viewer.com", "\"Deep Field Viewer\""),
            ("/opt/deep-field-viewer-2.0", "deep-field-viewer-2.0"),
            ("", "dfv_app"),
        ] {
            assert_eq!(typed(Some(started.into())), name, "{started}");
        }
        assert_eq!(typed(None), "dfv_app");
        assert_eq!(usage("x"), format!("{0}: x. See {0} --help.", program()));
    }

    #[test]
    fn success_line_as_the_window_writes_it() {
        assert_eq!(fmt_bytes(1536 * 1024), "1.5 MB");
        assert_eq!(fmt_bytes(1000 * 1024 * 1024), "1,000.0 MB");
        assert_eq!(fmt_bytes(3 << 30), "3.00 GB");
        assert_eq!(grouped(1234567.0, 0), "1,234,567");
        assert_eq!(grouped(999.0, 0), "999");
        assert_eq!(
            saved("a.png", 5202, 300, 2 << 20, 0.25, "kept sRGB IEC61966-2.1"),
            "Saved a.png  \u{b7}  5,202 \u{d7} 300 px  \u{b7}  2.0 MB  \u{b7}  0.2 s  \u{b7}  colour: kept sRGB IEC61966-2.1"
        );
    }
}
