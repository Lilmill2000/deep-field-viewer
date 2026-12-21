//! Numbers in words, the way the Python engine writes them (design §2, T3).
//!
//! - `thousands` is Python's `f"{n:,}"`.
//! - `size_words` is `imaging._size` (imaging.py:218-220), the same as the
//!   `size` inside `formats._check_need` (formats.py:249-250).
//! - `round_half_even` is Python's `round(x)` for a float.
//! - `round4` is Python's `round(x, 4)`.
//! - `py_strip`, `py_split_words` and `py_first_line` follow Python's `str`
//!   whitespace and line-break rules, which differ slightly from Rust's.
//! - `py_repr` is Python's `repr()` of a str; `py_plain_cut` the 300-character
//!   cut of `formats.plain`.

/// `f"{n:,}"`: the digits with a `,` between each group of three.
pub fn thousands(n: i128) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if n < 0 {
        out.push('-');
    }
    let lead = digits.len() % 3;
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (i + 3 - lead) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Python's `round(x)` on a float: to the nearest whole number, ties to even.
pub fn round_half_even(x: f64) -> f64 {
    x.round_ties_even()
}

/// Python's `round(x, 4)`: the double nearest to `x` correctly rounded to four
/// decimals, ties (exact binary ties only) to even.
///
/// Rust's `{:.4}` rounds the exact binary value, ties to even, as CPython's
/// `round` does (it goes through the same correctly rounded decimal string);
/// parsing that string gives the nearest double, as CPython's `strtod` does.
pub fn round4(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.4}").parse().unwrap_or(x)
}

/// A number of bytes in words: "1.4 GB", "350 MB" (imaging.py:218-220).
///
/// `f"{count/1024**3:.1f} GB"` from 1 GiB up, else
/// `f"{max(1, round(count/1024**2)):,} MB"` (round half to even). `count` is a
/// float because Python passes floats here too (`share - nbytes`).
pub fn size_words(count: f64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if count >= GIB {
        format!("{:.1} GB", count / GIB)
    } else {
        let mb = round_half_even(count / MIB).max(1.0);
        format!("{} MB", thousands(mb as i128))
    }
}

/// Python's `str.isspace()` for one character: Unicode White_Space plus the
/// four separators `\x1c`-`\x1f`, which Python counts and Rust does not.
pub fn py_is_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python's `float(s)` of a string or bytes: whitespace round it ignored,
/// single underscores between digits allowed, "inf", "infinity" and "nan"
/// in any case. None where Python raises.
pub fn py_float(s: &str) -> Option<f64> {
    let t = py_strip(s);
    let b = t.as_bytes();
    if b.contains(&b'_') {
        let ok = b.iter().enumerate().all(|(i, &c)| {
            c != b'_' || (i > 0 && i + 1 < b.len() && b[i - 1].is_ascii_digit() && b[i + 1].is_ascii_digit())
        });
        if !ok {
            return None;
        }
    }
    let t: String = t.chars().filter(|&c| c != '_').collect();
    let body = t.trim_start_matches(['+', '-']);
    if body.is_empty() || t.len() - body.len() > 1 {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    if !(lower == "inf" || lower == "infinity" || lower == "nan")
        && !lower.bytes().all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'+' | b'-'))
    {
        return None;
    }
    t.parse::<f64>().ok()
}

/// Python's `s.strip()`.
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(py_is_space)
}

/// Python's `s.split()`: the words between runs of whitespace.
pub fn py_split_words(s: &str) -> impl Iterator<Item = &str> {
    s.split(py_is_space).filter(|w| !w.is_empty())
}

/// Python's `" ".join(s.split())`.
pub fn py_join_words(s: &str) -> String {
    py_split_words(s).collect::<Vec<_>>().join(" ")
}

/// Whether `c` ends a line for Python's `str.splitlines()`.
fn py_is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// Python's `s.splitlines()[0]` (or `""` when there is no line).
pub fn py_first_line(s: &str) -> &str {
    match s.find(py_is_line_break) {
        Some(i) => &s[..i],
        None => s,
    }
}

