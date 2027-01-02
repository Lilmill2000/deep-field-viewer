//! JSON written by hand, as engine_bench writes it (no serde): one object a
//! line, keys in the order given.

use std::fmt::Write as _;
use std::path::Path;

/// A JSON string.
pub fn str(s: &str) -> String {
    of(s.chars().map(u32::from), s.len())
}

/// A file's name as a JSON string. What isn't text in it is written so that a
/// reader gets the name back: half a pair of UTF-16 on Windows as that half,
/// a byte that isn't UTF-8 as U+DC00 and the byte (Python's `os.fsencode`
/// makes it the byte again).
pub fn path(p: &Path) -> String {
    of(dfv_engine::paths::py_code_points(p).into_iter(), p.as_os_str().len())
}

fn of(points: impl Iterator<Item = u32>, about: usize) -> String {
    let mut out = String::with_capacity(about + 2);
    out.push('"');
    for p in points {
        match char::from_u32(p) {
            Some('"') => out.push_str("\\\""),
            Some('\\') => out.push_str("\\\\"),
            Some('\n') => out.push_str("\\n"),
            Some('\r') => out.push_str("\\r"),
            Some('\t') => out.push_str("\\t"),
            Some(c) if p >= 0x20 => out.push(c),
            // (Half a pair is no character.)
            _ => {
                let _ = write!(out, "\\u{p:04x}");
            }
        }
    }
    out.push('"');
    out
}

/// A JSON string, or null.
pub fn opt_str(s: Option<&str>) -> String {
    s.map_or_else(|| "null".into(), str)
}

/// A list of strings.
pub fn strs(all: impl Iterator<Item = String>) -> String {
    format!("[{}]", all.map(|s| str(&s)).collect::<Vec<_>>().join(","))
}

/// A number with 3 decimals, or null when there is none (engine_bench's `json_num`).
pub fn ms(x: Option<f64>) -> String {
    match x {
        Some(x) if x.is_finite() => format!("{x:.3}"),
        _ => "null".into(),
    }
}

/// A double as Rust's `{:?}` writes it (shortest round trip, always with a
/// `.` or an exponent), or null: what `--dump` writes for `ppi`.
pub fn float(x: Option<f64>) -> String {
    match x {
        Some(x) if x.is_finite() => format!("{x:?}"),
        _ => "null".into(),
    }
}

/// `"key":value` pairs in the order given.
#[derive(Default)]
pub struct Obj(Vec<(&'static str, String)>);

impl Obj {
    pub fn new() -> Obj {
        Obj(Vec::new())
    }

    /// Add `key` with `value`, already written as JSON.
    #[inline(never)] // (247 callers in the test pipe alone)
    pub fn put(&mut self, key: &'static str, value: String) -> &mut Obj {
        self.0.push((key, value));
        self
    }

    /// The object on one line (no newline).
    pub fn line(&self) -> String {
        let parts: Vec<String> = self.0.iter().map(|(k, v)| format!("{}:{v}", str(k))).collect();
        format!("{{{}}}", parts.join(","))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_are_escaped() {
        assert_eq!(str("a\"b\\c\nd\u{1}é"), "\"a\\\"b\\\\c\\nd\\u0001é\"");
        assert_eq!(opt_str(None), "null");
        assert_eq!((strs([].into_iter()), strs(["a\"".into(), "b".into()].into_iter())), ("[]".into(), "[\"a\\\"\",\"b\"]".into()));
        assert_eq!(path(Path::new("a\"\u{1F600}\t.png")), "\"a\\\"\u{1F600}\\t.png\"");
        #[cfg(windows)]
        let (odd, want) = (std::os::windows::ffi::OsStringExt::from_wide(&[0x61, 0xD800, 0x62]), "\"a\\ud800b\"");
        #[cfg(not(windows))]
        let (odd, want) = (std::os::unix::ffi::OsStringExt::from_vec(b"a\xE9b".to_vec()), "\"a\\udce9b\"");
        let odd: std::ffi::OsString = odd;
        assert_eq!(path(Path::new(&odd)), want);
    }

    #[test]
    fn numbers() {
        assert_eq!(ms(Some(1.23456)), "1.235");
        assert_eq!(ms(None), "null");
        assert_eq!(ms(Some(f64::NAN)), "null");
        assert_eq!(float(Some(300.0)), "300.0");
        assert_eq!(float(Some(0.1)), "0.1");
        assert_eq!(float(Some(f64::INFINITY)), "null");
    }

    #[test]
    fn objects_keep_their_order() {
        let mut o = Obj::new();
        o.put("b", "1".into()).put("a", str("x"));
        assert_eq!(o.line(), "{\"b\":1,\"a\":\"x\"}");
    }
}
