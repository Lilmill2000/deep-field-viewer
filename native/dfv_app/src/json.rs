//! JSON written by hand, as engine_bench writes it (no serde): one object a
//! line, keys in the order given.

use std::fmt::Write as _;

/// A JSON string.
pub fn str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A JSON string, or null.
pub fn opt_str(s: Option<&str>) -> String {
    s.map_or_else(|| "null".into(), str)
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