/// Python's `s[:n]`: the first `n` characters (code points, not bytes).
pub fn py_cut(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Whether Python's `str.isprintable()` holds for the code point `c`.
fn py_printable(c: u32) -> bool {
    match c {
        0x20..=0x7e => true,
        0..=0x7f => false,
        _ => crate::py_printable::NOT_PRINTABLE
            .binary_search_by(|&(lo, hi)| {
                if hi < c {
                    std::cmp::Ordering::Less
                } else if lo > c {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_err(),
    }
}

/// Python's `repr()` of a str, given as its code points (so that a Windows
/// name's lone surrogates, which Python keeps through `surrogatepass`, are
/// there too): in `'` quotes, or `"` when the text holds a `'` and no `"`;
/// `\` and that quote escaped; `\t`, `\n`, `\r` as such; every other code
/// point Python does not count as printable (`py_printable.rs`) as `\xNN`,
/// `\uNNNN` or `\UNNNNNNNN`, in lowercase hex (unicodeobject.c's
/// `unicode_repr`).
pub fn py_repr(text: &[u32]) -> String {
    let has = |c: char| text.contains(&(c as u32));
    let quote = if has('\'') && !has('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for &c in text {
        if c == quote as u32 || c == '\\' as u32 {
            out.push('\\');
            out.push(c as u8 as char);
        } else if c == '\t' as u32 {
            out.push_str("\\t");
        } else if c == '\n' as u32 {
            out.push_str("\\n");
        } else if c == '\r' as u32 {
            out.push_str("\\r");
        } else if py_printable(c) {
            out.push(char::from_u32(c).unwrap_or('\u{fffd}'));
        } else if c <= 0xff {
            out.push_str(&format!("\\x{c:02x}"));
        } else if c <= 0xffff {
            out.push_str(&format!("\\u{c:04x}"));
        } else {
            out.push_str(&format!("\\U{c:08x}"));
        }
    }
    out.push(quote);
    out
}

/// The end of `formats.plain` (formats.py:1392-1393): a text of more than
/// 300 characters cut at its last space within the first 300, and " ..."
/// put after it.
pub fn py_plain_cut(text: &str) -> String {
    if text.chars().count() <= 300 {
        return text.to_string();
    }
    let head = py_cut(text, 300);
    let kept = head.rsplit_once(' ').map_or(head, |(kept, _)| kept);
    format!("{kept} ...")
}

#[cfg(test)]
mod text_tests {
    use super::*;

    const MIB: f64 = 1024.0 * 1024.0;

    #[test]
    fn thousands_like_python() {
        assert_eq!(thousands(20000), "20,000");
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(thousands(123456), "123,456");
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(-1234), "-1,234");
        assert_eq!(thousands(u64::MAX as i128), "18,446,744,073,709,551,615");
    }

    #[test]
    fn size_words_like_python() {
        assert_eq!(size_words(1023.0 * MIB), "1,023 MB");
        assert_eq!(size_words(1024.0 * MIB), "1.0 GB");
        assert_eq!(size_words(1.5 * MIB), "2 MB");
        // Python's round(2.5) == 2: half to even.
        assert_eq!(size_words(2.5 * MIB), "2 MB");
        assert_eq!(size_words(3.5 * MIB), "4 MB");
        assert_eq!(size_words(0.0), "1 MB");
        assert_eq!(size_words(100.0), "1 MB");
        assert_eq!(size_words(350.0 * MIB), "350 MB");
        assert_eq!(size_words(1.4 * 1024.0 * MIB), "1.4 GB");
        // f"{1.25:.1f}" == "1.2" and f"{2.25:.1f}" == "2.2" in Python (exact ties, to even).
        assert_eq!(size_words(1.25 * 1024.0 * MIB), "1.2 GB");
        assert_eq!(size_words(2.25 * 1024.0 * MIB), "2.2 GB");
        assert_eq!(size_words(7.9 * 1024.0 * MIB), "7.9 GB");
    }

    #[test]
    fn round_half_even_like_python() {
        assert_eq!(round_half_even(0.5), 0.0);
        assert_eq!(round_half_even(1.5), 2.0);
        assert_eq!(round_half_even(2.5), 2.0);
        assert_eq!(round_half_even(2.6), 3.0);
        assert_eq!(round_half_even(-2.5), -2.0);
    }

    #[test]
    fn round4_like_python() {
        // Values printed by CPython 3 (`round(x, 4)`), 2026-12-12.
        assert_eq!(round4(72.0), 72.0);
        assert_eq!(round4(300.0), 300.0);
        assert_eq!(round4(299.99995), 300.0);
        assert_eq!(round4(1.0 / 0.0254), 39.3701);
        assert_eq!(round4(2.54 * 72.0), 182.88);
        assert_eq!(round4(1.03125), 1.0312);
        assert_eq!(round4(0.00005), 0.0001);
        assert_eq!(round4(123.456789), 123.4568);
        assert_eq!(round4(96.00005), 96.0001);
        assert_eq!(round4(25.4 * 299.99), 7619.746);
    }

    #[test]
    fn python_string_rules() {
        assert_eq!(py_strip(" \x1c a b \n"), "a b");
        assert_eq!(py_join_words("a\x0b b\t\nc"), "a b c");
        assert_eq!(py_split_words("one two  three   four.").count(), 4);
        assert_eq!(py_first_line("a\rb\nc"), "a");
        assert_eq!(py_first_line("no break"), "no break");
        assert_eq!(py_cut("äbc", 2), "äb");
        assert_eq!(py_cut("ab", 5), "ab");
    }

    fn cps(s: &str) -> Vec<u32> {
        s.chars().map(u32::from).collect()
    }

    #[test]
    fn repr_like_python() {
        // repr() of each, from the .venv Python 3.14.3, 2026-12-21.
        assert_eq!(py_repr(&cps(r"C:\Users\x y\a.webp")), r"'C:\\Users\\x y\\a.webp'");
        assert_eq!(py_repr(&cps(r"C:\it's\a.webp")), r#""C:\\it's\\a.webp""#);
        assert_eq!(py_repr(&cps("both ' and \"")), r#"'both \' and "'"#);
        assert_eq!(py_repr(&cps("tab\there\nnl\rcr\x00\x1f\x7f")), r"'tab\there\nnl\rcr\x00\x1f\x7f'");
        assert_eq!(
            py_repr(&cps("café \u{a0}nbsp \u{ad} shy \u{200b} zw \u{2028} ls \u{3000} ide")),
            r"'café \xa0nbsp \xad shy \u200b zw \u2028 ls \u3000 ide'"
        );
        assert_eq!(py_repr(&cps("emoji \u{1F600} and \u{E0001} tag")), "'emoji \u{1F600} and \\U000e0001 tag'");
        assert_eq!(
            py_repr(&cps("priv \u{e000} \u{F0000} \u{1FB00} cn \u{1FFFF}")),
            "'priv \\ue000 \\U000f0000 \u{1FB00} cn \\U0001ffff'"
        );
        assert_eq!(py_repr(&cps("e\u{301} \u{85} \u{9f}")), "'e\u{301} \\x85 \\x9f'");
        let lone = [115, 117, 114, 32, 0xD800, 32, 108, 111, 110, 101, 32, 0xDFFF];
        assert_eq!(py_repr(&lone), r"'sur \ud800 lone \udfff'");
        assert_eq!(py_repr(&[]), "''");
    }

    #[test]
    fn plain_cuts_as_python() {
        // formats.plain's `text[:300].rsplit(" ", 1)[0] + " ..."` past 300.
        let exact = format!("a b{}", "c".repeat(297));
        assert_eq!(py_plain_cut(&exact), exact);
        let over = format!("a b{}", "c".repeat(298));
        assert_eq!(py_plain_cut(&over), "a ...");
        let spaced = format!("{} tail", "x".repeat(298));
        assert_eq!(py_plain_cut(&spaced), format!("{} ...", "x".repeat(298)));
        let none = "y".repeat(301);
        assert_eq!(py_plain_cut(&none), format!("{} ...", "y".repeat(300)));
        // Characters, not bytes.
        let wide = format!("é é{}", "é".repeat(298));
        assert_eq!(py_plain_cut(&wide), "é ...");
    }
}
